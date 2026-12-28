Fixed
- Architect poller: the daily ledger check is `unknown`, not `ok`, when one session name runs on two tmux servers and the directory of one could not be read. The result names each session it could not read as "not judged" ([#14244](https://github.com/bobmatnyc/trusty-tools/issues/14244))
