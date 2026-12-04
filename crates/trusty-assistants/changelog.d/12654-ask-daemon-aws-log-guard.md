Security
- The `ta ask-daemon` log no longer records the AWS access key ID. Its log filter now holds every `aws*` target at `warn` unless `RUST_LOG` names `aws` itself, so the credential provider's INFO line stays out of the instance log at the default level and under `RUST_LOG=info` (#12654).
