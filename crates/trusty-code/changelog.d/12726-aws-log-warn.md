Security

- `tcode` keeps the AWS SDK log targets (`aws_config`, `aws_credential_types`, `aws_runtime`, `aws_sigv4`, `aws_sdk_*`, `aws_smithy_*`) at `warn` or quieter for every subcommand, so `RUST_LOG=info` or `debug` no longer writes the AWS access key ID from `aws_config::profile::credentials` into the log. A `RUST_LOG` directive that names one of those targets still sets its level (#12726).
