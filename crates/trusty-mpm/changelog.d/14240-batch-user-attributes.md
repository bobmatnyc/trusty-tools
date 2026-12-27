Fixed
- The trial merges of a merge batch ignore the user's and the system's git attributes, templates and `GIT_*` variables; before, `* merge=union` in a user's attributes file turned a text conflict into a clean merge ([#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240))
