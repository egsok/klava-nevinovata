import json
import os
import sqlite3
import tempfile
import unittest
from contextlib import closing
from pathlib import Path

from backup import prune


def make_copy(root, name, ids, age, wav_size=100):
    data = root / name / "data"
    (data / "recordings").mkdir(parents=True)
    with closing(sqlite3.connect(data / "history.db")) as db:
        db.execute("CREATE TABLE transcription_history(id INTEGER PRIMARY KEY, file_name TEXT)")
        for i in ids:
            db.execute("INSERT INTO transcription_history VALUES (?, ?)", (i, f"{i}.wav"))
            (data / "recordings" / f"{i}.wav").write_bytes(b"x" * wav_size)
        db.commit()
    receipt = root / name / "verified.json"
    receipt.write_text(json.dumps({"history": len(ids)}))
    os.utime(receipt, (1_000_000 + age, 1_000_000 + age))
    return root / name


class PruneTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_small_new_copies_never_delete_a_bigger_old_one(self):
        old = make_copy(self.root, "old", range(80), age=1)
        make_copy(self.root, "mid", range(2), age=2)
        make_copy(self.root, "new", range(2), age=3)
        report = prune(self.root)
        self.assertTrue(old.exists())
        self.assertEqual(report["deleted"], [])
        self.assertEqual(report["kept"][0]["missing_history"], 78)

    def test_old_copy_goes_when_newest_holds_everything(self):
        old = make_copy(self.root, "old", range(10), age=1)
        make_copy(self.root, "mid", range(12), age=2)
        make_copy(self.root, "new", range(15), age=3)
        report = prune(self.root)
        self.assertFalse(old.exists())
        self.assertEqual(len(report["deleted"]), 1)
        self.assertGreater(report["freed_bytes"], 0)

    def test_changed_recording_keeps_the_old_copy(self):
        old = make_copy(self.root, "old", range(5), age=1)
        make_copy(self.root, "mid", range(5), age=2)
        make_copy(self.root, "new", range(5), age=3, wav_size=7)
        prune(self.root)
        self.assertTrue(old.exists())

    def test_two_newest_and_unverified_attempts_stay(self):
        make_copy(self.root, "mid", range(3), age=2)
        make_copy(self.root, "new", range(3), age=3)
        (self.root / "failed-attempt").mkdir()
        prune(self.root)
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ["failed-attempt", "mid", "new"])


if __name__ == "__main__":
    unittest.main()
