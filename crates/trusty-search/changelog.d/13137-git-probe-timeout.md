Fixed
- `search.index.create` no longer hangs on a root whose git probe stalls, such as a folder under `~/Library/CloudStorage`. The repo-identity probe and `head_sha` give up after 5 s, kill and reap git, log a warning naming the root, and the index registers without a remote identity ([#13137](https://github.com/bobmatnyc/trusty-tools/issues/13137))
