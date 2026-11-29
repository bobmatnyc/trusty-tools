Fixed
- `prepare_session` and `prepare_session_with_style_and_native` now write the user-tier trust seed, statusLine seed and legacy-hook strip under `CLAUDE_CONFIG_DIR` when it is set, instead of `~/.claude`. With it unset the location is unchanged ([#12166](https://github.com/bobmatnyc/trusty-tools/issues/12166))
