"""Per-installation reverse-domain prefixes for the native app tools (#13125).

A prefix resolves, first match wins, from the environment variable of the same
name, the untracked Config/Local.xcconfig, then the neutral default in the
committed Config/Shared.xcconfig. Xcode reads the same two files, so a tool and
the built app agree. `python3 -I local_ids.py <KEY>` prints one prefix, or the
passkey domain for TA_PASSKEY_DOMAIN (empty when passkeys are off).
`python3 -I local_ids.py --entitlements <file>` prints the Mac app's
entitlements with the build settings filled in.
"""
import os
import re
import sys
from pathlib import Path

CONFIG = Path(__file__).resolve().parents[1] / "Config"
KEYS = ("TA_APP_ID_PREFIX", "TA_SERVICE_ID_PREFIX")
# The values Config/Local.xcconfig.example ships with; they mean "not set".
PLACEHOLDER_TEAM = "YOUR_TEAM_ID"
PLACEHOLDER_PROD_HOST = "prod.example.invalid"
ASSIGNMENT = re.compile(r"^\s*([A-Z_][A-Z0-9_]*)\s*=\s*(\S+)\s*(?://.*)?$")
PASSKEY_DOMAIN = "TA_PASSKEY_DOMAIN"
# A bare lower-case host name: labels of letters, digits and inner hyphens.
HOST = re.compile(r"^(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$")
SETTING = re.compile(r"\$\(([A-Z_][A-Z0-9_]*)\)")


def settings(path):
    """Plain `KEY = value` assignments of one xcconfig file; none when it is absent."""
    if not path.is_file():
        return {}
    return {match[1]: match[2] for match in map(ASSIGNMENT.match, path.read_text().splitlines()) if match}


def prefix(key, config=CONFIG, environ=os.environ):
    if key not in KEYS:
        raise KeyError(key)
    value = (environ.get(key) or settings(config / "Local.xcconfig").get(key)
             or settings(config / "Shared.xcconfig").get(key))
    if not value:
        raise SystemExit(f"{key} is not set in {config / 'Shared.xcconfig'}.")
    return value


def team(config=CONFIG, environ=os.environ):
    """DEVELOPMENT_TEAM from the environment, then Config/Local.xcconfig (#13125).

    None in a neutral clone: no Local.xcconfig, or the example's placeholder
    left in place. Shared.xcconfig never carries a team.
    """
    value = environ.get("DEVELOPMENT_TEAM") or settings(config / "Local.xcconfig").get("DEVELOPMENT_TEAM")
    return value if value and value != PLACEHOLDER_TEAM else None


def passkey_domain(config=CONFIG, environ=os.environ):
    """The passkey relying-party id; "" means passkeys are off (fail closed).

    Same order as `prefix`, but an unset value is not an error. A value that is
    not a bare host name stops the build rather than reach an entitlement.
    """
    value = (environ.get(PASSKEY_DOMAIN) or settings(config / "Local.xcconfig").get(PASSKEY_DOMAIN)
             or settings(config / "Shared.xcconfig").get(PASSKEY_DOMAIN) or "")
    if value and not HOST.fullmatch(value):
        raise SystemExit(f"{PASSKEY_DOMAIN} must be a bare host name, such as passkeys.example.test.")
    return value


def expand(text, values):
    """`text` with every `$(KEY)` replaced from `values`; an unknown or empty key stops."""
    def one(match):
        value = values.get(match[1])
        if not value:
            raise SystemExit(f"{match[1]} is not set; the entitlements need it.")
        return value
    return SETTING.sub(one, text)


def mac_entitlements(template, config=CONFIG, environ=os.environ):
    """The Mac app's entitlements: needs a team and a passkey domain."""
    values = {"DEVELOPMENT_TEAM": team(config, environ), "TA_APP_ID_PREFIX": prefix("TA_APP_ID_PREFIX", config, environ),
              PASSKEY_DOMAIN: passkey_domain(config, environ)}
    return expand(Path(template).read_text(), values)


def prod_host(config=CONFIG, environ=os.environ):
    """TA_PROD_HOST from the environment, then Config/Local.xcconfig (#14728).

    The Mac app's production host name. None when unset or left at the example's
    placeholder: the app then offers Dev only. Shared.xcconfig never carries it.
    """
    value = environ.get("TA_PROD_HOST") or settings(config / "Local.xcconfig").get("TA_PROD_HOST")
    return value if value and value != PLACEHOLDER_PROD_HOST else None


if __name__ == "__main__":
    if sys.argv[1] == "--entitlements":
        print(mac_entitlements(sys.argv[2]), end="")
    elif sys.argv[1] == PASSKEY_DOMAIN:
        print(passkey_domain())
    elif sys.argv[1] == "TA_PROD_HOST":
        # An unset Prod host prints an empty line.
        print(prod_host() or "")
    else:
        print(prefix(sys.argv[1]))
