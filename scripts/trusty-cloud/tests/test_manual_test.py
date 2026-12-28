"""The README's "Test a saved patch by hand", run as it is written (#14479).

Why: the operator pastes it on his own Mac, and the patch is the coder's: nothing of it may run there, and a tree that is
not the recorded one must not be tested.
What: its shell blocks from the README, in bash and zsh, on a run directory with a real patch. `ssh` and `docker` pass the
command on to this host, with an empty home, as in a container.
Test: this file.
"""
# #14479: the manual test path.

import json
import shutil
import subprocess
import unittest
from pathlib import Path

from tc_run import nodes, ops
from tests.test_completion import CompletionCase, setUpModule  # noqa: F401 - the known_hosts
from tests.test_stop_paths import git

SHELLS = [[shutil.which(name), *flags] for name, *flags in (("bash", "--norc"), ("zsh", "-f")) if shutil.which(name)]
README = (Path(nodes.__file__).parents[1] / "README.md").read_text()
ME = ("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false")


class ManualTest(CompletionCase):
    def setUp(self):
        super().setUp()
        (self.repo / "a.txt").write_text("a\n")
        (self.repo / "ignored.log").write_text("tracked although ignored\n")
        (self.repo / ".gitignore").write_text("*.log\n")
        git("add", "-A", "-f", cwd=self.repo)
        git(*ME, "commit", "-qm", "a", cwd=self.repo)
        part = README.split("## Test a saved patch by hand\n")[1].split("\n## ")[0].split("```\n")
        self.evo_line = next(line for line in README.splitlines() if line.startswith("evo() {"))
        self.blocks = part[1], part[3]
        self.ran, self.asked, self.home = self.tmp / "ran-on-the-mac", self.tmp / "asked", self.tmp / "home"
        tools, box = self.tmp / "tools", self.tmp / "box"
        for folder in (tools, box, self.home):
            folder.mkdir()
        (tools / "ssh").write_text(f'#!/bin/sh\necho >> {self.asked}\nfor last; do :; done\nexec sh -c "$last"\n')
        (tools / "docker").write_text('#!/bin/sh\nwhile [ $# -gt 0 ] && [ "$1" != test:1 ]; do shift; done\n[ $# -gt 1 ] || exit 125\nshift\n'
                                      f'exec env -i PATH="$PATH" HOME={box} TMPDIR={box} TC_TEST="$TC_TEST" "$@"\n')
        for tool in tools.iterdir():
            tool.chmod(0o755)
        self.host_env = {"PATH": f"{tools}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin", "HOME": str(self.home),
                         "TMPDIR": str(self.tmp), "TC_KNOWN_HOSTS": "/dev/null", "TC_NODE_HOST": "node.example.invalid"}

    def run_with(self, test, **files):
        """A run directory whose patch adds or changes `files` (name -> text)."""
        self.launch(test=test)
        state = self.agent.state
        ops.prepare_source(state, self.rd)
        for name, text in files.items():
            (self.repo / name).parent.mkdir(exist_ok=True)
            (self.repo / name).write_text(text)
            (self.repo / name).chmod(0o755)
        git("add", "-A", cwd=self.repo)
        out = [subprocess.run(["git", *args], cwd=self.repo, capture_output=True, check=True).stdout
               for args in (("diff", "--cached", "--binary", "HEAD"), ("write-tree",))]
        git("reset", "-q", "--hard", cwd=self.repo)
        self.rd.patch.write_bytes(out[0])
        state["patch"] = {"tree": out[1].decode().strip(), "bytes": len(out[0])}
        self.rd.save(state)

    def paste(self, shell, *runs, between=":"):
        """Both blocks, one after the other, for each run directory, in one shell; `between` runs before the last block."""
        text = [self.evo_line, *(block.replace("<run directory>", str(run)) for run in runs for block in self.blocks)]
        text = "\n".join([*text[:-1], between, text[-1]])
        return subprocess.run([*shell, "-c", text], capture_output=True, text=True, timeout=60, cwd=self.tmp, env=self.host_env)

    def test_it_tests_the_patched_tree_and_gives_the_tests_exit_code(self):
        for shell in SHELLS:
            for files, want in (({"a.txt": "a\nit's new\n"}, 0), ({"a.txt": "a\nit's new\n"}, 3), ({}, 0), ({}, 3)):
                with self.subTest(shell=shell[0], patched=bool(files), want=want):
                    self.run_with(f"grep -q \"it's new\" a.txt; [ $? = {0 if files else 1} ] && test -f ignored.log && exit {want}", **files)
                    done = self.paste(shell, self.rd.path)
                    self.assertIn(f"test exit {want}\n", done.stdout, done.stderr)
                    self.assertNotIn("STOP", done.stdout)

    def test_nothing_of_the_patch_runs_on_the_mac(self):
        """Modules that python could import, programs with the names of tools, git's attributes, filters and hooks, and text
        that a shell could expand. The operator's own git settings name a filter, a hooks folder and a monitor by relative
        path: they are found in the patched tree when a git command works in it."""
        mark = f"echo x >> {self.ran}\n"
        python = f"open({str(self.ran)!r}, 'a').write('python')\nraise SystemExit(9)\n"
        hostile = {**{f"{name}.py": python for name in ("json", "sys", "shlex", "encodings", "codecs", "sitecustomize", "usercustomize")},
                   **{name: "#!/bin/sh\n" + mark for name in ("git", "python3", "tar", "mktemp", "env", "ssh", "filter.sh")},
                   **{f"hooks/{name}": "#!/bin/sh\n" + mark for name in ("post-index-change", "reference-transaction", "post-checkout", "pre-commit")},
                   ".gitattributes": "* filter=evil diff=evil text eol=lf\n", ".gitmodules": "[submodule \"x\"]\n\tpath = x\n\turl = ./x\n",
                   ".gitconfig": "[core]\n\tfsmonitor = ./filter.sh\n"}
        self.run_with(f": '$(touch {self.ran})' '`touch {self.ran}`'; test -f json.py && test -f .gitattributes", **hostile)
        (self.home / ".gitconfig").write_text(
            '[filter "evil"]\n\tclean = "./filter.sh; cat"\n\tsmudge = "./filter.sh; cat"\n[core]\n\thooksPath = hooks\n\tfsmonitor = ./filter.sh\n')
        for shell in SHELLS:
            with self.subTest(shell=shell[0]):
                self.ran.unlink(missing_ok=True)
                done = self.paste(shell, self.rd.path)
                self.assertFalse(self.ran.exists(), self.ran.read_text() if self.ran.exists() else "")
                self.assertIn("test exit 0\n", done.stdout, done.stderr)

    def test_a_tree_that_is_not_the_recorded_one_is_not_tested(self):
        """Also after a good run in the same shell, and when nothing of the run can be read."""
        self.run_with("true", **{"a.txt": "new\n"})
        good, state = self.rd.path, self.rd.load()
        bad = {}
        for name in ("wrong tree", "no tree", "wrong commit", "no patch", "cut patch", "no source"):
            bad[name] = self.tmp / name.replace(" ", "-")
            shutil.copytree(good, bad[name], ignore=shutil.ignore_patterns("*.sock"))
            rd, change = type(self.rd)(bad[name]), dict(state)
            if name in ("wrong tree", "no tree"):
                change["patch"] = {**state["patch"], "tree": "1" * 40 if name == "wrong tree" else None}
            if name == "wrong commit":
                change["sha"] = "2" * 40
            if name == "no source":
                change["source_dir"] = str(self.tmp / "nowhere")
            if "patch" in name:
                rd.patch.write_bytes(rd.patch.read_bytes()[:-8] if "cut" in name else b"")
            rd.save(change)
        bad["no run"] = self.tmp / "nothing"
        for shell in SHELLS:
            for name, run in bad.items():
                for first in ((), (good,)):
                    with self.subTest(shell=shell[0], run=name, after_a_good_one=bool(first)):
                        self.asked.unlink(missing_ok=True)
                        done = self.paste(shell, *first, run)
                        self.assertEqual(done.stdout.count("test exit"), len(first), done.stdout + done.stderr)
                        self.assertEqual(len(self.asked.read_text()) if self.asked.exists() else 0, len(first), "the node was asked")
                        self.assertIn("STOP", done.stdout)

    def test_without_a_test_command_or_an_image_no_test_runs_and_the_block_says_why(self):
        """Missing, null, empty or no text in run.json, and a run.json that cannot be read any more after the first block."""
        self.run_with("true", **{"a.txt": "new\n"})
        good, state, bad = self.rd.path, self.rd.load(), self.tmp / "bad"
        shutil.copytree(good, bad, ignore=shutil.ignore_patterns("*.sock"))
        record = bad / "run.json"
        whole = {key: value for key, value in state.items() if key not in ("test", "test_image")}
        cases = [(key, {**whole, "test": "true", "test_image": "test:1", key: value}, ":")
                 for key in ("test", "test_image") for value in (None, "", " \n", 7, ["true"])]
        cases += [("test", {**whole, "test_image": "test:1"}, ":"), ("test_image", {**whole, "test": "true"}, ":")]
        cases += [("test", state, f"{change} {record}") for change in ("rm -f", "chmod 000", "echo '{' >", ": >", "echo null >")]
        for shell in SHELLS:
            for key, content, between in cases:
                for first in ((), (good,)):
                    value = content.get(key, "missing")
                    with self.subTest(shell=shell[0], key=key, value=value, between=between, after_a_good_one=bool(first)):
                        self.asked.unlink(missing_ok=True)
                        record.unlink(missing_ok=True)
                        record.write_text(json.dumps(content))
                        done = self.paste(shell, *first, bad, between=between)
                        self.assertEqual(done.stdout.count("the recorded tree is in"), len(first) + 1, done.stderr)
                        self.assertEqual(done.stdout.count("test exit"), len(first), done.stdout + done.stderr)
                        self.assertEqual(len(self.asked.read_text()) if self.asked.exists() else 0, len(first), "the node was asked")
                        self.assertIn("STOP: no test was run: run.json gave no test command or no image", done.stdout)
                        self.assertRegex(done.stderr, rf"(^|\n)(cannot read )?{key} in {record}")


if __name__ == "__main__":
    unittest.main()
