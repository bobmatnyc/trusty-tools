"""proxy_policy.py — the Arm B deny check for the tool-loading study (#13697).

Why: Arm B enforces authorization at use. Every discovery or call path asks
  this module whether one tool id is allowed, and a policy the proxy cannot
  read must never turn into an allow.
What: `check(policy_path, tool_id)` reads the TOML file named by `--policy` on
  every call (no cache, so an edit applies at the next call) and returns a
  `Decision`. Shape: `[tools] allow = [globs]`, `deny = [globs]`, matched with
  `fnmatch.fnmatchcase` against the `<server>__<tool>` id. Deny wins; an id
  matching no allow glob is denied (`no_allow_match`); empty allow denies all.
  A missing flag, missing or unreadable file, a parse error, an unknown key or
  a wrong type is `policy_unreadable` and denies. There is no default path:
  the proxy reads only the file its own launch arguments name.
Test: scripts/tool_proxy/tests/test_tool_proxy.py (`PolicyTests`, `DenyTests`).
"""

from __future__ import annotations

import fnmatch
import tomllib
from dataclasses import dataclass

ALLOWED_TABLE_KEYS = frozenset({"allow", "deny"})


@dataclass(frozen=True)
class Decision:
    """One deny-check answer. `code` is None on allow, else `denied` or `policy_unreadable`."""

    allow: bool
    rule: str
    code: str | None
    detail: str = ""


class PolicyError(Exception):
    """The policy file could not be used; the caller must deny."""


def _glob_list(table: dict[str, object], key: str) -> list[str]:
    value = table.get(key, [])
    if not isinstance(value, list) or not all(isinstance(g, str) for g in value):
        raise PolicyError(f"[tools] {key} must be a list of strings")
    return value


def load(policy_path: str | None) -> tuple[list[str], list[str]]:
    """Read and validate the policy file; return (allow, deny) or raise PolicyError."""
    if not policy_path:
        raise PolicyError("no --policy file was given")
    try:
        with open(policy_path, "rb") as fh:
            data = tomllib.load(fh)
    except OSError as exc:
        raise PolicyError(f"cannot read policy file: {exc.strerror or exc}") from exc
    except ValueError as exc:  # TOMLDecodeError and UnicodeDecodeError both subclass it
        raise PolicyError(f"policy file is not valid TOML: {exc}") from exc
    unknown = set(data) - {"tools"}
    if unknown:
        raise PolicyError(f"unknown top-level key(s): {sorted(unknown)}")
    table = data.get("tools")
    if not isinstance(table, dict):
        raise PolicyError("policy file has no [tools] table")
    unknown = set(table) - ALLOWED_TABLE_KEYS
    if unknown:
        raise PolicyError(f"unknown [tools] key(s): {sorted(unknown)}")
    return _glob_list(table, "allow"), _glob_list(table, "deny")


def check(policy_path: str | None, tool_id: str) -> Decision:
    """Why/What: the one deny check; fail closed on any policy read problem.

    Test: `PolicyTests.test_unreadable_policy_denies`, `PolicyTests.test_malformed_policy_denies`.
    """
    try:
        allow, deny = load(policy_path)
    except PolicyError as exc:
        # #13697: a policy read failure denies; it never falls back to allow.
        return Decision(False, "policy_unreadable", "policy_unreadable", str(exc))
    for glob in deny:
        if fnmatch.fnmatchcase(tool_id, glob):
            return Decision(False, glob, "denied")
    for glob in allow:
        if fnmatch.fnmatchcase(tool_id, glob):
            return Decision(True, glob, None)
    return Decision(False, "no_allow_match", "denied")
