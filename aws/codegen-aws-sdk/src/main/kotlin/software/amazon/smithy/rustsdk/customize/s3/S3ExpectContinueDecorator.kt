/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

package software.amazon.smithy.rustsdk.customize.s3

import software.amazon.smithy.model.Model
import software.amazon.smithy.model.shapes.OperationShape
import software.amazon.smithy.model.shapes.ServiceShape
import software.amazon.smithy.model.shapes.ShapeId
import software.amazon.smithy.model.transform.ModelTransformer
import software.amazon.smithy.rust.codegen.client.smithy.ClientRustSettings
import software.amazon.smithy.rust.codegen.client.smithy.customize.ClientCodegenDecorator
import software.amazon.smithy.rust.codegen.core.util.letIf
import software.amazon.smithy.rustsdk.traits.ExpectContinueCandidateTrait
import java.util.logging.Logger

/**
 * Marks the S3 operations that upload a request body as candidates for `Expect: 100-continue`.
 *
 * The Go, Java and .NET SDKs scope the header to the same two operations.
 */
class S3ExpectContinueDecorator : ClientCodegenDecorator {
    override val name: String = "S3ExpectContinueDecorator"
    override val order: Byte = 0
    private val logger: Logger = Logger.getLogger(javaClass.name)
    private val candidateOperations =
        setOf(
            ShapeId.from("com.amazonaws.s3#PutObject"),
            ShapeId.from("com.amazonaws.s3#UploadPart"),
        )

    override fun transformModel(
        service: ServiceShape,
        model: Model,
        settings: ClientRustSettings,
    ): Model =
        ModelTransformer.create().mapShapes(model) { shape ->
            shape.letIf(shape is OperationShape && candidateOperations.contains(shape.id)) {
                logger.info("Adding ExpectContinueCandidate trait to $it")
                (it as OperationShape).toBuilder().addTrait(ExpectContinueCandidateTrait()).build()
            }
        }
}
