"""Resolve identifier prefixes from the environment, local config and committed default."""
from pathlib import Path
import tempfile
import unittest

import local_ids


class Prefix(unittest.TestCase):
    def test_environment_then_local_then_shared(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp)
            (config / "Shared.xcconfig").write_text('TA_SERVICE_ID_PREFIX = io.shared\n#include? "Local.xcconfig"\n')
            self.assertEqual(local_ids.prefix("TA_SERVICE_ID_PREFIX", config, {}), "io.shared")
            (config / "Local.xcconfig").write_text("// note\nTA_SERVICE_ID_PREFIX = org.example.override // kept\n")
            self.assertEqual(local_ids.prefix("TA_SERVICE_ID_PREFIX", config, {}), "org.example.override")
            self.assertEqual(local_ids.prefix("TA_SERVICE_ID_PREFIX", config, {"TA_SERVICE_ID_PREFIX": "net.env"}),
                             "net.env")

    def test_committed_default_is_neutral(self):
        self.assertEqual(local_ids.settings(local_ids.CONFIG / "Shared.xcconfig"),
                         {"TA_APP_ID_PREFIX": "io.trusty.assistants", "TA_SERVICE_ID_PREFIX": "io.trusty.assistants"})

    def test_unknown_key_and_missing_default_fail(self):
        with self.assertRaises(KeyError):
            local_ids.prefix("DEVELOPMENT_TEAM")
        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(SystemExit):
            local_ids.prefix("TA_APP_ID_PREFIX", Path(tmp), {})


class Team(unittest.TestCase):
    def test_environment_then_local_and_placeholder_is_unset(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp)
            self.assertIsNone(local_ids.team(config, {}))
            (config / "Local.xcconfig").write_text("DEVELOPMENT_TEAM = YOUR_TEAM_ID\n")
            self.assertIsNone(local_ids.team(config, {}))
            (config / "Local.xcconfig").write_text("DEVELOPMENT_TEAM = local-team\n")
            self.assertEqual(local_ids.team(config, {}), "local-team")
            self.assertEqual(local_ids.team(config, {"DEVELOPMENT_TEAM": "env-team"}), "env-team")


if __name__ == "__main__":
    unittest.main()
