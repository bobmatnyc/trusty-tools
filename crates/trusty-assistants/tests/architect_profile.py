"""Isolated package acceptance. Run directly with TA_TEST_BIN set to the built ta."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "prototype/chat"))
import architect_chat

FAKE = """#!/usr/bin/env python3
import json, sys
assert sys.argv[1:] == ['serve']
for line in sys.stdin:
    message = json.loads(line)
    if message.get('method') != 'tools/call':
        continue
    params = message['params']
    name = params['name']
    if name == 'architect_send':
        assert params['arguments']['sender'] == 'TA-Architect'
    if name == 'architect_get_reply':
        assert params['arguments']['id'] == '123456789abc'
    result = {'architect_status':'ok','architect_send':'queued id=123456789abc kind=question',
              'architect_get_reply':'fixture answer'}[name]
    print(json.dumps({'id':message['id'],'result':{'content':[{'type':'text','text':result}]}}))
"""

class ArchitectProfile(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name)
        root = home / "assistants"
        self.profile = shutil.copytree(ROOT / "assets/architect", root / "architect", symlinks=True)
        binary = home / ".cargo/bin/trusty-architect-mcp"
        binary.parent.mkdir(parents=True)
        binary.write_text(FAKE)
        binary.chmod(0o700)
        self.enterContext(patch.dict(os.environ, HOME=str(home), TA_ASSISTANTS_DIR=str(root),
                                     TA_ARCHITECT_ROOT=str(home)))

    def test_list(self):
        result = subprocess.check_output([os.environ["TA_TEST_BIN"], "list"], text=True)
        self.assertEqual(result.splitlines(), ["architect"])

    def test_identity(self):
        config = tomllib.loads((self.profile / "config.toml").read_text())
        self.assertEqual(config["id"], "architect")
        self.assertEqual(config["memory"], {"palace":"ta-architect", "fan_out":[]})
        self.assertTrue(config["ask"]["model"].startswith("bedrock/"))
        self.assertIn("opus", config["ask"]["model"])

    def test_advisory(self):
        config = tomllib.loads((self.profile / "config.toml").read_text())
        self.assertEqual(config["architect"], {"authority":"advisory"})
        self.assertIn("Never claim owner authority", (self.profile / "instructions.md").read_text())
        rule = (self.profile / "skills/architect-decisions/instructions.md").read_text()
        self.assertIn("do not relay", rule)
        self.assertIn("Architect dashboard", rule)

    def test_skills(self):
        skills = list((self.profile / "skills").iterdir())
        self.assertEqual({d.name for d in skills}, {"architect", "architect-status",
                         "architect-follow-up", "architect-decisions"})
        for item in self.profile.rglob("*"):
            self.assertFalse(item.is_symlink())
            if not item.is_dir():
                self.assertTrue(item.is_file() and 0 < item.stat().st_size <= 65536)
        for directory in skills:
            skill = tomllib.loads((directory / "skill.toml").read_text())
            self.assertEqual(skill["name"], directory.name)
            self.assertTrue(skill["description"].strip())
            self.assertEqual(skill["native_tools"], [])
            self.assertTrue((directory / "instructions.md").read_text().strip())

    def test_fake_transport(self):
        self.assertEqual(architect_chat.call("architect_status", {}), "ok")
        result = architect_chat.call("architect_send", dict(sender=architect_chat.SENDER,
                                     text="Fixture question?", kind="question"))
        mid = architect_chat.ID.match(result)[1]
        self.assertEqual(architect_chat.call("architect_get_reply", {"id":mid}), "fixture answer")

if __name__ == "__main__":
    unittest.main()
