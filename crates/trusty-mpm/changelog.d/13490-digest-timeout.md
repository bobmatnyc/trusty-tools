Fixed
- `tm manager digest` now waits up to 130 s instead of 10 s, and the daemon bounds the digest's model call at 120 s, answering the 502 deterministic fallback on a timeout. A socket client that hangs up mid-digest now stops the model call ([#13490](https://github.com/bobmatnyc/trusty-tools/issues/13490))
