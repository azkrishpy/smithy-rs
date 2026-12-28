/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::pin::Pin;
use std::task::{Context, Poll};

use aws_sdk_s3::config::Region;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::{Client, Config};
use aws_smithy_http_client::test_util::{capture_request, ReplayEvent, StaticReplayClient};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_types::body::SdkBody;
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
        put_object_headers(2 * MIB - 1).await,
        (None, chunked.clone()),
        "one byte below 2 MiB"
    );
    assert_eq!(
        put_object_headers(2 * MIB).await,
        (Some("100-continue".to_owned()), chunked),
        "exactly 2 MiB"
    );
}

/// `Expect` is never in `SignedHeaders`, so a proxy that strips it cannot break the signature.
#[tokio::test]
async fn header_is_not_signed() {
    let (http_client, request) = capture_request(None);
    let config = Config::builder()
        .with_test_defaults()
        .http_client(http_client)
        .region(Region::new("us-east-1"))
        .build();
    let _ = Client::from_conf(config)
        .put_object()
        .bucket("test-bucket")
        .key("key")
        .body(ByteStream::from(vec![0u8; 2 * MIB]))
        .send()
        .await;
    let request = request.expect_request();
    assert_eq!(expect_of(&request).as_deref(), Some("100-continue"));
    let authorization = request.headers().get("authorization").unwrap();
    let signed = authorization
        .split("SignedHeaders=")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .unwrap();
    assert!(!signed.split(';').any(|name| name == "expect"), "{signed}");
}

fn expect_of(request: &HttpRequest) -> Option<String> {
    request.headers().get("expect").map(str::to_owned)
}

/// The retry omits the header, and a second 417 is final.
#[tokio::test]
async fn expectation_failed_is_retried_once_without_the_header() {
    let expectation_failed = || {
        ReplayEvent::new(
            http_1x::Request::builder().body(SdkBody::empty()).unwrap(),
            http_1x::Response::builder()
                .status(417)
                .body(SdkBody::empty())
                .unwrap(),
        )
    };
    let http_client = StaticReplayClient::new(vec![expectation_failed(), expectation_failed()]);
    let config = Config::builder()
        .with_test_defaults()
        .http_client(http_client.clone())
        .region(Region::new("us-east-1"))
        .build();
    let result = Client::from_conf(config)
        .put_object()
        .bucket("test-bucket")
        .key("key")
        .body(ByteStream::from(vec![0u8; 2 * MIB]))
        .send()
        .await;
    assert!(result.is_err());
    let sent: Vec<_> = http_client.actual_requests().map(expect_of).collect();
    assert_eq!(sent, [Some("100-continue".to_owned()), None]);
}

/// `SdkConfig::disable_expect_continue` reaches the service client.
#[tokio::test]
async fn sdk_config_can_disable_expect_continue() {
    for (disable, expected) in [
        (Some(true), None),
        (Some(false), Some("100-continue")),
        (None, Some("100-continue")),
    ] {
        let (http_client, request) = capture_request(None);
        let mut builder = aws_types::SdkConfig::builder()
            .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(aws_sdk_s3::config::SharedCredentialsProvider::new(
                aws_credential_types::Credentials::for_tests(),
            ))
            .http_client(http_client);
        if let Some(disable) = disable {
            builder = builder.disable_expect_continue(disable);
        }
        let sdk_config = builder.build();
        let _ = Client::new(&sdk_config)
            .put_object()
            .bucket("test-bucket")
            .key("key")
            .body(ByteStream::from(vec![0u8; 2 * MIB]))
            .send()
            .await;
        assert_eq!(
            expect_of(&request.expect_request()).as_deref(),
            expected,
            "disable_expect_continue: {disable:?}"
        );
    }
}
