Added

- `ta plan install-agent --load` (and `ta runner install-agent --load`) loads
  the plist it wrote into launchd: `launchctl bootstrap gui/<uid>` when the job
  is not loaded, nothing when it is loaded and the plist did not change, and
  `bootout` then `bootstrap` when the plist changed, so a new environment
  takes effect. A second run neither fails nor loads the job twice.
  `--load --restart` also boots out and bootstraps a loaded job whose plist
  did not change; the signed install script passes it when it replaced the
  `ta` binary, so the job runs the new binary.
  `--dry-run --load` prints those steps and runs no launchctl.
  "Changed" is measured against a stamp written only after a successful load
  (`~/Library/Application Support/trusty-assistants/launchd/<label>.loaded`,
  the SHA-256 of the plist and of `ta`), so a run without `--load`, a failed
  load, or a `ta` replaced by an install that then failed still reloads the job
  on the next `--load`. Without
  `--load` nothing is loaded, as before
  ([#13141](https://github.com/bobmatnyc/trusty-tools/issues/13141)).
