/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![allow(dead_code)]

use crate::presigning_marker::PresigningMarker;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextMut;
use aws_smithy_runtime_api::client::interceptors::{dyn_dispatch_hint, Intercept};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};

const EXPECT: &str = "expect";
const CONTINUE: &str = "100-continue";

/// Smallest request body, in bytes, that gets the header when no threshold is configured.
pub(crate) const DEFAULT_THRESHOLD_BYTES: u64 = 1024 * 1024;

/// Smallest request body, in bytes, that gets `Expect: 100-continue`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ExpectContinueThresholdBytes(pub(crate) u64);

impl Storable for ExpectContinueThresholdBytes {
    type Storer = StoreReplace<Self>;
}

/// Turns `Expect: 100-continue` off for every operation of the client.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DisableExpectContinue(pub(crate) bool);

impl Storable for DisableExpectContinue {
    type Storer = StoreReplace<Self>;
}

/// Adds `Expect: 100-continue` to requests with a large or unknown-length body.
///
/// A request already carrying the header, a request with an empty body, and a presigned
/// request are left alone.
#[derive(Debug, Default)]
pub(crate) struct ExpectContinueInterceptor;

impl ExpectContinueInterceptor {
    pub(crate) fn new() -> Self {
        Self
    }
}

#[dyn_dispatch_hint]
impl Intercept for ExpectContinueInterceptor {
    fn name(&self) -> &'static str {
        "ExpectContinueInterceptor"
    }

    fn modify_before_transmit(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let disabled = cfg
            .load::<DisableExpectContinue>()
            .is_some_and(|disable| disable.0);
        if disabled || cfg.load::<PresigningMarker>().is_some() {
            return Ok(());
        }
        let threshold = cfg
            .load::<ExpectContinueThresholdBytes>()
            .map_or(DEFAULT_THRESHOLD_BYTES, |threshold| threshold.0);
        let request = context.request_mut();
        let wanted = match request.body().content_length() {
            Some(length) => length > 0 && length >= threshold,
            None => true,
        };
        if wanted && !request.headers().contains_key(EXPECT) {
            tracing::trace!("adding `Expect: 100-continue`");
            request.headers_mut().insert(EXPECT, CONTINUE);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_smithy_runtime_api::client::interceptors::context::{Input, InterceptorContext};
    use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
    use aws_smithy_runtime_api::client::runtime_components::RuntimeComponentsBuilder;
    use aws_smithy_types::body::SdkBody;
    use bytes::Bytes;

    const MIB: usize = 1024 * 1024;

    /// A body whose length is not known up front, like a stream.
    struct Unbounded;

    impl http_body_1x::Body for Unbounded {
        type Data = Bytes;
        type Error = BoxError;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<http_body_1x::Frame<Bytes>, BoxError>>> {
            std::task::Poll::Ready(None)
        }
    }

    fn unknown_length() -> SdkBody {
        SdkBody::from_body_1_x(Unbounded)
    }

    /// The header the interceptor leaves on a request with `body`, under `configure`.
    fn expect_after(
        body: SdkBody,
        existing: Option<&str>,
        configure: impl FnOnce(&mut ConfigBag),
    ) -> Option<String> {
        let mut request = HttpRequest::new(body);
        if let Some(existing) = existing {
            request.headers_mut().insert(EXPECT, existing.to_owned());
        }
        let mut cfg = ConfigBag::base();
        configure(&mut cfg);
        let runtime_components = RuntimeComponentsBuilder::for_tests().build().unwrap();
        let mut ctx = InterceptorContext::new(Input::doesnt_matter());
        ctx.enter_serialization_phase();
        let _ = ctx.take_input();
        ctx.set_request(request);
        ctx.enter_before_transmit_phase();
        let mut ctx: BeforeTransmitInterceptorContextMut<'_> = (&mut ctx).into();
        ExpectContinueInterceptor::new()
            .modify_before_transmit(&mut ctx, &runtime_components, &mut cfg)
            .unwrap();
        ctx.request().headers().get(EXPECT).map(str::to_owned)
    }

    fn sized(len: usize) -> SdkBody {
        SdkBody::from(vec![0u8; len])
    }

    fn threshold(bytes: u64) -> impl FnOnce(&mut ConfigBag) {
        move |cfg| {
            cfg.interceptor_state()
                .store_put(ExpectContinueThresholdBytes(bytes));
        }
    }

    #[test]
    fn header_follows_body_length_and_threshold() {
        let sent = Some(CONTINUE.to_owned());
        let cases: Vec<(&str, SdkBody, Option<u64>, Option<String>)> = vec![
            ("below default", sized(MIB - 1), None, None),
            ("at default", sized(MIB), None, sent.clone()),
            ("above default", sized(MIB + 1), None, sent.clone()),
            ("unknown length", unknown_length(), None, sent.clone()),
            (
                "unknown length over any threshold",
                unknown_length(),
                Some(u64::MAX),
                sent.clone(),
            ),
            ("empty body", sized(0), Some(0), None),
            ("zero threshold", sized(1), Some(0), sent.clone()),
            ("custom threshold met", sized(10), Some(10), sent.clone()),
            ("custom threshold unmet", sized(9), Some(10), None),
        ];
        for (name, body, custom, expected) in cases {
            let actual = expect_after(body, None, |cfg| {
                if let Some(bytes) = custom {
                    threshold(bytes)(cfg)
                }
            });
            assert_eq!(actual, expected, "{name}");
        }
    }

    #[test]
    fn header_is_skipped_when_disabled_presigned_or_already_set() {
        let large = || sized(2 * MIB);
        let disabled = expect_after(large(), None, |cfg| {
            cfg.interceptor_state()
                .store_put(DisableExpectContinue(true));
        });
        assert_eq!(disabled, None, "disabled");
        let enabled = expect_after(large(), None, |cfg| {
            cfg.interceptor_state()
                .store_put(DisableExpectContinue(false));
        });
        assert_eq!(enabled.as_deref(), Some(CONTINUE), "explicitly enabled");
        let presigned = expect_after(large(), None, |cfg| {
            cfg.interceptor_state().store_put(PresigningMarker);
        });
        assert_eq!(presigned, None, "presigned");
        let kept = expect_after(large(), Some("custom"), |_| {});
        assert_eq!(kept.as_deref(), Some("custom"), "existing header kept");
    }
}
