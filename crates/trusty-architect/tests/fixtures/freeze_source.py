"""Extracts the Architect scripts at a phase freeze commit and records where they came from (#12285).

Why: a golden is only a parity target when it names the frozen Python it was
recorded from (Architect ruling 07:05Z); the in-repo python/ copy is not it.
What: `extract(checkout, freeze)` writes `scripts/` at `freeze` into a temp
dir with `git archive` and returns that dir; `source(checkout, freeze, ran,
src)` is the golden's `source` record: the portable repo label, the full
commit, the `scripts/` tree id and the blob of each script that ran (every
module loaded from `src`, plus the `ran` names run as files). No home path
is written. Test: `briefs_golden_records_its_source`,
`profiles_golden_records_its_source`.
"""
import io, os, subprocess, sys, tarfile, tempfile

REPO = "architect"   # portable label of the Architect checkout


def _git(checkout, *args):
    return subprocess.run(["git", "-C", checkout, *args], check=True, capture_output=True).stdout


def extract(checkout, freeze):
    dest = tempfile.mkdtemp()
    with tarfile.open(fileobj=io.BytesIO(_git(checkout, "archive", freeze, "scripts"))) as tar:
        tar.extractall(dest, filter="data")
    return os.path.join(dest, "scripts")


def source(checkout, freeze, ran, src):
    names = set(ran)
    for mod in list(sys.modules.values()):
        f = getattr(mod, "__file__", None) or ""
        if f.startswith(src + os.sep):
            names.add(os.path.relpath(f, src))
    rev = lambda spec: _git(checkout, "rev-parse", spec).decode().strip()
    commit = rev(freeze + "^{commit}")
    return {"repo": REPO, "commit": commit, "scripts_tree": rev(commit + ":scripts"),
            "scripts": {n: rev(f"{commit}:scripts/{n}") for n in sorted(names)}}


# #12433: the bundled copy is the source of truth.
BUNDLED_REPO = "trusty-tools"   # portable label of the trusty-tools checkout
BUNDLED_DIR = "python/trusty-architect/scripts"


def extract_bundled(checkout, commit):
    """`python/trusty-architect/scripts` at `commit`, written to a temp dir; returns that dir."""
    dest = tempfile.mkdtemp()
    with tarfile.open(fileobj=io.BytesIO(_git(checkout, "archive", commit, BUNDLED_DIR))) as tar:
        tar.extractall(dest, filter="data")
    return os.path.join(dest, BUNDLED_DIR)


def bundled_source(checkout, commit, names):
    """The golden's `bundled_source` record: label, full commit, the scripts tree id and one blob per name."""
    rev = lambda spec: _git(checkout, "rev-parse", spec).decode().strip()
    full = rev(commit + "^{commit}")
    return {"repo": BUNDLED_REPO, "commit": full, "scripts_tree": rev(f"{full}:{BUNDLED_DIR}"),
            "scripts": {n: rev(f"{full}:{BUNDLED_DIR}/{n}") for n in sorted(names)}}


# #12291: a freeze export with some scripts replaced by their bundled copies (the bundled copy is the truth).
OVERLAID = ("technical_level.py",)


def overlay_bundled(src, tools, commit, names=OVERLAID):
    """Copy `names` from the bundled scripts at `commit` over the freeze export `src`; returns their `bundled_source`.

    The caller drops `names` from its freeze `source` record, so each script is attributed to the copy that ran.
    """
    import shutil
    bundled = extract_bundled(tools, commit)
    for n in names:
        shutil.copyfile(os.path.join(bundled, n), os.path.join(src, n))
    return bundled_source(tools, commit, names)
