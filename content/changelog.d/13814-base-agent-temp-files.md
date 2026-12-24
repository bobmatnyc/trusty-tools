Changed
- `BASE-AGENT.md` gains a temp-file rule: make one private directory with `d=$(mktemp -d)`, keep every temp file in it, delete only that path, and never delete by wildcard under `/tmp` or `/var/folders/*/*/T/` ([#13814](https://github.com/bobmatnyc/trusty-tools/issues/13814)).
