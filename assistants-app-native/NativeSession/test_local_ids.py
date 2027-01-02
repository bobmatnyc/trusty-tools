"""Resolve identifier prefixes from the environment, local config and committed default."""
from pathlib import Path
import plistlib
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


class PasskeyDomain(unittest.TestCase):
    def test_unset_is_off_and_local_or_environment_sets_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp)
            (config / "Shared.xcconfig").write_text("TA_PASSKEY_DOMAIN =\n")
            self.assertEqual(local_ids.passkey_domain(config, {}), "")
            (config / "Local.xcconfig").write_text("TA_PASSKEY_DOMAIN = passkeys.example.test\n")
            self.assertEqual(local_ids.passkey_domain(config, {}), "passkeys.example.test")
            self.assertEqual(local_ids.passkey_domain(config, {"TA_PASSKEY_DOMAIN": "env.example.test"}),
                             "env.example.test")

    def test_committed_default_is_off(self):
        self.assertIsNone(local_ids.settings(local_ids.CONFIG / "Shared.xcconfig").get("TA_PASSKEY_DOMAIN"))

    def test_a_value_that_is_not_a_bare_host_stops(self):
        for value in ("https://passkeys.example.test", "passkeys.example.test/x", "Passkeys.Example.Test",
                      "localhost", "-a.example.test", "a b.example.test", "passkeys.example.test\n"):
            with self.subTest(value=value), self.assertRaises(SystemExit):
                local_ids.passkey_domain(local_ids.CONFIG, {"TA_PASSKEY_DOMAIN": value})


class MacEntitlements(unittest.TestCase):
    TEMPLATE = local_ids.CONFIG.parent / "NativeSession" / "TrustyAssistants.entitlements"

    def test_the_template_is_filled_from_the_settings(self):
        environ = {"DEVELOPMENT_TEAM": "TEAMIDABCD", "TA_APP_ID_PREFIX": "org.example.ta",
                   "TA_PASSKEY_DOMAIN": "passkeys.example.test"}
        entitlements = plistlib.loads(local_ids.mac_entitlements(self.TEMPLATE, local_ids.CONFIG, environ).encode())
        self.assertEqual(entitlements, {
            "com.apple.application-identifier": "TEAMIDABCD.org.example.ta.nativeprototype",
            "com.apple.developer.team-identifier": "TEAMIDABCD",
            "com.apple.developer.associated-domains": ["webcredentials:passkeys.example.test"]})

    def test_no_domain_or_no_team_stops(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = {"TA_APP_ID_PREFIX": "org.example.ta"}
            for missing, environ in (("TA_PASSKEY_DOMAIN", {"DEVELOPMENT_TEAM": "TEAMIDABCD"}),
                                     ("DEVELOPMENT_TEAM", {"TA_PASSKEY_DOMAIN": "passkeys.example.test"})):
                with self.subTest(missing=missing), self.assertRaisesRegex(SystemExit, missing):
                    local_ids.mac_entitlements(self.TEMPLATE, Path(tmp), {**base, **environ})

    def test_an_unknown_setting_stops(self):
        with self.assertRaises(SystemExit):
            local_ids.expand("$(OTHER)", {"TA_PASSKEY_DOMAIN": "passkeys.example.test"})


class ProdHost(unittest.TestCase):
    def test_environment_then_local_and_placeholder_is_unset(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = Path(tmp)
            (config / "Shared.xcconfig").write_text('TA_APP_ID_PREFIX = io.shared\n#include? "Local.xcconfig"\n')
            self.assertIsNone(local_ids.prod_host(config, {}))
            (config / "Local.xcconfig").write_text("TA_PROD_HOST = prod.example.invalid\n")
            self.assertIsNone(local_ids.prod_host(config, {}))
            (config / "Local.xcconfig").write_text("TA_PROD_HOST = gateway.example.org // local\n")
            self.assertEqual(local_ids.prod_host(config, {}), "gateway.example.org")
            self.assertEqual(local_ids.prod_host(config, {"TA_PROD_HOST": "env.example.org"}), "env.example.org")

    def test_committed_config_names_no_prod_host(self):
        self.assertNotIn("TA_PROD_HOST", local_ids.settings(local_ids.CONFIG / "Shared.xcconfig"))
        self.assertNotIn("TA_PROD_HOST", local_ids.settings(local_ids.CONFIG / "Local.xcconfig.example"))


if __name__ == "__main__":
    unittest.main()
