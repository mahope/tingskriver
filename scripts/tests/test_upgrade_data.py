"""The upgrade check must find lost rows, changed text, missing recordings and
changed settings."""
import json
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
STORE = ROOT / "crates/tingskriver-core/src/dictation/store.rs"


class UpgradeDataTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.assertEqual(self.run_script("seed").returncode, 0)

    def run_script(self, command, *extra):
        return subprocess.run(
            [sys.executable, "-X", "utf8", str(SCRIPT), command, "--data", str(self.root / "data"),
             "--recordings", str(self.root / "recordings"), "--snapshot", str(self.root / "snapshot.json"),
             "--migrations", str(MIGRATIONS), "--store", str(STORE), *extra],
            capture_output=True, text=True, encoding="utf-8")

    def sql(self, statement, database="meeting_minutes.sqlite"):
        db = sqlite3.connect(self.root / "data" / database)
        db.execute(statement)
        db.commit()
        db.close()

    def change(self, name, change):
        path = self.root / "data" / name
        content = json.loads(path.read_text(encoding="utf-8"))
        change(content)
        path.write_text(json.dumps(content), encoding="utf-8")

    def assert_caught(self, text, *extra):
        result = self.run_script("check", *extra)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(text, result.stderr)

    def test_untouched_data_passes(self):
        result = self.run_script("check")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_the_replaced_model_is_the_only_change_allowed(self):
        self.sql("UPDATE settings SET model = 'gpt-6-luna'")
        self.assertEqual(self.run_script("check").returncode, 0)
        self.sql("UPDATE settings SET model = 'something-else'")
        self.assert_caught("settings.model")

    def test_only_the_copy_may_and_must_have_no_api_keys(self):
        self.assert_caught("There is an API key in the copy", "--copy")
        self.sql("UPDATE settings SET openaiApiKey = NULL")
        self.assert_caught("settings.openaiApiKey")
        self.sql("UPDATE transcript_settings SET groqApiKey = NULL")
        self.sql("VACUUM")
        result = self.run_script("check", "--copy")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_lost_meeting_is_caught(self):
        self.sql("DELETE FROM meetings WHERE id = 'meeting-upgrade-2'")
        self.assert_caught("meetings: 3 rows before, 2 after")

    def test_changed_text_is_caught(self):
        self.sql("UPDATE transcripts SET transcript = '' WHERE id = 'transcript-1-0'")
        self.assert_caught("transcripts.transcript")

    def test_a_missing_recording_is_caught(self):
        shutil.rmtree(self.root / "recordings/Møde 1")
        self.assert_caught("recordings are not the same")

    def test_a_lost_dictation_or_word_is_caught(self):
        self.sql("DELETE FROM dictation_history WHERE id = 2", "dictation.sqlite")
        self.assert_caught("dictation.dictation_history")
        self.setUp()
        self.sql("UPDATE dictation_dictionary SET aliases = ''", "dictation.sqlite")
        self.assert_caught("dictation.dictation_dictionary[0].aliases")

    def test_a_changed_dictation_shortcut_is_caught_and_a_new_setting_is_not(self):
        self.sql("UPDATE dictation_settings SET value = json_set(value, '$.hybridThresholdMs', 300)",
                 "dictation.sqlite")
        self.assertEqual(self.run_script("check").returncode, 0)
        self.sql("UPDATE dictation_settings SET value = json_set(value, '$.shortcut', 'Ctrl+Win')",
                 "dictation.sqlite")
        self.assert_caught("'Ctrl+Alt+F12' became 'Ctrl+Win'")

    def test_a_lost_shortcut_is_caught(self):
        self.change("shortcuts.json", lambda s: s["shortcuts"].update(ask=None))
        self.assert_caught("shortcuts.json.shortcuts.ask")

    def test_only_openais_own_retired_models_may_be_replaced(self):
        def replace(providers):
            providers["providers"][0].update(chatModel="gpt-6-luna", transcriptionModel="gpt-transcribe")
            providers["functions"]["summary"][1]["model"] = "gpt-6-luna"
            providers["localOnly"] = False

        self.change("providers.json", replace)
        result = self.run_script("check")
        self.assertEqual(result.returncode, 0, result.stderr)
        # After the newer version has run, they must be replaced everywhere.
        self.sql("UPDATE settings SET model = 'gpt-6-luna'")
        self.assertEqual(self.run_script("check", "--model", "gpt-6-luna").returncode, 0)
        self.change("providers.json", lambda p: p["providers"][0].update(chatModel="gpt-4o-mini"))
        self.assertEqual(self.run_script("check").returncode, 0)
        self.assert_caught("'gpt-6-luna' became 'gpt-4o-mini'", "--model", "gpt-6-luna")
        self.change("providers.json", lambda p: p["providers"][1].update(chatModel="gpt-6-luna"))
        self.assert_caught("providers.json.providers[1].chatModel")

    def test_a_provider_taken_out_of_a_function_is_caught(self):
        self.change("providers.json", lambda p: p["functions"]["transcription"].pop(0))
        self.assert_caught("providers.json.functions.transcription")

    def test_a_missing_migration_is_caught(self):
        self.sql("DELETE FROM _sqlx_migrations WHERE version = (SELECT max(version) FROM _sqlx_migrations)")
        self.assert_caught("Applied migrations")


if __name__ == "__main__":
    unittest.main()
