"""public_leaks.py — the `check_content.py public-leaks` mode: a whole-tree private-content gate.

Why: the repository is public, and private content (rig facts, internal notes,
  personal processes, employer material) entered it with nothing to stop it.
  The Architect leak gate covered one subtree; this mode reuses its loader and
  matcher (load_leak_rules, leak_findings) over every tracked text file.
What: scans `git ls-files` (or the paths given, for the pre-commit hook) with
  scripts/public_leak_patterns.txt plus the PRIVATE_NAME class: names read
  from the out-of-tree file named by PUBLIC_LEAK_PRIVATE_NAMES_FILE. In CI that
  file is written from the PUBLIC_LEAK_PRIVATE_NAMES Actions secret, and an
  absent or empty file fails the run. Locally an unset variable runs without
  that lane and says NOT RUN on the result line; a set variable naming a
  missing, unreadable or empty file fails (#12444). Given paths may be
  root-relative or cwd-relative; given paths of which none is scanned fail.
  Strict mode, PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES=1 or --require-private-names,
  fails an unset names variable too (for a pre-push scan, #12444). The
  variable takes only 1 (on), or 0, empty or unset (off); any other value
  fails with USAGE.
  Result line (#12444): every run, OK or FAIL, prints exactly one line on
  stdout matching
    ^public-leaks: scanned=(N|-) given=N excluded=(N|-) baselined=(N|-) private_names=(RUN|NOT_RUN) result=(OK|FAIL)$
  where N is a decimal count. scanned: text files read. given: paths passed
  (0 for the whole tree). excluded: given paths skipped by design (own files,
  symlinks, binaries; 0 for the whole tree). baselined: hits counted against
  the baseline and allowlist. `-` means the run stopped before that count.
  private_names=RUN means the names file loaded and the lane ran. Human detail
  goes on other stdout lines and on stderr.
  Run it through check_content.py; run directly, this file refuses with exit 2.
  Hits of the pattern classes are counted per (path, pattern id) and compared
  with scripts/public_leak_baseline.tsv, which can only shrink: a count above
  the baseline fails, a count below it passes with a note, and an entry whose
  hits are all gone fails with "delete the entry". PRIVATE_NAME is never
  baselined: every hit fails unless its (path, sha256 of the matched run) pair
  is listed, with a hit count and a reason, in
  scripts/public_leak_private_allowlist.tsv. No matched text is printed.
  A PUB_* class applies only under PUBLISHED_PREFIXES (#11720). A file's own
  path is matched by every class that would apply to its content; OPERATOR_PATH
  reads the path as rooted, so a /home/ form counts only at the root (#11641).
  Regenerate the baseline: python3 scripts/check_content.py public-leaks --update-baseline
Test: scripts/check_public_leaks_selftest.sh
"""

import hashlib
import os
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

PATTERNS_REL = "scripts/public_leak_patterns.txt"
BASELINE_REL = "scripts/public_leak_baseline.tsv"
ALLOW_REL = "scripts/public_leak_private_allowlist.tsv"
# These name the patterns or paths they hunt for; every other file is scanned.
SELF_FILES = {PATTERNS_REL, BASELINE_REL, ALLOW_REL}
PRIVATE = "PRIVATE_NAME"
OPERATOR = "OPERATOR_PATH"
NAMES_ENV = "PUBLIC_LEAK_PRIVATE_NAMES_FILE"
STRICT_ENV = "PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES"
# #11720: a PUB_* class binds only the paths the project publishes.
PUB = "PUB_"
PUBLISHED_PREFIXES = ("docs/", "website/src/content/")
RUN_RE = re.compile(r"[A-Za-z0-9]+")
BASELINE_HEADER = (
    "# Public-content leak baseline: path<TAB>pattern-id<TAB>hit-count. Shrink-only.\n"
    "# Regenerate: python3 scripts/check_content.py public-leaks --update-baseline\n"
)


class _Hit:
    """The one Match method leak_findings reads."""

    def __init__(self, text):
        self.text = text

    def group(self, _):
        return self.text


class PrivateNames:
    """Private names matched as substrings of each alphanumeric run.

    Why: a name glued to other text (CamelCase, a suffix, digits, a plural)
      escapes a whole-word match, and the names cannot be committed (#11513).
    What: duck-types a compiled regex for leak_findings. Each name is lowercased
      to [a-z0-9]; each [A-Za-z0-9]+ run of the line is lowercased and every
      run holding any name is one hit, however many names it holds. A substring search over the whole run
      covers every case-change and letter/digit split of it.
    Test: selftest cases private-camel, private-glued, private-digits,
      private-plural, private-hyphen, private-underscore, private-url, private-at,
      private-allow-nested-names.
    """

    def __init__(self, names):
        self.names = names

    def finditer(self, line):
        low = line.lower()
        if not any(n in low for n in self.names):
            return
        for run in RUN_RE.finditer(low):
            # #11535: one hit per run, even when one name contains another.
            if any(name in run.group(0) for name in self.names):
                yield _Hit(run.group(0))

    def search(self, line):
        return next(self.finditer(line), None)


def _private_names(fail, strict=False):
    """Names from the out-of-tree file, or None only when the variable is unset outside CI.

    Why: a lane that cannot run must not read as clean (#12444).
    What: unset outside CI returns None, and run() marks the result line NOT
      RUN. Unset or empty in CI fails. Set to a missing, unreadable or empty
      file fails everywhere, naming the cause and never the file's text.
    Test: selftest cases private-unset-local, private-strict-unset,
      private-strict-flag-unset, private-strict-good, private-absent-local,
      private-dir-local, private-unreadable-local, private-empty-local,
      private-absent-ci, private-empty-ci.
    """
    path = os.environ.get(NAMES_ENV, "")
    in_ci = os.environ.get("CI") == "true" or os.environ.get("GITHUB_ACTIONS") == "true"
    ci_msg = (f"PATTERNS: {NAMES_ENV} is absent or empty in CI; set the "
              "PUBLIC_LEAK_PRIVATE_NAMES Actions secret (see scripts/public_leaks.py)")
    if not path:
        if in_ci:
            raise fail(ci_msg)
        if strict:  # #12444: opt-in for pre-push scans
            raise fail(f"PATTERNS: {NAMES_ENV} is unset and strict mode requires the {PRIVATE} lane "
                       f"({STRICT_ENV}=1 or --require-private-names)")
        return None
    # #12444: a set variable that names no usable file is an error, not a skip.
    if not Path(path).is_file():
        raise fail(f"PATTERNS: {NAMES_ENV} names no readable file; the {PRIVATE} lane cannot run")
    try:
        text = Path(path).read_text(encoding="utf-8")
    except (OSError, UnicodeError) as err:
        raise fail(f"PATTERNS: {NAMES_ENV} could not be read ({type(err).__name__}); "
                   f"the {PRIVATE} lane cannot run")
    names = []
    for line in text.splitlines():
        name = re.sub(r"[^a-z0-9]", "", line.strip().lower())
        if line.strip().startswith("#") or not name:
            continue
        if len(name) < 4:
            raise fail(f"PATTERNS: {NAMES_ENV}: a name needs 4+ letters or digits")
        names.append(name)
    if names:
        return PrivateNames(sorted(set(names)))
    if in_ci:
        raise fail(ci_msg)
    raise fail(f"PATTERNS: {NAMES_ENV} holds no name; the {PRIVATE} lane cannot run")


def _rules(load_leak_rules, root, fail, strict=False):
    """In-tree pattern rules plus the out-of-tree PRIVATE_NAME rule, when present."""
    patterns = Path(os.environ.get("PUBLIC_LEAK_PATTERNS") or root / PATTERNS_REL)
    rules = load_leak_rules(patterns, deny="")
    private = _private_names(fail, strict)
    return rules + [(PRIVATE, private, None)] if private else rules


def _given(root, paths, fail):
    """`(rels, missing)`: the given paths made root-relative, and those found nowhere.

    Why: a root-relative path given from a subdirectory resolved against the
      cwd, named no file, and the gate passed with 0 files scanned (#12444).
    What: a relative path is tried against the cwd and against the root, and
      every existing candidate inside the root is kept, so when both exist both
      are scanned. An absolute path is taken as is. A path whose candidates
      exist only outside the root, or point outside it, fails.
    Test: selftest cases rel-paths-subdir-hit, rel-paths-subdir-count,
      rel-paths-cwd-relative, rel-paths-shadow, paths-some-missing,
      paths-outside-root.
    """
    top = root.resolve()
    rels, missing = [], []
    for given in paths:
        p = Path(given)
        tries = [p] if p.is_absolute() else [Path.cwd() / p, top / p]
        found = [t.resolve() for t in tries if t.exists()]
        inside = [f for f in found if f.is_relative_to(top)]
        # #12444: keep every in-root candidate; cwd-first dropped a leaking root file.
        if inside:
            rels.extend(dict.fromkeys(f.relative_to(top).as_posix() for f in inside))
        elif found or not tries[-1].resolve().is_relative_to(top):
            raise fail(f"SCAN_PATHS: outside the scan root {top}: {given}")
        else:
            missing.append(given)
    return rels, missing


def _by_design(root, rel):
    """True for a given path the gate skips on purpose: its own files, a symlink, a binary (#12444)."""
    p = root / rel
    if rel in SELF_FILES or p.is_symlink():
        return True
    return p.is_file() and b"\0" in p.read_bytes()[:8192]


def _tracked(root, rels=None):
    if rels is None:
        out = subprocess.run(["git", "-C", str(root), "ls-files", "-z"], check=True, capture_output=True).stdout
        rels = [r for r in out.decode("utf-8", "surrogateescape").split("\0") if r]
    for rel in sorted(set(rels) - SELF_FILES):
        p = root / rel
        if p.is_file() and not p.is_symlink():
            data = p.read_bytes()
            if b"\0" not in data[:8192]:  # text files only
                yield rel, data


def read_baseline(path, fail):
    """`{(path, id): count}` from the TSV; a malformed row fails closed."""
    base = {}
    if not path.is_file():
        return base
    for num, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        f = line.split("\t")
        if len(f) != 3 or not f[2].isdigit() or int(f[2]) < 1:
            raise fail(f"BASELINE: {BASELINE_REL}:{num}: expected path<TAB>pattern-id<TAB>count>=1")
        if f[1] == PRIVATE:
            raise fail(f"BASELINE: {BASELINE_REL}:{num}: PRIVATE_NAME is never baselined; "
                       f"remove the name, or list the path with a reason in {ALLOW_REL}")
        base[(f[0], f[1])] = int(f[2])
    return base


def _allow_keys(rel):
    """The allowlist forms that name `rel`: the plain path and `sha256:<hex of the path>`.

    Why: a path that itself spells a private name cannot sit in the allowlist in
      clear text, and the allowlist is exempt from scanning (#11513).
    What: a row may give `sha256:` plus the hex SHA-256 of the UTF-8 path; it
      matches that one file only, never a directory tree.
    Test: selftest cases private-allow-digest, private-allow-digest-stale.
    """
    return {rel, "sha256:" + hashlib.sha256(rel.encode("utf-8")).hexdigest()}


DIGEST_RE = re.compile(r"sha256:[0-9a-f]{64}")


def _token_key(token):
    """`sha256:<hex>` of a matched run, the only form a token takes in the allowlist."""
    return "sha256:" + hashlib.sha256(token.encode("utf-8")).hexdigest()


def read_allowlist(path, fail):
    """`{(path-key, token-digest): [allowed, used]}` of PRIVATE_NAME hits accepted.

    Why: deprecated aliases kept until the next major release (#11535) must
      pass, but neither a whole-file exemption nor an unbounded row may let a
      new private name through, and the allowlist must not spell the names.
    What: rows are path<TAB>sha256:<hex of token><TAB>count<TAB>reason naming an
      issue (#N). path is the plain path or `sha256:<hex of the path>`; token is
      the lowercased alphanumeric run the hit matched. count caps the row's hits
      the way a baseline row does. A duplicate (path, token) row fails.
    Test: selftest cases private-allowlisted, private-allow-other-token,
      private-allow-other-path, private-allow-count-grew,
      private-allow-count-shrank, private-allow-duplicate, private-allow-stale,
      private-allow-reason.
    """
    allowed = {}
    if not path.is_file():
        return allowed
    for num, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        f = line.split("\t")
        if (len(f) != 4 or not DIGEST_RE.fullmatch(f[1]) or not f[2].isdigit() or int(f[2]) < 1
                or not re.search(r"#[0-9]+", f[3])):
            raise fail(f"ALLOWLIST: {ALLOW_REL}:{num}: expected "
                       "path<TAB>sha256:<hex of token><TAB>count>=1<TAB>reason naming an issue (#N)")
        if (f[0], f[1]) in allowed:
            raise fail(f"ALLOWLIST: {ALLOW_REL}:{num}: duplicate (path, token) row")
        allowed[(f[0], f[1])] = [int(f[2]), 0]
    return allowed


def _excused(allow, cls, rel, token):
    """True when a PRIVATE_NAME hit's (path, token) pair has a row; counts the use."""
    if cls != PRIVATE:
        return False
    tok = _token_key(token)
    for key in _allow_keys(rel):
        if (key, tok) in allow:
            allow[(key, tok)][1] += 1
            return True
    return False


def _path_tokens(cls, rx, rel):
    """The runs of `rel` that `rx` matches when the path itself is scanned.

    Why: a `src/tui/home/` source dir matched OPERATOR_PATH's `/home/<user>`
      form, while a path carrying a real home form must still fail (#11641).
    What: OPERATOR_PATH reads the path as `/` + rel and keeps a `/home/` match
      only at the root, so `home/<user>/x` fails and a home dir under src does
      not; its `/Users/` and `-Users-` forms match anywhere. Other classes read
      rel as is.
    Test: selftest cases own-path-home, own-path-home-root, own-path-users,
      own-path-pub.
    """
    if cls != OPERATOR:
        return [m.group(0) for m in rx.finditer(rel)]
    return [m.group(0) for m in rx.finditer("/" + rel)
            if m.start() == 0 or not m.group(0).startswith("/home/")]


def run(root, load_leak_rules, leak_findings, fail, paths=(), update=False, require_private=False):
    """Scan, then compare with (or rewrite) the shrink-only baseline; print the result line.

    Why: a pre-push step must be able to parse whether the scan ran in full (#12444).
    What: runs the scan and prints the one result line the module docstring
      defines, with result=OK or, on any exception, result=FAIL before re-raising.
    Test: selftest cases result-line-ok, result-line-fail, result-line-paths-fail,
      result-line-early-fail, result-line-strict-run, private-strict-env-true,
      result-line-strict-env-true.
    """
    st = {"scanned": "-", "given": len(paths), "excluded": "-", "baselined": "-", "private_names": "NOT_RUN"}
    try:
        # #12444: only 1 or 0; a value like `true` must not silently mean off.
        env = os.environ.get(STRICT_ENV, "")
        if env not in ("", "0", "1"):
            raise fail(f"USAGE: {STRICT_ENV} must be 1 or 0")
        strict = require_private or env == "1"
        _run(root, load_leak_rules, leak_findings, fail, paths, update, strict, st)
    except BaseException:
        _result(st, "FAIL")
        raise
    _result(st, "OK")


def _result(st, verdict):
    print(f"public-leaks: scanned={st['scanned']} given={st['given']} excluded={st['excluded']} "
          f"baselined={st['baselined']} private_names={st['private_names']} result={verdict}", flush=True)


def _run(root, load_leak_rules, leak_findings, fail, paths, update, strict, st):
    rules = _rules(load_leak_rules, root, fail, strict)
    have_private = any(cls == PRIVATE for cls, _, _ in rules)
    st["private_names"] = "RUN" if have_private else "NOT_RUN"
    if paths:
        rels, missing = _given(root, paths, fail)
        files = list(_tracked(root, rels))
        excluded = sum(1 for rel in set(rels) if _by_design(root, rel))
        st["scanned"], st["excluded"] = len(files), excluded
        # #12444: fail only when a given path could not be looked at; by-design skips count as seen.
        if not files and (missing or excluded < len(set(rels))):
            raise fail(f"SCAN_PATHS: 0 of {len(paths)} given path(s) scanned: {len(missing)} not found, "
                       f"{len(set(rels)) - excluded} not a regular file, {excluded} excluded by design")
        if missing:
            print(f"check_content public-leaks: {len(missing)} given path(s) not found, not scanned: "
                  + ", ".join(missing), file=sys.stderr)
        seen = {rel for rel, _ in files}
        odd = sorted(r for r in set(rels) if r not in seen and not _by_design(root, r))
        if odd:  # #12444: a directory or other non-file given beside scanned files is named
            print(f"check_content public-leaks: {len(odd)} given path(s) not a regular file, not scanned: "
                  + ", ".join(odd), file=sys.stderr)
    else:
        files = list(_tracked(root))
        st["scanned"], st["excluded"] = len(files), 0
        if not files:
            raise fail("SCAN_ROOT: git ls-files returned no text files")
    # #12444: name the lane that did not run, on stderr and on the result line.
    lane = "" if have_private else f"; {PRIVATE} lane NOT RUN ({NAMES_ENV} unset)"
    if lane:
        print(f"WARNING check_content public-leaks: {lane[2:]}; private names were not checked", file=sys.stderr)
    allow = read_allowlist(root / ALLOW_REL, fail)
    hits, lines = Counter(), {}
    pub_rules = [r for r in rules if r[0].startswith(PUB)]
    rules = [r for r in rules if not r[0].startswith(PUB)]
    published = [(rel, data) for rel, data in files if rel.startswith(PUBLISHED_PREFIXES)]
    for cls, rel, num, shown in leak_findings(files, rules) + leak_findings(published, pub_rules):
        if _excused(allow, cls, rel, shown):
            continue
        hits[(rel, cls)] += 1
        lines.setdefault((rel, cls), num)
    for rel, _ in files:  # a path that itself names a private place is a hit too
        for cls, rx, ok in rules + (pub_rules if rel.startswith(PUBLISHED_PREFIXES) else []):
            bad = [t for t in _path_tokens(cls, rx, rel) if ok is None or not ok.fullmatch(t)]
            if any(not _excused(allow, cls, rel, tok) for tok in bad):
                hits[(rel, cls)] += 1
                lines.setdefault((rel, cls), 0)
    st["baselined"] = sum(hits.values())
    errors, notes = [], 0
    if have_private:
        scanned_keys = {k for r, _ in files for k in _allow_keys(r)}
        for (key, _), (cap, used) in sorted(allow.items()):
            if used > cap:  # #11535: shrink-only, like the baseline
                errors.append(f"{PRIVATE}: {key}: {used} allowlisted hit(s), {ALLOW_REL} allows {cap}")
            elif not used and (not paths or key in scanned_keys):
                errors.append(f"STALE_ALLOWLIST: {key}: a row matches no PRIVATE_NAME hit — delete the row from {ALLOW_REL}")
            elif used < cap and not paths:
                notes += 1
    baseline_path = root / BASELINE_REL
    if update:
        if paths:
            raise fail("USAGE: --update-baseline scans the whole tree; pass no paths")
        rows = sorted(f"{rel}\t{cls}\t{n}\n" for (rel, cls), n in hits.items() if cls != PRIVATE)
        baseline_path.write_text(BASELINE_HEADER + "".join(rows), encoding="utf-8")
        print(f"check_content public-leaks: baseline rewritten, {len(rows)} entr(y/ies)")
        return
    base = read_baseline(baseline_path, fail)
    scanned = {rel for rel, _ in files}
    for key, n in sorted(hits.items()):
        allowed = base.get(key, 0)
        if n > allowed:
            errors.append(f"{key[1]}: {key[0]}:{lines[key]}: {n} hit(s), baseline allows {allowed}")
        elif n < allowed:
            notes += 1
    for key, n in sorted(base.items()):
        if key not in hits and (not paths or key[0] in scanned):
            errors.append(f"STALE_BASELINE: {key[0]} {key[1]}: no hit left — delete the entry from {BASELINE_REL}")
    if errors:
        errors.append("Remove the private content, or move it out of tree; see the header of " + PATTERNS_REL)
        raise fail("\n".join(errors))
    shrink = f"; {notes} baseline count(s) can shrink (run --update-baseline, or lower the allowlist count)" if notes else ""
    given = f" of {len(paths)} path(s) given" if paths else ""  # #12444: the count is checkable
    if paths and excluded:
        given += f"; {excluded} excluded by design"
    print(f"check_content public-leaks: {len(files)} file(s) scanned{given}, "
          f"{sum(hits.values())} baselined hit(s) — OK{shrink}{lane}")


if __name__ == "__main__":
    # #12444: a library run directly scanned nothing and exited 0; refuse instead.
    print("public_leaks.py is a library; run: python3 scripts/check_content.py public-leaks [PATH ...]",
          file=sys.stderr)
    _result({"scanned": "-", "given": len(sys.argv) - 1, "excluded": "-", "baselined": "-",
             "private_names": "NOT_RUN"}, "FAIL")
    sys.exit(2)

