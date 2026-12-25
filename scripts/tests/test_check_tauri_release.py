import importlib.util
import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
SPEC = importlib.util.spec_from_file_location("check_tauri_release", ROOT / "scripts/check-tauri-release.py")
ctr = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ctr)

TAGS = ["v0.5.0-dev.2", "app-v0.5.0-dev.3", "app-v0.5.4", "app-v0.5.5-dev.1", "android-v9.9.9"]


class CheckTauriReleaseTests(unittest.TestCase):
    def test_a_version_above_both_tag_families_passes(self):
        for tag in ("v0.5.5-dev.2", "v0.5.5", "v0.5.6"):
            self.assertIsNone(ctr.problem(tag, TAGS + [tag]), tag)

    def test_a_number_used_by_a_gpui_release_is_refused(self):
        self.assertIn("app-v0.5.5-dev.1", ctr.problem("v0.5.5-dev.1", TAGS + ["v0.5.5-dev.1"]))

    def test_a_number_below_the_newest_gpui_release_is_refused(self):
        self.assertIn("app-v0.5.5-dev.1", ctr.problem("v0.5.0-dev.4", TAGS + ["v0.5.0-dev.4"]))

    def test_a_number_below_the_newest_tauri_release_is_refused(self):
        self.assertIn("v0.6.0", ctr.problem("v0.5.6", TAGS + ["v0.6.0", "v0.5.6"]))

    def test_only_v_tags_are_tauri_releases(self):
        for tag in ("app-v0.5.6", "vnext", "main"):
            self.assertIn("not a Tauri release tag", ctr.problem(tag, TAGS), tag)


if __name__ == "__main__":
    unittest.main()
