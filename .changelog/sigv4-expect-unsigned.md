---
applies_to: ["aws-sdk-rust"]
authors: ["azkrishpy"]
references: []
breaking: false
new_feature: false
bug_fix: true
---
`aws-sigv4` no longer signs the `Expect` header by default. Proxies and servers answer or remove it, which made the signature fail to match.
