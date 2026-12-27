"""The node image runs the rustup installer only after its checksum matched.

What: the installer step of `container/Dockerfile`, run by `sh` with `uname`, `curl` and `sha256sum` as shell functions
over a local file. No container, no network.
Test: this file.
"""

import hashlib
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

DOCKERFILE = Path(__file__).resolve().parent.parent / "container" / "Dockerfile"
STUBS = """
uname() { echo "$ARCH"; }
curl() { while [ "$#" -gt 1 ]; do [ "$1" = -o ] && out=$2; shift; done; echo "$1" > "$DIR/url"; cp "$DIR/served" "$out"; }
sha256sum() { python3 -I -c 'import hashlib, sys
for line in sys.stdin:
    want, name = line.split()
    sys.exit(hashlib.sha256(open(name, "rb").read()).hexdigest() != want)'; }
"""


class RustupPinTest(unittest.TestCase):
    def setUp(self):
        self.text = DOCKERFILE.read_text()
        self.tmp = Path(tempfile.mkdtemp(prefix="tcu", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def install(self, arch, served):
        """Run the step for `arch` with `served` as the download, whose pinned checksum is that of `good`."""
        (step,) = [s for s in re.findall(r"^RUN (.*?[^\\])\n", self.text, re.M | re.S) if "--default-toolchain" in s]
        body = step.replace("\\\n", " ").replace("/tmp/rustup-init -y", "sh /tmp/rustup-init -y")
        (self.tmp / "served").write_text(served)
        env = {"PATH": "/usr/bin:/bin:/usr/sbin:/opt/homebrew/bin", "ARCH": arch, "DIR": str(self.tmp), "RUST_TOOLCHAIN": "1.0.0",
               "RUSTUP_VERSION": "9.9.9", "RUSTUP_SHA256_X86_64": self.sha("x86_64"),
               "RUSTUP_SHA256_AARCH64": self.sha("aarch64")}
        proc = subprocess.run(["sh", "-c", STUBS + body.replace("/tmp/rustup-init", f"{self.tmp}/rustup-init")],
                              env=env, capture_output=True, text=True, timeout=60)
        ran = self.tmp / "ran"
        args = ran.read_text().strip() if ran.exists() else None
        ran.unlink(missing_ok=True)
        return proc, args

    def good(self, arch):
        return f'# {arch}\necho "$@" > "$DIR/ran"\n'

    def sha(self, arch):
        return hashlib.sha256(self.good(arch).encode()).hexdigest()

    def test_the_installer_runs_only_when_its_checksum_matches(self):
        for arch in ("x86_64", "aarch64"):
            with self.subTest(arch=arch):
                proc, args = self.install(arch, self.good(arch))
                self.assertEqual((proc.returncode, args), (0, "-y --profile minimal --default-toolchain 1.0.0"), proc.stderr)
                self.assertEqual((self.tmp / "url").read_text().strip(),
                                 f"https://static.rust-lang.org/rustup/archive/9.9.9/{arch}-unknown-linux-gnu/rustup-init")
                proc, args = self.install(arch, self.good(arch) + "# tampered\n")
                self.assertNotEqual(proc.returncode, 0, "a mismatch must fail the build")
                self.assertIsNone(args, "the installer ran in spite of a mismatch")

    def test_an_architecture_with_no_pin_fails(self):
        proc, args = self.install("riscv64", self.good("x86_64"))
        self.assertNotEqual(proc.returncode, 0)
        self.assertIsNone(args)

    def test_the_pins_are_whole(self):
        self.assertNotIn("sh.rustup.rs", self.text)
        self.assertRegex(self.text, r"(?m)^ARG RUSTUP_VERSION=\d+\.\d+\.\d+$")
        self.assertEqual(len(set(re.findall(r"(?m)^ARG RUSTUP_SHA256_(?:X86_64|AARCH64)=([0-9a-f]{64})$", self.text))), 2)


if __name__ == "__main__":
    unittest.main()
