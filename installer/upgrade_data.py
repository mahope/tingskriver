#!/usr/bin/env python3
"""Synthetic user data for the upgrade test (installer/upgrade-test.ps1).

    upgrade_data.py seed  --data <dir> --recordings <dir> --migrations <dir> --store <file> --snapshot <file>
    upgrade_data.py check --data <dir> --recordings <dir> --snapshot <file> [--migrations <dir>]

`seed` makes the database an older version would have left behind, from that
version's own migrations, fills it, and writes two recordings, the dictation
database (its tables come from that version's dictation/store.rs), the global
shortcuts and the AI providers. It remembers every row, file and setting, and
`check` requires all of it to be there unchanged. New columns and settings are
fine. The only changes allowed are the OpenAI models that the newer version
replaces (with its `--model` they must be) and, with `--copy`, the API keys: they must be gone from the copy
kept before the upgrade. With
`--migrations` the database must have exactly those migrations applied.
Standard library only, and only invented data.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sqlite3

DATABASE = "meeting_minutes.sqlite"
OLD_MODEL = "gpt-4o-2024-11-20"
NEW_MODEL = "gpt-6-luna"
DICTATION = "dictation.sqlite"
DICTATION_TABLES = ["dictation_settings", "dictation_dictionary", "dictation_snippets", "dictation_history"]
# What the newer version may replace in providers.json, and by what.
REPLACED = {"gpt-4o-mini": NEW_MODEL, "whisper-1": "gpt-transcribe"}
SETTINGS = {
    "shortcuts.json": {"shortcuts": {
        "newRecording": "Ctrl+Alt+F9", "ask": "Ctrl+Alt+F10", "openWindow": "Ctrl+Alt+F11"}},
    "providers.json": {
        "version": 1,
        "providers": [
            {"id": "openai", "name": "OpenAI", "kind": "open-ai", "baseUrl": "https://api.openai.com/v1",
             "transcriptionModel": "whisper-1", "chatModel": "gpt-4o-mini", "diarization": False},
            {"id": "egen", "name": "Min egen server", "kind": "open-ai-compatible",
             "baseUrl": "https://ai.example.com/v1", "transcriptionModel": None, "chatModel": "gpt-4o-mini",
             "diarization": False, "chatOptions": {"maxTokens": 900, "temperature": 0.5, "topP": None}},
            {"id": "local", "name": "Indbygget lokal model", "kind": "local", "baseUrl": "",
             "transcriptionModel": "parakeet-tdt-0.6b-v3-int8", "chatModel": None, "diarization": False},
        ],
        "functions": {
            "transcription": [{"provider": "openai", "timeoutMs": 120000}, {"provider": "local"}],
            "dictation": [{"provider": "local"}],
            "summary": [{"provider": "egen"}, {"provider": "openai", "model": "gpt-4o-mini"}],
            "assistant": [{"provider": "openai"}],
            "dictation-polish": [],
        },
    },
}
# Invented. 0.5.2 leaves them in the database, since providers.json exists.
KEY = "opdigtet-noegle"
KEYS = {"settings": "openaiApiKey", "transcript_settings": "groqApiKey"}
TIME = "2026-11-06T10:00:00+00:00"


def migration_files(folder):
    return sorted(Path(folder).glob("*.sql"), key=lambda p: int(p.name.split("_", 1)[0]))


def versions(folder):
    return [int(p.name.split("_", 1)[0]) for p in migration_files(folder)]


def rows(db, tables):
    db.row_factory = sqlite3.Row
    return {t: [dict(r) for r in db.execute(f'SELECT * FROM "{t}" ORDER BY rowid')] for t in tables}


def files(folder):
    return {p.relative_to(folder).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(Path(folder).rglob("*")) if p.is_file()}


def lost(before, after, where, allowed):
    """What is in `before` and not in `after`. `after` may have more keys, and
    may have the value in `allowed` instead."""
    if isinstance(before, dict) and isinstance(after, dict):
        return [p for key, value in before.items()
                for p in (lost(value, after[key], f"{where}.{key}", allowed[key]) if key in after
                          else [] if value is None else [f"{where}.{key} is gone"])]
    if isinstance(before, list) and isinstance(after, list) and len(before) == len(after):
        return [p for n, values in enumerate(zip(before, after, allowed))
                for p in lost(values[0], values[1], f"{where}[{n}]", values[2])]
    if after in (before, allowed):
        return []
    return [f"{where}: {before!r} became {after!r}"]


def replaced(data):
    """providers.json with every retired OpenAI model replaced."""
    data = json.loads(json.dumps(data))
    for provider in data["providers"]:
        if provider["id"] == "openai":
            provider.update({key: REPLACED[provider[key]] for key in ("transcriptionModel", "chatModel")})
    for chain in data["functions"].values():
        for link in chain:
            if link["provider"] == "openai" and "model" in link:
                link["model"] = REPLACED[link["model"]]
    return data


def seed_dictation(path, store):
    schema = re.search(r'const SCHEMA: &str = r#"(.*?)"#;', Path(store).read_text(encoding="utf-8"), re.S)
    assert schema, f"No dictation tables in {store}"
    db = sqlite3.connect(path)
    db.execute("PRAGMA journal_mode = WAL")
    db.executescript(schema[1])
    settings = {"enabled": True, "shortcut": "Ctrl+Alt+F12", "engine": "local", "language": "da",
                "historyEnabled": True, "keepAudio": False, "soundVolume": 35, "formatNumbers": False,
                "appStyles": [{"process": "notepad.exe", "style": "raw"}]}
    insert(db, "dictation_settings", key="settings", value=json.dumps(settings))
    for word, aliases in (("Mahoje", "ma høje, mahøje"), ("Ærøskøbing", "")):
        insert(db, "dictation_dictionary", word=word, aliases=aliases, created_at=1_793_000_000_000)
    insert(db, "dictation_snippets", phrase="min adresse", text="Opdigtet Allé 1\n9999 Ingensteder",
           created_at=1_793_000_000_000)
    for number in range(4):
        insert(db, "dictation_history", created_at=1_793_000_000_000 + number, style="normal", engine="local",
               text=f"Opdigtet diktering {number}: køb blåbær.", app="notepad.exe", latency_ms=420, audio_ms=3000)
    db.commit()
    db.close()


def read_dictation(data):
    db = sqlite3.connect(data / DICTATION)
    assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok", "The dictation database is damaged"
    found = rows(db, DICTATION_TABLES)
    db.close()
    for row in found["dictation_settings"]:
        if row["key"] == "settings":
            row["value"] = json.loads(row["value"])
    return found


def insert(db, table, **values):
    """Insert the values whose columns this version of the table has."""
    columns = {r[1] for r in db.execute(f'PRAGMA table_info("{table}")')}
    missing = set(values) - columns
    assert not missing, f"{table} has no column {missing}"
    names = ", ".join(f'"{n}"' for n in values)
    marks = ", ".join("?" for _ in values)
    db.execute(f'INSERT INTO "{table}" ({names}) VALUES ({marks})', list(values.values()))


def seed(args):
    data, recordings = Path(args.data), Path(args.recordings)
    data.mkdir(parents=True, exist_ok=True)
    database = data / DATABASE
    assert not database.exists(), f"{database} exists; refusing to touch it"
    db = sqlite3.connect(database)
    db.execute("PRAGMA journal_mode = WAL")
    # The table sqlx keeps, so the app sees the migrations as applied by itself.
    db.execute("""CREATE TABLE _sqlx_migrations (
        version BIGINT PRIMARY KEY, description TEXT NOT NULL,
        installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
        success BOOLEAN NOT NULL, checksum BLOB NOT NULL, execution_time BIGINT NOT NULL)""")
    for path in migration_files(args.migrations):
        version, name = path.stem.split("_", 1)
        db.executescript(path.read_text(encoding="utf-8"))
        db.execute("INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)"
                   " VALUES (?, ?, 1, ?, 1)",
                   (int(version), name.replace("_", " "), hashlib.sha384(path.read_bytes()).digest()))

    for number in (1, 2, 3):
        meeting = f"meeting-upgrade-{number}"
        folder = recordings / f"Møde {number}"
        insert(db, "meetings", id=meeting, title=f"Budgetmøde {number} æøå", created_at=TIME,
               updated_at=TIME, folder_path=str(folder))
        for part in range(5):
            insert(db, "transcripts", id=f"transcript-{number}-{part}", meeting_id=meeting,
                   transcript=f"Opdigtet replik {part}: vi mødes på torsdag.", timestamp=TIME)
        insert(db, "summary_processes", meeting_id=meeting, status="completed", created_at=TIME,
               updated_at=TIME, result=json.dumps({"markdown": f"# Referat {number}\n\nNote: blåbær."}))
        insert(db, "meeting_notes", meeting_id=meeting, notes_markdown=f"Min note {number}: husk kaffe.",
               created_at=TIME, updated_at=TIME)
        insert(db, "meeting_note_documents", meeting_id=meeting)
        insert(db, "meeting_note_blocks", meeting_id=meeting, position=0, block_type="paragraph",
               text_markdown=f"Min note {number}: husk kaffe.")
        if number < 3:
            folder.mkdir(parents=True)
            for name, size in (("audio.mp4", 200_000), ("microphone.m4a", 90_000), ("system.m4a", 90_000)):
                (folder / name).write_bytes(hashlib.sha256(name.encode()).digest() * (size // 32))
            (folder / "metadata.json").write_text(json.dumps({"meeting_id": meeting, "status": "completed"}),
                                                  encoding="utf-8")
    insert(db, "settings", id="1", provider="openai", model=OLD_MODEL, whisperModel="large-v3",
           openaiApiKey=f"{KEY}-1")
    insert(db, "transcript_settings", id="1", provider="parakeet", model="parakeet-tdt-0.6b-v3-int8",
           groqApiKey=f"{KEY}-2")
    db.commit()

    tables = ["meetings", "transcripts", "summary_processes", "meeting_notes", "meeting_note_documents",
              "meeting_note_blocks", "settings", "transcript_settings"]
    snapshot = {"rows": rows(db, tables), "files": files(recordings)}
    db.close()
    seed_dictation(data / DICTATION, args.store)
    snapshot["dictation"] = read_dictation(data)
    for name, content in SETTINGS.items():
        (data / name).write_text(json.dumps(content, indent=2), encoding="utf-8")
    Path(args.snapshot).write_text(json.dumps(snapshot), encoding="utf-8")
    print(f"Seeded {len(snapshot['rows']['meetings'])} meetings and {len(snapshot['files'])} files")


def check(args):
    snapshot = json.loads(Path(args.snapshot).read_text(encoding="utf-8"))
    db = sqlite3.connect(Path(args.data) / DATABASE)
    assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok", "The database is damaged"
    now = rows(db, snapshot["rows"])
    applied = [r[0] for r in db.execute("SELECT version FROM _sqlx_migrations WHERE success ORDER BY version")]
    db.close()
    problems = []
    for table, before in snapshot["rows"].items():
        after = now[table]
        if len(before) != len(after):
            problems.append(f"{table}: {len(before)} rows before, {len(after)} after")
            continue
        for old, new in zip(before, after):
            for column, value in old.items():
                if column not in new:
                    problems.append(f"{table}.{column} is gone")
                elif new[column] != value:
                    allowed = (table, column, value, new[column]) == ("settings", "model", OLD_MODEL, NEW_MODEL)
                    if args.copy and KEYS.get(table) == column and new[column] is None:
                        allowed = True
                    if not allowed:
                        problems.append(f"{table}.{column}: {value!r} became {new[column]!r}")
    dictation = snapshot["dictation"]
    problems += lost(dictation, read_dictation(Path(args.data)), "dictation", dictation)
    for name, before in SETTINGS.items():
        allowed = replaced(before) if name == "providers.json" else before
        if args.model == NEW_MODEL:
            before = allowed
        after = json.loads((Path(args.data) / name).read_text(encoding="utf-8"))
        problems += lost(before, after, name, allowed)
    if args.copy and KEY.encode() in (Path(args.data) / DATABASE).read_bytes():
        problems.append("There is an API key in the copy")
    if files(args.recordings) != snapshot["files"]:
        problems.append("The recordings are not the same files as before")
    if args.migrations and applied != versions(args.migrations):
        problems.append(f"Applied migrations {applied}, expected {versions(args.migrations)}")
    assert not problems, "\n".join(problems)
    model = now["settings"][0]["model"]
    if args.model:
        assert model == args.model, f"The summary model is {model}, expected {args.model}"
    columns = len(read_dictation(Path(args.data))["dictation_history"][0])
    print(f"All rows, recordings, dictations, shortcuts and providers are unchanged; "
          f"{len(applied)} migrations, {columns} dictation columns, summary model {model}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["seed", "check"])
    parser.add_argument("--data", required=True)
    parser.add_argument("--recordings", required=True)
    parser.add_argument("--snapshot", required=True)
    parser.add_argument("--migrations")
    parser.add_argument("--store")
    parser.add_argument("--model")
    parser.add_argument("--copy", action="store_true")
    args = parser.parse_args()
    {"seed": seed, "check": check}[args.command](args)


if __name__ == "__main__":
    main()
