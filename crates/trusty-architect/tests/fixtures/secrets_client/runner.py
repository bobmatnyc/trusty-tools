"""Runs one frozen script with its secret lookup replaced by a stub (#12295 W3f-1).

Run: python3 -I runner.py <scripts dir> <world> <db-ro|secret-run> ARGS...
Why: HOLD D78 bars every Keychain read, so the goldens never run `tm secrets` or
`security`. The stub reads a synthetic value from the world instead:
db-ro's `secrets` source returns <world>/secret.url (after the script's own key
check); secret-run's resolver returns <world>/secrets/<KEY>, or "" when absent.
Everything else is the frozen script unchanged.
"""
import importlib.util
import os
import sys

SRC, W, NAME = sys.argv[1], sys.argv[2], sys.argv[3]
spec = importlib.util.spec_from_file_location(NAME.replace("-", "_"), os.path.join(SRC, NAME + ".py"))
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
sys.argv = [NAME + ".py"] + sys.argv[4:]


def _read(path):
    try:
        with open(path, encoding="utf-8") as f:
            return f.read().strip()
    except FileNotFoundError:
        return ""


if NAME == "db-ro":
    def stub_secrets(a, runner=None):
        mod._check_key(a.key)
        value = _read(os.path.join(W, "secret.url"))
        if not value:
            raise mod.DbRoError("keychain lookup failed (item missing, or access needs an interactive prompt)")
        return value

    mod.SOURCES["secrets"] = stub_secrets
else:
    mod.default_resolver = lambda project, key: _read(os.path.join(W, "secrets", key))

sys.exit(mod.main())
