/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.customize.s3

import io.kotest.matchers.shouldBe
import org.junit.jupiter.api.Test
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.ServiceShape
import software.amazon.smithy.rust.codegen.client.testutil.testClientRustSettings
import software.amazon.smithy.rust.codegen.core.testutil.asSmithyModel
import software.amazon.smithy.rustsdk.traits.ExpectContinueCandidateTrait

class S3ExpectContinueDecoratorTest {
    @Test
    fun `it tags only the upload operations`() {
        val model =
            """
            namespace com.amazonaws.s3
            use aws.protocols#restXml

            @restXml
            service AmazonS3 {
                version: "2006-03-01",
                operations: [PutObject, UploadPart, GetObject, CreateMultipartUpload],
            }

            operation PutObject {}
            operation UploadPart {}
            operation GetObject {}
            operation CreateMultipartUpload {}
            """.asSmithyModel()
        val service = model.shapes(ServiceShape::class.java).findFirst().get()
        val transformed = S3ExpectContinueDecorator().transformModel(service, model, testClientRustSettings())

        val tagged =
            transformed.shapes(OperationShape::class.java)
                .filter { it.hasTrait(ExpectContinueCandidateTrait.ID) }
                .map { it.id.name }
                .sorted()
                .toList()
        tagged shouldBe listOf("PutObject", "UploadPart")
    }
}
