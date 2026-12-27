#!/usr/bin/env python3
# #14140: secret and toolchain scan for the trusty-cloud node image and its
# build context. Run with `python3 -I`.
#
# Why: the node image must hold no credential (no AWS key, token, .env,
#   ~/.aws or ~/.ssh) and, as a coding image, no build toolchain and no sudo.
#   A grep over the final filesystem proves both; a scan of the build context
#   proves nothing outside the pinned commit entered the build.
# What:
#   scan_image.py image -      reads `docker export` tar from stdin. Fails on
#     a secret-named path, a secret-pattern match in any regular file, or a
#     file or symlink named cargo, rustc, gcc, cc, make, sudo or ssh in a bin,
#     sbin or libexec directory. No path is exempt.
#   scan_image.py context DIR  DIR holds src/ (a depth-1 clone of the SHA)
#     and node/ (this directory's files). Fails on any file in src/ that git
#     does not track at HEAD, a secret-named path anywhere, or a
#     secret-pattern match in node/ or in src/.git outside objects/. Tracked
#     file contents are not pattern-scanned: the repository carries redaction
#     test fixtures that look like keys, and none of src/ reaches the image.
#   A hit prints the path and the pattern name, never the matched value.
#   Exit 0 clean, 1 on a hit, 2 on a usage or read error.
# Test: gate.sh step (e); `scan_image.py selftest` feeds one synthetic hit
#   per rule, then scans image-like tars: a planted private key file and an
#   ssh binary must each FAIL the scan, and a clean tree must pass.
import base64
import io
import os
import re
import subprocess
import sys
import tarfile

# #14140: ssh too; the node clones over https and must not carry a client.
TOOLS = {"cargo", "rustc", "gcc", "cc", "make", "sudo", "ssh"}
BIN_DIRS = {"bin", "sbin", "libexec"}
SECRET_NAMES = {".env", ".netrc", ".git-credentials", ".npmrc", ".pypirc",
                "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"}
SECRET_DIRS = {".aws", ".ssh", ".gnupg", ".docker"}
# Each value is built from parts so this file never matches its own rules.
PATTERNS = [
    ("aws-access-key-id", re.compile(rb"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")),
    ("aws-secret-key", re.compile(
        rb"(?i)aws_secret_access_key\s*[=:]\s*[\"']?[A-Za-z0-9/+]{40}")),
    # #14140: a whole key block (BEGIN line, optional PEM headers, base64
    # body, END line), never the bare BEGIN/END pair OpenSSH binaries embed.
    # A line break may be a real newline or a JSON-escaped "\\n".
    ("private-key", re.compile(
        rb"-----BEGIN ((?:RSA |EC |DSA |OPENSSH |ENCRYPTED )?)PRIVATE" rb" KEY-----"
        rb"(?:\r?\n|\\n)"
        rb"(?:[A-Za-z0-9-]+: [^\r\n\\]*(?:\r?\n|\\n))*(?:\r?\n|\\n)?"
        rb"(?:[A-Za-z0-9+/=]{16,76}(?:\r?\n|\\n)){2,}"
        rb"(?:[A-Za-z0-9+/=]{1,76}(?:\r?\n|\\n))?"
        rb"-----END \1PRIVATE" rb" KEY-----")),
    ("github-token", re.compile(rb"\bgh[pousr]_[A-Za-z0-9]{36}\b")),
    ("github-pat", re.compile(rb"\bgithub_pat_[A-Za-z0-9_]{22,}")),
    ("slack-token", re.compile(rb"\bxox[abpr]-[0-9A-Za-z-]{10,}")),
    ("anthropic-key", re.compile(rb"\bsk-ant-[A-Za-z0-9_-]{20,}")),
]
EXAMPLE = b"EXAMPLE"


def name_hit(path):
    """The reason `path` is a secret-named path, or None."""
    parts = [p for p in path.split("/") if p not in ("", ".")]
    if not parts:
        return None
    base = parts[-1]
    if base in SECRET_NAMES or base.startswith(".env."):
        return "secret-name"
    if any(p in SECRET_DIRS for p in parts):
        return "secret-dir"
    if base == "credentials" and ".aws" in parts:
        return "secret-name"
    return None


def tool_hit(path):
    """True when `path` is a toolchain, sudo or ssh executable location."""
    parts = [p for p in path.split("/") if p not in ("", ".")]
    return len(parts) >= 2 and parts[-1] in TOOLS and parts[-2] in BIN_DIRS


def content_hits(data):
    """Pattern names found in `data`; an AWS key ending EXAMPLE is ignored."""
    found = []
    for name, rx in PATTERNS:
        for m in rx.finditer(data):
            if name == "aws-access-key-id" and m.group(0).endswith(EXAMPLE):
                continue
            found.append(name)
            break
    return found


def report(hits, mode, files):
    for path, why in hits:
        print(f"scan {mode}: HIT {why}: {path}")
    print(f"scan {mode}: files={files} hits={len(hits)}")
    return 1 if hits else 0


def scan_tar(stream):
    """(hits, regular-file count) for a tar stream of an image filesystem."""
    hits, files = [], 0
    with tarfile.open(fileobj=stream, mode="r|") as tar:
        for m in tar:
            path = m.name
            why = name_hit(path)
            if why:
                hits.append((path, why))
            if (m.isfile() or m.issym() or m.islnk()) and tool_hit(path):
                hits.append((path, "forbidden-binary"))
            if m.isfile():
                files += 1
                f = tar.extractfile(m)
                data = f.read() if f is not None else b""
                for name in content_hits(data):
                    hits.append((path, name))
    return hits, files


def scan_image(stream):
    hits, files = scan_tar(stream)
    return report(hits, "image", files)


def scan_context(root):
    src = os.path.join(root, "src")
    tracked = subprocess.run(
        ["git", "-C", src, "ls-files", "-z"], check=True,
        capture_output=True).stdout.split(b"\0")
    tracked = {t.decode("utf-8", "surrogateescape") for t in tracked if t}
    hits, files = [], 0
    for dirpath, dirnames, names in os.walk(root):
        rel_dir = os.path.relpath(dirpath, root)
        if rel_dir.split(os.sep)[:3] == ["src", ".git", "objects"]:
            dirnames[:] = []
            continue
        for n in names:
            files += 1
            rel = os.path.normpath(os.path.join(rel_dir, n))
            why = name_hit(rel)
            if why:
                hits.append((rel, why))
            in_git = rel.startswith("src" + os.sep + ".git" + os.sep)
            if rel.startswith("src" + os.sep) and not in_git:
                if rel[len("src") + 1:] not in tracked:
                    hits.append((rel, "untracked-in-context"))
                continue
            with open(os.path.join(dirpath, n), "rb") as fh:
                for name in content_hits(fh.read()):
                    hits.append((rel, name))
    return report(hits, "context", files)


def _tar(entries):
    """An in-memory tar of `(path, bytes)` regular files."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for path, data in entries:
            info = tarfile.TarInfo(path)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    buf.seek(0)
    return buf


def _planted_key(kind=b"RSA ", sep=b"\n", headers=b""):
    """A real-looking key block, built at run time so this file holds none."""
    lines = base64.encodebytes(bytes(range(256)) * 5).splitlines()
    mark = kind + b"PRIVATE" + b" KEY-----"
    return (b"-----BEGIN " + mark + sep + headers
            + sep.join(lines) + sep + b"-----END " + mark + sep)


def _header_pair():
    """What OpenSSH binaries embed: the BEGIN and END lines, no key."""
    mark = b"OPENSSH PRIVATE" + b" KEY-----"
    return b"-----BEGIN " + mark + b"\n\x00-----END " + mark + b"\n\x00"


def tar_cases():
    """Image-like trees: a planted key and an ssh binary FAIL; clean passes."""
    elf = b"\x7fELF\x02\x01\x01" + bytes(64)
    tool = b"tcode " + elf
    cases = [
        ([("usr/lib64/libfake.so.1", elf + _header_pair() + elf)], []),
        ([("usr/local/bin/tcode", tool), ("work/deploy.txt", _planted_key())],
         [("work/deploy.txt", "private-key")]),
        ([("usr/local/bin/tcode", tool), ("usr/bin/ssh", elf)],
         [("usr/bin/ssh", "forbidden-binary")]),
        ([("usr/local/bin/tcode", tool), ("usr/lib64/libz.so.1", elf)], []),
    ]
    return [scan_tar(_tar(entries))[0] == want for entries, want in cases]


def selftest():
    """Every rule must fire on a synthetic sample; exit 1 if one does not."""
    key = b"AKIA" + b"Q" * 16
    samples = [
        content_hits(key) == ["aws-access-key-id"],
        content_hits(b"AKIA" + b"Q" * 9 + EXAMPLE) == [],
        content_hits(_planted_key()) == ["private-key"],
        content_hits(_planted_key(b"OPENSSH ")) == ["private-key"],
        content_hits(_planted_key(b"", b"\\n")) == ["private-key"],
        content_hits(_planted_key(b"RSA ", b"\n",
                                  b"Proc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00FF\n\n"))
        == ["private-key"],
        content_hits(_header_pair()) == [],
        content_hits(b"-----BEGIN RSA PRIVATE" + b" KEY-----\n") == [],
        content_hits(b"gh" + b"p_" + b"a" * 36) == ["github-token"],
        content_hits(b"sk-" + b"ant-" + b"x" * 24) == ["anthropic-key"],
        name_hit("home/tc/.aws/config") == "secret-dir",
        name_hit("work/.env.local") == "secret-name",
        name_hit("root/.ssh/known_hosts") == "secret-dir",
        tool_hit("usr/bin/cargo") and tool_hit("usr/bin/cc"),
        tool_hit("usr/bin/sudo") and not tool_hit("usr/share/doc/make"),
        tool_hit("usr/bin/ssh"),
        name_hit("usr/local/bin/tcode") is None,
    ] + tar_cases()
    bad = [i for i, ok in enumerate(samples) if not ok]
    print(f"scan selftest: rules={len(samples)} failed={bad}")
    return 1 if bad else 0


def main(argv):
    if argv[1:] == ["selftest"]:
        return selftest()
    if len(argv) == 3 and argv[1] == "image" and argv[2] == "-":
        return scan_image(sys.stdin.buffer)
    if len(argv) == 3 and argv[1] == "context" and os.path.isdir(argv[2]):
        return scan_context(argv[2])
    print("usage: scan_image.py image - | context DIR | selftest",
          file=sys.stderr)
    return 2


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except (OSError, tarfile.TarError, subprocess.CalledProcessError) as e:
        print(f"scan: error: {e}", file=sys.stderr)
        sys.exit(2)
