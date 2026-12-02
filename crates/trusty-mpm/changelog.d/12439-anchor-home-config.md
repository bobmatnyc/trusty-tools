Security
- The trust-anchor floor now also guards `~/.trusty-tools/trusty-mpm/config.yaml` when `install.toml` moves `config_dir`. The Slack-read lift reads its `slack_read_allowlist` from that `$HOME` copy, so before this a session could add an entry there and lift the Slack-read deny (#12439).
