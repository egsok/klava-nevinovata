import hashlib
import tempfile
import unittest
from pathlib import Path

from collect import verify
from deliver import candidate


class CollectTest(unittest.TestCase):
    def test_discovers_newest_numeric_candidate_for_the_current_upstream(self):
        def ref(version):
            return dict(ref="refs/heads/candidate/windows/" + version,
                        object=dict(type="commit", sha="a" * 40))

        refs = [ref(v) for v in ("v1.2.3-2", "v1.2.3-10", "v1.2.3-rc", "v1.2.2-99")]
        self.assertEqual(candidate(refs, "v1.2.3-1", "v1.2.3")[1], "1.2.3-10")
        self.assertIsNone(candidate(refs, "v1.2.3-10", "v1.2.3"))
        self.assertIsNone(candidate(refs, "v1.2.3-1", "v1.2.4"))

    def test_requires_matching_run_branch_sha_and_installer(self):
        head = "a" * 40
        run = dict(status="completed", conclusion="success", event="push", headSha=head,
                   headBranch="candidate/windows/v1.2.3-1", attempt=2, databaseId=7)
        file = "klava-nevinovata_1.2.3-1_x64-setup.exe"
        manifest = dict(version="1.2.3-1", commit=head, attempt="2", run_id="7", file=file,
                        sha256=hashlib.sha256(b"fixture").hexdigest())
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            (directory / file).write_bytes(b"fixture")
            self.assertEqual(verify(run, manifest, head, directory), file)
            for key, value in (("headSha", "b" * 40), ("attempt", 1),
                               ("headBranch", "main"), ("conclusion", "failure")):
                with self.assertRaises(ValueError):
                    verify({**run, key: value}, manifest, head, directory)
            (directory / file).write_bytes(b"different")
            with self.assertRaises(ValueError):
                verify(run, manifest, head, directory)
