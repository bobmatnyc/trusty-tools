Fixed
- `RepoIdentity::derive` and the origin-remote read bound each git probe at 5 s (`git::PROBE_TIMEOUT`) through the new `git::output_bounded`, which kills and reaps a stalled child; a stalled probe yields no identity and a warning instead of a hang ([#13137](https://github.com/bobmatnyc/trusty-tools/issues/13137))
