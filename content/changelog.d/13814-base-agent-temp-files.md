Changed
- `BASE-AGENT.md` gains a cleanup rule: delete only paths that the same run created and recorded by full name, never by pattern (`rm` with a glob, `find -delete`, a name prefix). It names `/tmp`, `/private/tmp` and `/var/folders`, with a right example (`d=$(mktemp -d)`, then `rm -rf "$d"`) and a wrong one ([#13814](https://github.com/bobmatnyc/trusty-tools/issues/13814)).
