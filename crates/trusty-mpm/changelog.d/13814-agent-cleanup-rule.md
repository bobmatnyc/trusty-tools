Changed
- The instructions every bundled agent inherits now limit a cleanup to paths that the same run created and recorded by full name (except a role's own documented cleanup), never a pattern (`rm` with a glob, `find -delete`, a name prefix), and name `/tmp`, `/private/tmp` and `/var/folders` ([#13814](https://github.com/bobmatnyc/trusty-tools/issues/13814)).
