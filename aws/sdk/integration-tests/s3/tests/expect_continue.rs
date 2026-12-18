/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::pin::Pin;
use std::task::{Context, Poll};

use aws_sdk_s3::config::Region;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::{Client, Config};
use aws_smithy_http_client::test_util::capture_request;
use bytes::Bytes;
use http_body_1x::{Body, Frame, SizeHint};

const MIB: usize = 1024 * 1024;

/// A streaming body of known length, which S3 sends aws-chunked with a checksum trailer.
struct StreamingBody(Option<Bytes>, u64);

impl Body for StreamingBody {
    type Data = Bytes;
    type Error = aws_smithy_types::body::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Poll::Ready(self.0.take().map(|data| Ok(Frame::data(data))))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.1)
    }
}

/// Sends a `size`-byte streaming PutObject and returns its `expect` and `content-encoding` headers.
async fn put_object_headers(size: usize) -> (Option<String>, Option<String>) {
    let (http_client, request) = capture_request(None);
    let config = Config::builder()
        .with_test_defaults()
        .http_client(http_client)
        .region(Region::new("us-east-1"))
        .build();
    let body = StreamingBody(Some(Bytes::from(vec![0u8; size])), size as u64);
    let _ = Client::from_conf(config)
        .put_object()
        .bucket("test-bucket")
        .key("key")
        .body(ByteStream::from_body_1_x(body))
        .send()
        .await;
    let request = request.expect_request();
    let header = |name| request.headers().get(name).map(str::to_owned);
    (header("expect"), header("content-encoding"))
}

/// The threshold applies to the object size, not to the larger aws-chunked body that carries
/// the checksum trailer.
#[tokio::test]
async fn threshold_compares_the_payload_not_the_aws_chunked_body() {
    let chunked = Some("aws-chunked".to_owned());
    assert_eq!(
        put_object_headers(MIB - 1).await,
        (None, chunked.clone()),
        "one byte below 1 MiB"
    );
    assert_eq!(
        put_object_headers(MIB).await,
        (Some("100-continue".to_owned()), chunked),
        "exactly 1 MiB"
    );
}
