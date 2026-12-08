"""Create a consistent settings, SQLite and recording backup for a quiescent profile."""

import json
import shutil
import sqlite3
from contextlib import closing

from profile_check import snapshot


def copy_data(profile, target):
    target.mkdir()
    shutil.copy2(profile / "settings_store.json", target)
    shutil.copytree(profile / "recordings", target / "recordings")
    # The SQLite backup API includes committed transactions still in the WAL.
    uri = (profile / "history.db").resolve().as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as source:
        with closing(sqlite3.connect(target / "history.db")) as dest:
            source.backup(dest)


def verified_backup(profile, destination):
    profile = profile.resolve()
    destination = destination.resolve()
    if destination.is_relative_to(profile):
        raise ValueError("Backup must be outside the profile")
    # Fresh path for every attempt. Only a completed verification creates a receipt.
    destination.mkdir()
    saved = destination / "data"
    before = snapshot(profile, require_seeded=False)
    copy_data(profile, saved)
    restored = destination / "restore-check"
    copy_data(saved, restored)
    if snapshot(restored, require_seeded=False) != before or snapshot(profile, require_seeded=False) != before:
        raise ValueError("Restore differs from source or source changed during backup")
    # Restore verification also covers settings outside the app settings object.
    if (profile / "settings_store.json").read_bytes() != (restored / "settings_store.json").read_bytes():
        raise ValueError("Restored settings store differs")
    shutil.rmtree(restored)
    counts = {k: len(before[k]) for k in ("settings", "history", "wav")}
    with (destination / "verified.json").open("x", encoding="utf-8") as receipt:
        json.dump(counts, receipt)
    return counts


def contents(data):
    """What a copy holds: history rows by id and file name, WAV files by name and size."""
    uri = (data / "history.db").resolve().as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        rows = set(db.execute("SELECT id, file_name FROM transcription_history"))
    recordings = data / "recordings"
    waves = {
        path.relative_to(recordings).as_posix(): path.stat().st_size
        for path in recordings.rglob("*")
        if path.suffix.lower() == ".wav" and path.is_file()
    }
    return rows, waves


def prune(backups, keep=2):
    """Delete old verified copies only when the newest verified copy holds all
    of their history and recordings. Newness alone never justifies deletion:
    a copy of a profile that lost data verifies fine and would otherwise
    replace the copy that still has it."""
    verified = sorted(
        (d for d in backups.iterdir() if (d / "verified.json").is_file()),
        key=lambda d: (d / "verified.json").stat().st_mtime,
    )
    report = {"deleted": [], "freed_bytes": 0, "kept": []}
    if len(verified) <= keep:
        return report
    new_rows, new_waves = contents(verified[-1] / "data")
    for old in verified[:-keep]:
        rows, waves = contents(old / "data")
        missing_rows = len(rows - new_rows)
        missing_waves = sum(1 for name, size in waves.items() if new_waves.get(name) != size)
        if missing_rows or missing_waves:
            report["kept"].append({"path": str(old), "missing_history": missing_rows, "missing_wav": missing_waves})
            continue
        size = sum(f.stat().st_size for f in old.rglob("*") if f.is_file())
        shutil.rmtree(old)
        report["deleted"].append(str(old))
        report["freed_bytes"] += size
    return report


if __name__ == "__main__":
    import argparse
    from pathlib import Path

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", type=Path, nargs="?")
    parser.add_argument("destination", type=Path, nargs="?")
    parser.add_argument("--prune", type=Path, help="backups folder to prune; prints a JSON report")
    args = parser.parse_args()
    if args.prune:
        print(json.dumps(prune(args.prune)))
    elif args.profile and args.destination:
        verified_backup(args.profile, args.destination)
    else:
        parser.error("profile and destination are required")
