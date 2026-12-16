Fixed
- The control-plane tmux backend now names its session `tm_<project>_<n>` and uses that one name to create, type into and kill the session. tmux 3.7 keeps a `:` in a session name and then cannot address it, so starting a session failed there. A start that fails after the session exists now kills that session ([#13643](https://github.com/bobmatnyc/trusty-tools/issues/13643))
