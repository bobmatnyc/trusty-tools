Fixed
- The architect's tm health read no longer reports `Socket is not connected` when tm replies and closes before the client half-closes its write side; that ENOTCONN from `shutdown` on macOS is now success and the buffered reply is read ([#12417](https://github.com/bobmatnyc/trusty-tools/issues/12417))
