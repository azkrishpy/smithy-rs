/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![allow(dead_code)]

use crate::presigning_marker::PresigningMarker;
use aws_smithy_runtime_api::box_error::BoxError;
use aws_smithy_runtime_api::client::interceptors::context::{
    BeforeDeserializationInterceptorContextMut, BeforeTransmitInterceptorContextMut,
    InterceptorContext,
};
use aws_smithy_runtime_api::client::interceptors::{dyn_dispatch_hint, Intercept};
use aws_smithy_runtime_api::client::retries::classifiers::{
    ClassifyRetry, RetryAction, RetryClassifierPriority,
};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::config_bag::{ConfigBag, Storable, StoreReplace};
use aws_smithy_types::retry::ErrorKind;

const EXPECT: &str = "expect";
const CONTINUE: &str = "100-continue";

/// Smallest request body, in bytes, that gets the header when no threshold is configured.
pub(crate) const DEFAULT_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024;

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

/// Whether the current attempt was sent with `Expect: 100-continue`.
#[derive(Clone, Copy, Debug)]
struct SentExpectContinue(bool);

impl Storable for SentExpectContinue {
    type Storer = StoreReplace<Self>;
}

/// Recorded once a server answered `417 Expectation Failed`; later attempts omit the header.
#[derive(Clone, Copy, Debug)]
struct ExpectationFailed;

impl Storable for ExpectationFailed {
    type Storer = StoreReplace<Self>;
}

/// Marks the first `417 Expectation Failed` response for [`ExpectationFailedRetryClassifier`].
#[derive(Clone, Copy, Debug)]
struct RetryWithoutExpectContinue;

/// Adds `Expect: 100-continue` to requests with a large or unknown-length body.
///
/// A request already carrying the header, a request with an empty body, and a presigned
/// request are left alone. After a `417 Expectation Failed`, the request is retried once
/// without the header, as RFC 9110 section 10.1.1 recommends.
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
        let request = context.request_mut();
        if cfg.load::<ExpectationFailed>().is_some() {
            request.headers_mut().remove(EXPECT);
        } else {
            let disabled = cfg
                .load::<DisableExpectContinue>()
                .is_some_and(|disable| disable.0);
            let threshold = cfg
                .load::<ExpectContinueThresholdBytes>()
                .map_or(DEFAULT_THRESHOLD_BYTES, |threshold| threshold.0);
            // A stream may have no exact size of its own while the caller set its length.
            let length = request.body().content_length().or_else(|| {
                request
                    .headers()
                    .get("content-length")
                    .and_then(|length| length.parse().ok())
            });
            let wanted = match length {
                Some(length) => length > 0 && length >= threshold,
                None => true,
            };
            let presigned = cfg.load::<PresigningMarker>().is_some();
            if wanted && !disabled && !presigned && !request.headers().contains_key(EXPECT) {
                tracing::trace!("adding `Expect: 100-continue`");
                request.headers_mut().insert(EXPECT, CONTINUE);
            }
        }
        let sent = request
            .headers()
            .get(EXPECT)
            .is_some_and(|value| value.eq_ignore_ascii_case(CONTINUE));
        cfg.interceptor_state().store_put(SentExpectContinue(sent));
        Ok(())
    }

    fn modify_before_deserialization(
        &self,
        context: &mut BeforeDeserializationInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        cfg: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        // After a 417 the retry carries no header, so `sent` also stops a second retry.
        let sent = cfg.load::<SentExpectContinue>().is_some_and(|sent| sent.0);
        if sent && context.response().status().as_u16() == 417 {
            tracing::debug!("server answered `417 Expectation Failed`; retrying without `Expect`");
            cfg.interceptor_state().store_put(ExpectationFailed);
            context
                .response_mut()
                .add_extension(RetryWithoutExpectContinue);
        }
        Ok(())
    }
}

/// Retries the first `417 Expectation Failed` answer to `Expect: 100-continue`, once.
#[derive(Debug, Default)]
pub(crate) struct ExpectationFailedRetryClassifier;

impl ExpectationFailedRetryClassifier {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl ClassifyRetry for ExpectationFailedRetryClassifier {
    fn classify_retry(&self, ctx: &InterceptorContext) -> RetryAction {
        match ctx
            .response()
            .and_then(|response| response.extension::<RetryWithoutExpectContinue>())
        {
            Some(_) => RetryAction::retryable_error(ErrorKind::ClientError),
            None => RetryAction::NoActionIndicated,
        }
    }

    fn name(&self) -> &'static str {
        "ExpectationFailed"
    }

    fn priority(&self) -> RetryClassifierPriority {
        RetryClassifierPriority::run_after(RetryClassifierPriority::http_status_code_classifier())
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
        expect_after_request(request, configure)
    }

    /// The header the interceptor leaves on `request`, under `configure`.
    fn expect_after_request(
        request: HttpRequest,
        configure: impl FnOnce(&mut ConfigBag),
    ) -> Option<String> {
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
            ("below default", sized(2 * MIB - 1), None, None),
            ("at default", sized(2 * MIB), None, sent.clone()),
            ("above default", sized(2 * MIB + 1), None, sent.clone()),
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
        for (name, length, expected) in [
            ("stream with length below default", 2 * MIB - 1, None),
            ("stream with length at default", 2 * MIB, sent.clone()),
            ("stream with zero length", 0, None),
        ] {
            let mut request = HttpRequest::new(unknown_length());
            request
                .headers_mut()
                .insert("content-length", length.to_string());
            assert_eq!(expect_after_request(request, |_| {}), expected, "{name}");
        }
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

    /// Runs one attempt: transmit a `size`-byte request, receive `status`, classify it.
    /// Returns the `Expect` header that was sent and the retry verdict.
    fn attempt(cfg: &mut ConfigBag, size: usize, status: u16) -> (Option<String>, RetryAction) {
        attempt_with(cfg, HttpRequest::new(sized(size)), status)
    }

    fn attempt_with(
        cfg: &mut ConfigBag,
        request: HttpRequest,
        status: u16,
    ) -> (Option<String>, RetryAction) {
        use aws_smithy_runtime_api::client::orchestrator::HttpResponse;
        let runtime_components = RuntimeComponentsBuilder::for_tests().build().unwrap();
        let interceptor = ExpectContinueInterceptor::new();
        let mut ctx = InterceptorContext::new(Input::doesnt_matter());
        ctx.enter_serialization_phase();
        let _ = ctx.take_input();
        ctx.set_request(request);
        ctx.enter_before_transmit_phase();
        interceptor
            .modify_before_transmit(&mut (&mut ctx).into(), &runtime_components, cfg)
            .unwrap();
        let sent = ctx
            .request()
            .unwrap()
            .headers()
            .get(EXPECT)
            .map(str::to_owned);
        ctx.enter_transmit_phase();
        let _ = ctx.take_request();
        ctx.set_response(HttpResponse::new(
            status.try_into().unwrap(),
            SdkBody::empty(),
        ));
        ctx.enter_before_deserialization_phase();
        interceptor
            .modify_before_deserialization(&mut (&mut ctx).into(), &runtime_components, cfg)
            .unwrap();
        (
            sent,
            ExpectationFailedRetryClassifier::new().classify_retry(&ctx),
        )
    }

    #[test]
    fn expectation_failed_is_retried_once_without_the_header() {
        let retry = RetryAction::retryable_error(ErrorKind::ClientError);
        let sent = Some(CONTINUE.to_owned());

        let mut cfg = ConfigBag::base();
        assert_eq!(
            attempt(&mut cfg, 2 * MIB, 417),
            (sent.clone(), retry.clone()),
            "first 417"
        );
        assert_eq!(
            attempt(&mut cfg, 2 * MIB, 417),
            (None, RetryAction::NoActionIndicated),
            "retry omits the header and a second 417 is not retried"
        );

        let mut cfg = ConfigBag::base();
        assert_eq!(
            attempt(&mut cfg, 10, 417),
            (None, RetryAction::NoActionIndicated),
            "417 to a request without the header"
        );

        let mut cfg = ConfigBag::base();
        let caller_set = || {
            let mut request = HttpRequest::new(sized(10));
            request.headers_mut().insert(EXPECT, CONTINUE);
            request
        };
        assert_eq!(
            attempt_with(&mut cfg, caller_set(), 417),
            (sent.clone(), retry),
            "417 to a request that carried the header from the caller"
        );
        assert_eq!(
            attempt_with(&mut cfg, caller_set(), 417),
            (None, RetryAction::NoActionIndicated),
            "the retry removes the caller's header"
        );

        let mut other_expectation = HttpRequest::new(sized(2 * MIB));
        other_expectation
            .headers_mut()
            .insert(EXPECT, "something-else");
        assert_eq!(
            attempt_with(&mut ConfigBag::base(), other_expectation, 417),
            (
                Some("something-else".to_owned()),
                RetryAction::NoActionIndicated
            ),
            "417 to a request with another expectation"
        );
        let mut cfg = ConfigBag::base();
        assert_eq!(
            attempt(&mut cfg, 2 * MIB, 403),
            (sent, RetryAction::NoActionIndicated),
            "other errors"
        );
    }
}
