/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test
import software.amazon.smithy.model.Model
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.ServiceShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.transform.ModelTransformer
import software.amazon.smithy.rust.codegen.client.smithy.ClientRustSettings
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.testutil.testClientCodegenContext
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rust.codegen.core.testutil.integrationTest
import software.amazon.smithy.rust.codegen.core.util.letIf
import software.amazon.smithy.rustsdk.traits.ExpectContinueCandidateTrait

class ExpectContinueDecoratorTest {
    private val model =
        """
        namespace test

        use aws.api#service
        use aws.auth#sigv4
        use aws.protocols#restJson1
        use smithy.rules#endpointRuleSet

        @service(sdkId: "dontcare")
        @restJson1
        @sigv4(name: "dontcare")
        @auth([sigv4])
        @endpointRuleSet({
            "version": "1.0",
            "rules": [{ "type": "endpoint", "conditions": [], "endpoint": { "url": "https://example.com" } }],
            "parameters": {
                "Region": { "required": false, "type": "String", "builtIn": "AWS::Region" },
            }
        })
        service TestService {
            version: "2023-01-01",
            operations: [Upload, Other]
        }

        blob NonStreamingBlob

        @http(uri: "/Upload", method: "PUT")
        @optionalAuth
        @idempotent
        operation Upload {
            input: UploadInput,
            output: UploadOutput
        }

        @http(uri: "/Other", method: "PUT")
        @optionalAuth
        @idempotent
        operation Other {
            input: OtherInput,
            output: OtherOutput
        }

        @input
        structure UploadInput {
            @httpPayload
            @required
            body: NonStreamingBlob
        }

        @output
        structure UploadOutput {}

        @input
        structure OtherInput {
            @httpPayload
            @required
            body: NonStreamingBlob
        }

        @output
        structure OtherOutput {}
        """.asSmithyModel(smithyVersion = "2.0")

    /** Tags `Upload`, as `S3ExpectContinueDecorator` does for S3's upload operations. */
    private val tagUpload =
        object : ClientCodegenDecorator {
            override val name = "TagUploadForTest"
            override val order: Byte = 0

            override fun transformModel(
                service: ServiceShape,
                model: Model,
                settings: ClientRustSettings,
            ): Model =
                ModelTransformer.create().mapShapes(model) { shape ->
                    shape.letIf(shape.id == ShapeId.from("test#Upload")) {
                        (it as OperationShape).toBuilder().addTrait(ExpectContinueCandidateTrait()).build()
                    }
                }
        }

    @Test
    fun configAndSdkConfigWiringAreAddedOnlyToServicesWithATaggedOperation() {
        val tagged =
            ModelTransformer.create().mapShapes(model) { shape ->
                shape.letIf(shape.id == ShapeId.from("test#Upload")) {
                    (it as OperationShape).toBuilder().addTrait(ExpectContinueCandidateTrait()).build()
                }
            }
        for ((candidate, expected) in listOf(model to 0, tagged to 1)) {
            val context = testClientCodegenContext(candidate)
            assertEquals(expected, ExpectContinueDecorator().configCustomizations(context, emptyList()).size)
            assertEquals(expected, ExpectContinueDecorator().extraSections(context).size)
        }
    }

    @Test
    fun expectContinueIsSentOnlyOnTaggedOperationsAboveTheThreshold() {
        awsSdkIntegrationTest(model, additionalDecorators = listOf(tagUpload)) { context, rustCrate ->
            val rc = context.runtimeConfig
            val moduleName = context.moduleUseName()
            rustCrate.integrationTest("expect_continue") {
                rustTemplate(
                    """
                    ##![cfg(feature = "test-util")]

                    use #{Blob};
                    use #{Region};

                    const MIB: usize = 1024 * 1024;

                    /// The `Expect` header of the request that `send` makes with a `size`-byte body.
                    async fn expect_header(
                        configure: impl FnOnce($moduleName::config::Builder) -> $moduleName::config::Builder,
                        tagged: bool,
                        size: usize,
                    ) -> Option<String> {
                        let (http_client, rx) = #{capture_request}(None);
                        let config = configure(
                            $moduleName::Config::builder()
                                .region(Region::from_static("doesntmatter"))
                                .with_test_defaults()
                                .http_client(http_client),
                        )
                        .build();
                        let client = $moduleName::Client::from_conf(config);
                        let body = Blob::new(vec![0u8; size]);
                        if tagged {
                            let _ = client.upload().body(body).send().await;
                        } else {
                            let _ = client.other().body(body).send().await;
                        }
                        rx.expect_request()
                            .headers()
                            .get("expect")
                            .map(str::to_owned)
                    }

                    ##[#{tokio}::test]
                    async fn header_follows_operation_size_and_settings() {
                        let sent = Some("100-continue".to_owned());
                        assert_eq!(expect_header(|c| c, true, 2 * MIB).await, sent, "default threshold met");
                        assert_eq!(expect_header(|c| c, true, 2 * MIB - 1).await, None, "below default threshold");
                        assert_eq!(expect_header(|c| c, false, 2 * MIB).await, None, "operation not tagged");
                        assert_eq!(
                            expect_header(|c| c.expect_continue_threshold_bytes(10), true, 10).await,
                            sent,
                            "configured threshold met"
                        );
                        assert_eq!(
                            expect_header(|c| c.expect_continue_threshold_bytes(10), true, 9).await,
                            None,
                            "below configured threshold"
                        );
                        assert_eq!(
                            expect_header(|c| c.disable_expect_continue(true), true, 2 * MIB).await,
                            None,
                            "disabled"
                        );
                    }

                    ##[test]
                    fn settings_are_readable_from_the_config() {
                        let config = $moduleName::Config::builder()
                            .expect_continue_threshold_bytes(7)
                            .disable_expect_continue(true)
                            .build();
                        assert_eq!(config.expect_continue_threshold_bytes(), Some(7));
                        assert_eq!(config.disable_expect_continue(), Some(true));
                        let unset = $moduleName::Config::builder().build();
                        assert_eq!(unset.expect_continue_threshold_bytes(), None);
                        assert_eq!(unset.disable_expect_continue(), None);
                    }
                    """,
                    "Blob" to RuntimeType.smithyTypes(rc).resolve("Blob"),
                    "Region" to AwsRuntimeType.awsTypes(rc).resolve("region::Region"),
                    "tokio" to CargoDependency.Tokio.toType(),
                    "capture_request" to RuntimeType.captureRequest(rc),
                )
            }
        }
    }
}
