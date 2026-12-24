#!/bin/sh
# The interpreter a runtime_selftest recording gives its children (#12087): python on the frozen clock (shim.py).
exec "$SELFTEST_PY" -B "$(dirname "$0")/shim.py" "$@"
