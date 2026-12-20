Fixed
- `tm hook` no longer wraps a file read such as `cat /tmp/gate.txt` in `tm compress`; its output comes back raw. A chain with such a step runs unwrapped ([#13817](https://github.com/bobmatnyc/trusty-tools/issues/13817))
