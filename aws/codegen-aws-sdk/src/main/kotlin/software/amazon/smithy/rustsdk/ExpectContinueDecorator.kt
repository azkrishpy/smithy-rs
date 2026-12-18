/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk

import software.amazon.smithy.model.knowledge.TopDownIndex
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.rust.codegen.client.smithy.ClientCodegenContext
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.client.smithy.generators.OperationCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.OperationSection
import software.amazon.smithy.rust.codegen.client.smithy.generators.config.ConfigCustomization
import software.amazon.smithy.rust.codegen.client.smithy.generators.config.ServiceConfig
import software.amazon.smithy.rust.codegen.core.rustlang.CargoDependency
import software.amazon.smithy.rust.codegen.core.rustlang.Visibility
import software.amazon.smithy.rust.codegen.core.rustlang.rust
import software.amazon.smithy.rust.codegen.core.rustlang.rustTemplate
import software.amazon.smithy.rust.codegen.core.rustlang.writable
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeConfig
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType
import software.amazon.smithy.rust.codegen.core.smithy.RuntimeType.Companion.preludeScope
import software.amazon.smithy.rust.codegen.core.smithy.customize.AdHocCustomization
import software.amazon.smithy.rust.codegen.core.smithy.customize.adhocCustomization
import software.amazon.smithy.rust.codegen.core.util.hasTrait
import software.amazon.smithy.rust.codegen.core.util.thenSingletonListOf
import software.amazon.smithy.rustsdk.traits.ExpectContinueCandidateTrait

internal fun RuntimeConfig.awsInlineableExpectContinue() =
    RuntimeType.forInlineDependency(
        InlineAwsDependency.forRustFile(
            "expect_continue", visibility = Visibility.PUBCRATE,
            AwsRuntimeType.presigningMarkerDependency,
            CargoDependency.Bytes.toDevDependency(),
            CargoDependency.HttpBody1x.toDevDependency(),
            CargoDependency.smithyRuntimeApiClient(this),
            CargoDependency.smithyRuntimeApiTestUtil(this),
            CargoDependency.smithyTypes(this),
            CargoDependency.Tracing,
        ),
    )

/**
 * Sends `Expect: 100-continue` on operations tagged with [ExpectContinueCandidateTrait].
 *
 * The interceptor adds the header to large or unknown-length bodies; the HTTP client holds such a
 * body until the server answers `100 Continue`, or until its wait expires. A `417 Expectation
 * Failed` is retried once without the header.
 */
class ExpectContinueDecorator : ClientCodegenDecorator {
    companion object {
        const val ORDER: Byte = 0
    }

    override val name: String = "ExpectContinue"
    override val order: Byte = ORDER

    private fun usesExpectContinue(codegenContext: ClientCodegenContext): Boolean {
        val index = TopDownIndex.of(codegenContext.model)
        val ops = index.getContainedOperations(codegenContext.serviceShape.id)
        return ops.any { it.hasTrait(ExpectContinueCandidateTrait.ID) }
    }

    override fun configCustomizations(
        codegenContext: ClientCodegenContext,
        baseCustomizations: List<ConfigCustomization>,
    ): List<ConfigCustomization> =
        baseCustomizations +
            usesExpectContinue(codegenContext).thenSingletonListOf {
                ExpectContinueConfigCustomization(codegenContext)
            }

    override fun extraSections(codegenContext: ClientCodegenContext): List<AdHocCustomization> =
        usesExpectContinue(codegenContext).thenSingletonListOf {
            adhocCustomization<SdkConfigSection.CopySdkConfigToClientConfig> { section ->
                rust(
                    """
                    ${section.serviceConfigBuilder} = ${section.serviceConfigBuilder}
                        .disable_expect_continue(${section.sdkConfig}.disable_expect_continue());
                    """,
                )
            }
        }

    override fun operationCustomizations(
        codegenContext: ClientCodegenContext,
        operation: OperationShape,
        baseCustomizations: List<OperationCustomization>,
    ): List<OperationCustomization> =
        baseCustomizations +
            operation.hasTrait(ExpectContinueCandidateTrait.ID).thenSingletonListOf {
                ExpectContinueOperationCustomization(codegenContext)
            }
}

class ExpectContinueOperationCustomization(private val codegenContext: ClientCodegenContext) : OperationCustomization() {
    private val expectContinue = codegenContext.runtimeConfig.awsInlineableExpectContinue()

    override fun section(section: OperationSection) =
        writable {
            when (section) {
                is OperationSection.AdditionalInterceptors -> {
                    section.registerPermanentInterceptor(codegenContext.runtimeConfig, this) {
                        rustTemplate(
                            "#{ExpectContinueInterceptor}::new()",
                            "ExpectContinueInterceptor" to expectContinue.resolve("ExpectContinueInterceptor"),
                        )
                    }
                }

                is OperationSection.RetryClassifiers -> {
                    section.registerRetryClassifier(this) {
                        rustTemplate(
                            "#{ExpectationFailedRetryClassifier}::new()",
                            "ExpectationFailedRetryClassifier" to expectContinue.resolve("ExpectationFailedRetryClassifier"),
                        )
                    }
                }

                else -> {}
            }
        }
}

class ExpectContinueConfigCustomization(codegenContext: ClientCodegenContext) : ConfigCustomization() {
    private val expectContinue = codegenContext.runtimeConfig.awsInlineableExpectContinue()
    private val codegenScope =
        arrayOf(
            "DisableExpectContinue" to expectContinue.resolve("DisableExpectContinue"),
            "ExpectContinueThresholdBytes" to expectContinue.resolve("ExpectContinueThresholdBytes"),
            *preludeScope,
        )

    override fun section(section: ServiceConfig) =
        writable {
            when (section) {
                ServiceConfig.ConfigImpl -> {
                    rustTemplate(
                        """
                        /// Returns the smallest request body, in bytes, that is sent with `Expect: 100-continue`, if it was provided.
                        /// Defaults to 1 MiB when unset.
                        pub fn expect_continue_threshold_bytes(&self) -> #{Option}<u64> {
                            self.config.load::<#{ExpectContinueThresholdBytes}>().map(|it| it.0)
                        }

                        /// Returns the `disable expect continue` setting, if it was provided. Defaults to `false`.
                        pub fn disable_expect_continue(&self) -> #{Option}<bool> {
                            self.config.load::<#{DisableExpectContinue}>().map(|it| it.0)
                        }
                        """,
                        *codegenScope,
                    )
                }

                ServiceConfig.BuilderImpl -> {
                    rustTemplate(
                        """
                        /// Sets the smallest request body, in bytes, that is sent with `Expect: 100-continue`.
                        ///
                        /// Uploads of this size or larger, and uploads of unknown length, hold the request body until the
                        /// server answers `100 Continue`, so that a request the server rejects does not send its body.
                        /// How long to wait for the `100 Continue` is configured on the HTTP client. Defaults to 1 MiB.
                        pub fn expect_continue_threshold_bytes(mut self, expect_continue_threshold_bytes: impl #{Into}<#{Option}<u64>>) -> Self {
                            self.set_expect_continue_threshold_bytes(expect_continue_threshold_bytes.into());
                            self
                        }

                        /// Turns off `Expect: 100-continue` for every operation when `true`.
                        pub fn disable_expect_continue(mut self, disable_expect_continue: impl #{Into}<#{Option}<bool>>) -> Self {
                            self.set_disable_expect_continue(disable_expect_continue.into());
                            self
                        }

                        /// Sets the smallest request body, in bytes, that is sent with `Expect: 100-continue`.
                        pub fn set_expect_continue_threshold_bytes(&mut self, expect_continue_threshold_bytes: #{Option}<u64>) -> &mut Self {
                            self.config.store_or_unset::<#{ExpectContinueThresholdBytes}>(expect_continue_threshold_bytes.map(#{ExpectContinueThresholdBytes}));
                            self
                        }

                        /// Turns off `Expect: 100-continue` for every operation when `true`.
                        pub fn set_disable_expect_continue(&mut self, disable_expect_continue: #{Option}<bool>) -> &mut Self {
                            self.config.store_or_unset::<#{DisableExpectContinue}>(disable_expect_continue.map(#{DisableExpectContinue}));
                            self
                        }
                        """,
                        *codegenScope,
                    )
                }

                is ServiceConfig.BuilderFromConfigBag -> {
                    rustTemplate(
                        """
                        ${section.builder}.set_expect_continue_threshold_bytes(
                            ${section.configBag}.load::<#{ExpectContinueThresholdBytes}>().cloned().map(|it| it.0));
                        ${section.builder}.set_disable_expect_continue(
                            ${section.configBag}.load::<#{DisableExpectContinue}>().cloned().map(|it| it.0));
                        """,
                        *codegenScope,
                    )
                }

                else -> emptySection
            }
        }
}
