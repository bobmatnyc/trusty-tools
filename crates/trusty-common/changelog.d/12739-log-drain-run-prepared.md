Added
- `log_drain::run_prepared` uploads caller-built bodies with the same manifest skip and put as `run_once`, and calls a hook after each confirmed put; a hook error keeps the file out of the manifest so the next pass retries it. Also adds `log_drain::gzip_body`, a `log_drain::Bytes` re-export, and the `launchd_labels::ARCHIVE` label (#12739).
- `credentials::shape_redact::{redact, Redacted}`: the credential-shape detectors from trusty-delegation-guard, moved unchanged; the `credentials` feature now enables `regex` (#12739).
