"""Offline regression tests for candidate promotion; no GitHub writes or real keys."""
import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location("packages", SCRIPTS / "release-packages.py")
packages = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packages)
import release_checks as checks


class Promotion(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.work = Path(temporary.name)
        self.version = "0.10.3-2"
        self.pin = dict(version=self.version, commit="f" * 40, run_id="123", attempt="1",
                        desktop_run=124, desktop_attempt=2)
        nsis, msi, _ = packages.names("windows", self.version)
        for name in (nsis, msi):
            (self.work / name).write_bytes(name.encode())
        self.pin.update(sha256=checks.digest(self.work / nsis), msi_sha256=checks.digest(self.work / msi))
        self.receipt = {**self.pin, "file": nsis, "msi_file": msi}
        packages.write_json(self.work / "verification.json", self.receipt)

    def test_both_windows_installers_bound_to_receipt(self):
        checks.check_candidate(self.work, self.pin)
        (self.work / self.receipt["msi_file"]).write_bytes(b"rebuilt MSI")
        with self.assertRaisesRegex(ValueError, "MSI"):
            checks.check_candidate(self.work, self.pin)

    def test_replaced_attempt_fails(self):
        with self.assertRaisesRegex(ValueError, "receipt"):
            checks.check_candidate(self.work, dict(self.pin, attempt="2"))

    def test_fork_models_must_pin_a_commit(self):
        path = self.work / "fork-models.json"
        for revision, ok in (("a" * 40, True), ("main", False), ("A" * 40, False), ("a" * 39, False)):
            packages.write_json(path, {"models": [{"id": "m", "revision": revision}]})
            if ok:
                checks.check_fork_models(path)
            else:
                with self.assertRaisesRegex(ValueError, "must pin an HF commit"):
                    checks.check_fork_models(path)

    def test_run_identity_includes_event_workflow_branch_commit_attempt(self):
        good = dict(id=123, run_attempt=1, path=".github/workflows/personal-windows.yml",
                    event="push", status="completed", conclusion="success", head_sha=self.pin["commit"],
                    head_branch="candidate/windows/v" + self.version)
        for field in good:
            with self.subTest(field=field), patch.object(packages, "api", return_value={**good, field: None}):
                with self.assertRaisesRegex(ValueError, "Unexpected"):
                    packages.successful_run(123, 1, "personal-windows", self.pin)

    def test_replaced_desktop_artifact_fails_even_with_same_name(self):
        with patch.object(packages, "check_source"), patch.object(packages, "get_refs", return_value={"deb": {"id": 9}}):
            with self.assertRaisesRegex(ValueError, "artifacts changed"):
                packages.validate_refs(dict(self.pin, artifacts={"deb": {"id": 8}}))

    def test_pin_rejects_desktop_rerun_during_artifact_listing(self):
        def response(endpoint):
            if endpoint == "actions/runs/124":
                return {"run_attempt": 3, "conclusion": None, "status": "in_progress"}
            run_id = int(endpoint.split("/")[2])
            names = (["verified-windows-" + self.pin["commit"] + "-1"] if run_id == 123 else
                     ["packages-" + group for group in packages.DESKTOP])
            entries = [dict(id=i, name=n, expired=False, digest="sha256:" + "0" * 64,
                            workflow_run=dict(id=run_id, head_sha=self.pin["commit"],
                                              repository_id=1, head_repository_id=1)) for i, n in enumerate(names)]
            return {"total_count": len(entries), "artifacts": entries}
        with patch.object(packages, "successful_run"), patch.object(packages, "api", response):
            with self.assertRaisesRegex(ValueError, "Desktop run changed"):
                packages.get_refs(self.pin, 124, 2)

    def test_flat_package_inventory_and_hash(self):
        path = self.work / "packages.zip"
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("expected.deb", b"package")
        ref = {"digest": "sha256:" + checks.digest(path)}
        packages.unpack(path, ref, ["expected.deb"], self.work)
        self.assertEqual((self.work / "expected.deb").read_bytes(), b"package")
        with self.assertRaisesRegex(ValueError, "contents"):
            packages.unpack(path, ref, ["other.deb"], self.work)
        with zipfile.ZipFile(path, "a") as archive:
            archive.writestr("../surprise", b"unexpected")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            packages.unpack(path, ref, ["expected.deb"], self.work)
        with self.assertRaisesRegex(ValueError, "contents"):
            packages.unpack(path, {"digest": "sha256:" + checks.digest(path)}, ["expected.deb"], self.work)

    def test_collect_signed_manifest_and_upload_inventory(self):
        payloads = self.work / "assembled"
        refs = {}
        archives = {}
        for i, group in enumerate(("windows", *packages.DESKTOP)):
            archive = self.work / (group + ".zip")
            with zipfile.ZipFile(archive, "w") as out:
                for name in packages.names(group, self.version):
                    content = (self.work / name).read_bytes() if group == "windows" else name.encode()
                    out.writestr(name, content)
            refs[group] = dict(id=i, digest="sha256:" + checks.digest(archive))
            archives[str(i)] = archive
        pin = dict(self.pin, artifacts=refs)

        def offline_download(args, stdout, check):
            self.assertEqual(args[:2], ["gh", "api"])
            stdout.write(archives[args[-1].split("/")[-2]].read_bytes())

        with patch.object(packages, "validate_refs"), patch.object(packages.subprocess, "run", offline_download):
            packages.collect(payloads, pin)

        def fake_sign(args, **kwargs):
            self.assertEqual(args[:5], ["bun", "run", "tauri", "signer", "sign"])
            file = Path(args[-1])
            (file.parent / (file.name + ".sig")).write_text("test-" + checks.digest(file))

        with patch.object(packages.subprocess, "run", fake_sign):
            packages.sign(payloads, pin)
        checks.check_manifest(payloads, self.version)
        manifest = checks.read(payloads / "latest.json")["platforms"]
        self.assertEqual(len(manifest), 11)
        self.assertEqual(manifest["windows-x86_64"], manifest["windows-x86_64-msi"])
        self.assertTrue(manifest["windows-x86_64-nsis"]["url"].endswith(self.receipt["file"]))
        assets = [dict(name=p.name, digest="sha256:" + checks.digest(p)) for p in payloads.iterdir()]
        self.assertEqual(len(assets), 17)
        draft = dict(isDraft=True, tagName="v" + self.version, assets=assets)
        checks.check_uploaded(payloads, pin, draft)
        with self.assertRaisesRegex(ValueError, "digests differ"):
            checks.check_uploaded(payloads, pin, dict(draft, assets=assets[:-1]))

    def test_launch_rejects_wrong_go_before_network(self):
        with patch.object(packages, "capture", return_value="e" * 40), patch.object(packages, "api") as api:
            with self.assertRaisesRegex(ValueError, "GO parameters"):
                packages.launch(self.pin, self.version, "a" * 40, self.pin["sha256"])
            api.assert_not_called()

    def test_launch_can_resume_matching_tag_and_draft_without_writing(self):
        commit = "c" * 40
        tag = "v" + self.version
        existing = {"body": "release notes", "isDraft": True, "isPrerelease": False,
                    "targetCommitish": commit, "tagName": tag}
        with patch.object(packages, "capture", side_effect=[commit, "", commit + "\trefs/tags/" + tag]), \
             patch.object(packages, "validate_refs"), patch.object(packages, "body", return_value=existing["body"]), \
             patch.object(packages, "draft_info", return_value=existing), \
             patch.object(packages.subprocess, "run", return_value=Mock(returncode=0)) as run:
            packages.launch(self.pin, self.version, commit, self.pin["sha256"])
            self.assertEqual(run.call_count, 1)
            self.assertEqual(run.call_args.args[0][:3], ["gh", "release", "view"])

    def test_mac_packages_preserve_app_root_and_match_architecture(self):
        import tarfile
        target = "aarch64-apple-darwin"
        bundle = self.work / "src-tauri/target" / target / "release/bundle"
        exe = bundle / "macos/klava-nevinovata.app/Contents/MacOS/handy"
        exe.parent.mkdir(parents=True)
        exe.write_bytes(b"synthetic app executable")
        dmg = bundle / "dmg/installer.dmg"
        dmg.parent.mkdir()
        dmg.write_bytes(b"synthetic disk image")
        packages.write_json(self.work / "src-tauri/tauri.conf.json", {"version": self.version})
        destination = self.work / "mac"
        with patch.object(packages, "ROOT", self.work):
            with self.assertRaisesRegex(ValueError, "target differ"):
                packages.stage("mac-intel", target, destination)
            packages.stage("mac-arm", target, destination)
        disk, update = packages.names("mac-arm", self.version)
        self.assertEqual((destination / disk).read_bytes(), dmg.read_bytes())
        with tarfile.open(destination / update) as archive:
            self.assertEqual(archive.extractfile("klava-nevinovata.app/Contents/MacOS/handy").read(), exe.read_bytes())


if __name__ == "__main__":
    unittest.main()
