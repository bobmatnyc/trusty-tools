Fixed
- tm's own sends into the Architect leave copy mode first also when `tm fleet init --session` started the Architect under another name: the launch record names the session, not the fixed `tm-architect`. When a launch record does not read, every send leaves copy mode first ([#14264](https://github.com/bobmatnyc/trusty-tools/issues/14264)).
