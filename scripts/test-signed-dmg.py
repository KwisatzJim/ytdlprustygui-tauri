"""Exercise the release script with disposable files and local signing stubs."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("build-signed-dmg.sh")
IDENTITY = "Developer ID Application: Test (TEST123456)"
APP = "YT-DLP Rusty GUI.app"

# Run the script's actual file checks and staging on macOS. Replace every
# signing, notarization and disk image command before running the copy.
MOCKS = r"""
security() {
  printf '  1) 123ABC "%s"\n' "$TEST_IDENTITY"
  if [[ ${TEST_SECOND:-} ]]; then
    printf '  2) 456ABC "Developer ID Application: Other (OTHER)"\n'
  fi
}
lipo() { echo "${TEST_ARCHS:-arm64 x86_64}"; }
codesign() {
  case $1 in
    -d) printf 'Authority=%s\nTimestamp=now\nflags=0x10000(runtime)\n' "$TEST_IDENTITY" ;;
    --verify) ;;
    *) printf 'sign %s\n' "$*" >> "$TEST_LOG" ;;
  esac
}
hdiutil() {
  case $1 in
    create) touch "${!#}" ;;
    verify) ;;
    attach) /usr/bin/ditto "$stage" "$mount" ;;
    detach) rm -rf "$mount"; mkdir "$mount" ;;
  esac
}
xcrun() {
  printf '%s\n' "$*" >> "$TEST_LOG"
  if [[ $1 == notarytool ]]; then
    printf '{"status":"%s"}\n' "${TEST_STATUS:-Accepted}"
  fi
}
spctl() { echo "source=${TEST_GATEKEEPER:-Notarized Developer ID}"; }
"""


class SigningTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        self.script = scripts / SCRIPT.name
        source = SCRIPT.read_text()
        for cmd in ("security", "lipo", "codesign", "hdiutil", "xcrun", "spctl"):
            prefix = "/usr/sbin/" if cmd == "spctl" else "/usr/bin/"
            self.assertIn(prefix + cmd, source)
            source = source.replace(prefix + cmd, cmd)
        source = source.replace("$HOME/.config/ytdlprustygui", str(self.root))
        self.script.write_text(MOCKS + source)
        self.profile = self.root / "notary-profile"
        self.log = self.root / "log"
        self.output = self.root / "Release Output"
        self.bundle = self.root / APP
        contents = self.bundle / "Contents"
        contents.mkdir(parents=True)
        (contents / "Info.plist").write_text(json.dumps({
            "CFBundleIdentifier": "com.jim.ytdlprustygui",
            "CFBundleShortVersionString": "1.2.3",
            "CFBundleExecutable": "ytdlprustygui",
        }))
        (self.root / "tauri.conf.json").write_text(json.dumps({
            "identifier": "com.jim.ytdlprustygui", "version": "1.2.3",
        }))
        self.env = {
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "APP_PATH": str(self.bundle),
            "OUTPUT_DIR": str(self.output),
            "TEST_IDENTITY": IDENTITY,
            "TEST_LOG": str(self.log),
        }

    def run_script(self, *args, **env):
        return subprocess.run(
            ["/bin/bash", self.script, *args],
            env={**self.env, **env}, text=True, capture_output=True,
        )

    def test_local_signing_keeps_previous_run_and_skips_submission(self):
        for _ in range(2):
            result = self.run_script(NOTARY_PROFILE="Unused")
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(list(self.output.glob("*/SHA256SUMS"))), 2)
        self.assertNotIn("notarytool", self.log.read_text())
        self.assertNotIn(str(self.bundle), self.log.read_text())
        self.assertIn("--options runtime --timestamp", self.log.read_text())

    def test_profile_is_data_and_environment_has_priority(self):
        self.profile.write_text("Test $(touch injected)\n")
        result = self.run_script("--notarize")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.root / "injected").exists())
        self.assertEqual(self.log.read_text().count("--keychain-profile Test $(touch injected)"), 2)
        result = self.run_script("--notarize", NOTARY_PROFILE="Override")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_text().count("--keychain-profile Override"), 2)

    def test_preflight_stops_before_signing(self):
        self.assertNotEqual(self.run_script("--notarize").returncode, 0)
        self.profile.write_text("First\nSecond\n")
        self.assertNotEqual(self.run_script("--notarize").returncode, 0)
        self.assertNotEqual(self.run_script(TEST_ARCHS="arm64").returncode, 0)
        self.assertNotEqual(self.run_script(TEST_SECOND="true").returncode, 0)
        self.assertNotEqual(self.run_script(SIGNING_IDENTITY="-").returncode, 0)
        self.assertFalse(self.log.exists())

    def test_failed_notarization_or_gatekeeper_blocks_release(self):
        for env in ({"TEST_STATUS": "Invalid"}, {"TEST_GATEKEEPER": "Developer ID"}):
            result = self.run_script("--notarize", NOTARY_PROFILE="Test", **env)
            self.assertNotEqual(result.returncode, 0)
        self.assertFalse(list(self.output.glob("*/SHA256SUMS")))


if __name__ == "__main__":
    unittest.main()
