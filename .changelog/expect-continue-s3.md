---
applies_to: ["client", "aws-sdk-rust"]
authors: ["azkrishpy"]
references: []
breaking: false
new_feature: true
bug_fix: false
---
The S3 client now sends `Expect: 100-continue` on `PutObject` and `UploadPart` requests whose body is at least 1 MiB or has no known length. The HTTP client holds the body until S3 answers `100 Continue`, so a request that S3 rejects does not send its body. Set the smallest body size with `expect_continue_threshold_bytes` on the S3 config, or turn the header off with `disable_expect_continue(true)`.
