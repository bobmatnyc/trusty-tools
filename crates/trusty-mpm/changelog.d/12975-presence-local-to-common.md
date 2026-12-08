Changed

- The local presence check (`core::presence_local`) now lives in trusty-common behind its `presence-local` feature; `core::presence_local` re-exports it at the same paths, and `tm presence local`, `tm fleet bind`, `tm secrets unlock` and the project-directory delete behave as before. `objc2` and `block2` are no longer direct dependencies of trusty-mpm (Refs [#12975](https://github.com/bobmatnyc/trusty-tools/issues/12975))
