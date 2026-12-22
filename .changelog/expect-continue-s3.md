---
applies_to: ["client", "aws-sdk-rust"]
authors: ["azkrishpy"]
references: []
breaking: false
new_feature: true
bug_fix: false
---
Behavior change: the S3 client now sends `Expect: 100-continue` on `PutObject` and `UploadPart` requests whose body is at least 2 MiB, or whose length is unknown (no exact body size and no `content_length`). The HTTP client holds the body until S3 answers `100 Continue`, so a request that S3 rejects does not send its body. Each such upload waits one round trip for the `100 Continue`, and up to the HTTP client's `expect_continue_timeout` (one second by default) when a server or proxy never sends it, after which the body is sent anyway. When retries are enabled, a `417 Expectation Failed` is retried once without the header; this uses the retry quota, and a body that cannot be replayed is not retried. Set the smallest body size with `expect_continue_threshold_bytes` on the S3 config. Turn the header off with `disable_expect_continue(true)` on the S3 config or on `aws_config`, or with the `AWS_DISABLE_EXPECT_CONTINUE` environment variable or the `disable_expect_continue` profile key.
