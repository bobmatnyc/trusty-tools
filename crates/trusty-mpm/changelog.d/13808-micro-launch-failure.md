Fixed

- A `tcode-micro` launch that fails at once, for example when no sandbox is available, is now reported as a failed launch ([#13775](https://github.com/bobmatnyc/trusty-tools/issues/13775)). The micro launch line prints `tcode`'s exit status when it exits, and the post-launch check reads it: a failure status marks the session errored and the spawn or resume reply carries the reason, where before it read as a success and the session later showed `Stopped`, like a finished run. A micro run that ends normally, or is still running when the check ends, is unchanged.
