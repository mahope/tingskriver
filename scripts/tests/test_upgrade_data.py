"""The upgrade check must find lost rows, changed text and missing recordings."""
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "installer/upgrade_data.py"
MIGRATIONS = ROOT / "crates/tingskriver-core/migrations"


class UpgradeDataTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.assertEqual(self.run_script("seed").returncode, 0)

    def run_script(self, command, *extra):
        return subprocess.run(
            [sys.executable, "-X", "utf8", str(SCRIPT), command, "--data", str(self.root / "data"),
             "--recordings", str(self.root / "recordings"), "--snapshot", str(self.root / "snapshot.json"),
             "--migrations", str(MIGRATIONS), *extra],
            capture_output=True, text=True, encoding="utf-8")

    def sql(self, statement):
        db = sqlite3.connect(self.root / "data/meeting_minutes.sqlite")
        db.execute(statement)
        db.commit()
        db.close()

    def assert_caught(self, text):
        result = self.run_script("check")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(text, result.stderr)

    def test_untouched_data_passes(self):
        result = self.run_script("check")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_the_replaced_model_is_the_only_change_allowed(self):
        self.sql("UPDATE settings SET model = 'gpt-6-luna'")
        self.assertEqual(self.run_script("check", "--model", "gpt-6-luna").returncode, 0)
        self.sql("UPDATE settings SET model = 'something-else'")
        self.assert_caught("settings.model")

    def test_a_lost_meeting_is_caught(self):
        self.sql("DELETE FROM meetings WHERE id = 'meeting-upgrade-2'")
        self.assert_caught("meetings: 3 rows before, 2 after")

    def test_changed_text_is_caught(self):
        self.sql("UPDATE transcripts SET transcript = '' WHERE id = 'transcript-1-0'")
        self.assert_caught("transcripts.transcript")

    def test_a_missing_recording_is_caught(self):
        shutil.rmtree(self.root / "recordings/Møde 1")
        self.assert_caught("recordings are not the same")

    def test_a_missing_migration_is_caught(self):
        self.sql("DELETE FROM _sqlx_migrations WHERE version = (SELECT max(version) FROM _sqlx_migrations)")
        self.assert_caught("Applied migrations")


if __name__ == "__main__":
    unittest.main()
