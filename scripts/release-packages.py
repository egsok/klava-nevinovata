"""Prepare immutable candidate packages and promote them after explicit approval."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
import zipfile

from release_checks import (PIN, ROOT, check_bundle, check_candidate, check_source,
                            check_uploaded, digest, read, require, routes, setup_name)

REPO = "egsok/klava-nevinovata"
DESKTOP = ("mac-arm", "mac-intel", "deb", "appimage-rpm")


def capture(*args):
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8").strip()


def api(endpoint):
    return json.loads(capture("gh", "api", f"repos/{REPO}/{endpoint}"))


def write_json(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


def names(group, version):
    r = routes(version)
    if group in ("mac-arm", "mac-intel"):
        arch, route = ("aarch64", "darwin-aarch64") if group == "mac-arm" else ("x64", "darwin-x86_64")
        return [f"klava-nevinovata_{version}_{arch}.dmg", r[route]]
    if group == "deb":
        return [r["linux-x86_64-deb"]]
    if group == "appimage-rpm":
        return [r["linux-x86_64-appimage"], r["linux-x86_64-rpm"]]
    require(group == "windows", "Unknown package group")
    return [setup_name(version), r["windows-x86_64-msi"], "verification.json"]


def stage(group, target, destination):
    version = read(ROOT / "src-tauri/tauri.conf.json")["version"]
    outputs = names(group, version)
    base = ROOT / "src-tauri/target"
    expected_target = {"mac-arm": "aarch64-apple-darwin", "mac-intel": "x86_64-apple-darwin"}.get(
        group, "x86_64-unknown-linux-gnu")
    require(target == expected_target, "Package group and compilation target differ")
    destination.mkdir()
    if group.startswith("mac-"):
        bundle = base / target / "release/bundle"
        (dmg,) = (bundle / "dmg").glob("*.dmg")
        shutil.copyfile(dmg, destination / outputs[0])
        # Archive on macOS before upload-artifact strips executable bits and symlinks.
        mac = bundle / "macos"
        (app,) = mac.glob("*.app")
        require(app.name == "klava-nevinovata.app", "Unexpected macOS application")
        subprocess.run(["tar", "-czf", str(destination.resolve() / outputs[1]), "-C", str(mac), app.name],
                       check=True, env={**os.environ, "COPYFILE_DISABLE": "1"})
    else:
        bundle = base / "release/bundle"
        patterns = ["deb/*.deb"] if group == "deb" else ["appimage/*.AppImage", "rpm/*.rpm"]
        for pattern, output in zip(patterns, outputs, strict=True):
            (package,) = bundle.glob(pattern)
            shutil.copyfile(package, destination / output)


def successful_run(run_id, attempt, workflow, pin):
    run = api(f"actions/runs/{int(run_id)}/attempts/{int(attempt)}")
    expected = dict(path=f".github/workflows/{workflow}.yml", event="push", status="completed",
                    conclusion="success", head_sha=pin["commit"], head_branch="candidate/windows/v" + pin["version"],
                    run_attempt=int(attempt), id=int(run_id))
    require(all(run.get(k) == v for k, v in expected.items()), f"Unexpected {workflow} run or attempt")


def get_refs(pin, desktop_run, desktop_attempt):
    windows_run = int(pin["run_id"])
    successful_run(windows_run, pin["attempt"], "personal-windows", pin)
    successful_run(desktop_run, desktop_attempt, "candidate-desktop", pin)
    refs = {}
    for run_id, groups in [(windows_run, ("windows",)), (desktop_run, DESKTOP)]:
        inventory = api(f"actions/runs/{run_id}/artifacts?per_page=100")
        require(len(inventory["artifacts"]) == inventory["total_count"], "Incomplete artifact listing")
        for group in groups:
            name = (f"verified-windows-{pin['commit']}-{pin['attempt']}" if group == "windows"
                    else "packages-" + group)
            (artifact,) = [a for a in inventory["artifacts"] if a["name"] == name and not a["expired"]]
            identity = artifact["workflow_run"]
            require(identity["id"] == run_id and identity["head_sha"] == pin["commit"]
                    and identity["repository_id"] == identity["head_repository_id"], "Wrong artifact origin")
            require(re.fullmatch(r"sha256:[0-9a-f]{64}", artifact["digest"]), "Missing artifact digest")
            refs[group] = dict(id=artifact["id"], digest=artifact["digest"])
    # Failed-job retries reuse successful siblings, but a new attempt may replace
    # an artifact under the same group name. Pin only a completed snapshot.
    current = api(f"actions/runs/{int(desktop_run)}")
    require(current["run_attempt"] == desktop_attempt and current["conclusion"] == "success"
            and current["status"] == "completed", "Desktop run changed; inspect the new attempt before pinning")
    return refs


def make_pin(verified_dir, desktop_run):
    receipt = read(verified_dir / "verification.json")
    pin = {k: receipt[k] for k in ("version", "commit", "run_id", "attempt", "sha256", "msi_sha256")}
    require(re.fullmatch(r"\d+\.\d+\.\d+-\d+", pin["version"]) and
            re.fullmatch(r"[a-f0-9]{40}", pin["commit"]), "Bad candidate version or commit")
    check_candidate(verified_dir, pin)
    check_source(pin)
    attempt = api(f"actions/runs/{desktop_run}")["run_attempt"]
    pin.update(desktop_run=desktop_run, desktop_attempt=attempt,
               artifacts=get_refs(pin, desktop_run, attempt))
    pending = PIN.with_suffix(".pending")
    write_json(pending, pin)
    pending.replace(PIN)


def unpack(archive, ref, expected, directory):
    require("sha256:" + digest(archive) == ref["digest"], "Candidate archive SHA-256 changed")
    with zipfile.ZipFile(archive) as zipped:
        require(sorted(zipped.namelist()) == sorted(expected), "Unexpected archive contents")
        for name in expected:
            with zipped.open(name) as source, (directory / name).open("xb") as target:
                shutil.copyfileobj(source, target)


def validate_refs(pin):
    require({"desktop_run", "desktop_attempt", "artifacts", "msi_sha256"} <= pin.keys(),
            "Prepare a release pin for this candidate before starting the release")
    check_source(pin)
    refs = get_refs(pin, pin["desktop_run"], pin["desktop_attempt"])
    require(refs == pin["artifacts"], "Candidate artifacts changed since pinning")


def collect(directory, pin):
    validate_refs(pin)
    directory.mkdir()
    with tempfile.TemporaryDirectory() as temp:
        archive = Path(temp) / "download.zip"
        for group in ("windows", *DESKTOP):
            ref = pin["artifacts"][group]
            with archive.open("wb") as stream:
                subprocess.run(["gh", "api", f"repos/{REPO}/actions/artifacts/{int(ref['id'])}/zip"],
                               stdout=stream, check=True)
            unpack(archive, ref, names(group, pin["version"]), directory)
    check_candidate(directory, pin)
    (directory / "verification.json").unlink()


def sign(directory, pin):
    version = pin["version"]
    require(digest(directory / setup_name(version)) == pin["sha256"], "Accepted setup changed")
    require(digest(directory / routes(version)["windows-x86_64-msi"]) == pin["msi_sha256"], "MSI changed")
    for name in sorted(set(routes(version).values())):
        subprocess.run(["bun", "run", "tauri", "signer", "sign", str(directory / name)], cwd=ROOT,
                       check=True, stdout=subprocess.DEVNULL)
    platforms = {key: {"url": f"https://github.com/{REPO}/releases/download/v{version}/{name}",
                       "signature": (directory / (name + ".sig")).read_text(encoding="ascii").strip()}
                 for key, name in routes(version).items()}
    write_json(directory / "latest.json", dict(version=version, notes="",
               pub_date=datetime.now(timezone.utc).isoformat(), platforms=platforms))


def body(version):
    # Both files must belong to the tag, including on the publisher's local machine.
    def committed(path):
        return subprocess.check_output(["git", "show", "HEAD:" + path], cwd=ROOT, encoding="utf-8")

    guide = committed(".github/release-download-guide.md")
    notes = committed(f"RELEASE-NOTES-v{version}.md")
    return guide.replace("{{VERSION}}", version).rstrip() + "\n\n---\n\n" + notes.strip() + "\n"


def check_draft(release, pin, commit):
    require(release["isDraft"] and not release["isPrerelease"] and release["tagName"] == "v" + pin["version"]
            and release["targetCommitish"] == commit and release["body"].replace("\r\n", "\n") == body(pin["version"]),
            "Release is not the expected draft at the approved commit")


def draft_info(tag):
    return json.loads(capture("gh", "release", "view", tag, "-R", REPO, "--json",
                              "databaseId,isDraft,isPrerelease,tagName,targetCommitish,body,assets"))


def await_draft(tag):
    # The tag push starts this job before the authenticated launcher creates the draft.
    for attempt in range(12):
        probe = subprocess.run(["gh", "release", "view", tag, "-R", REPO, "--json", "isDraft"],
                               capture_output=True, text=True)
        if probe.returncode == 0:
            return draft_info(tag)
        require("release not found" in probe.stderr.lower(), "Could not read draft: " + probe.stderr.strip())
        if attempt < 11:
            time.sleep(5)
    raise ValueError("Expected draft missing; resume the approved launch before retrying this job")


def launch(pin, version, commit, sha256):
    require((pin["version"], capture("git", "rev-parse", "HEAD"), pin["sha256"]) ==
            (version, commit, sha256), "GO parameters differ from the prepared release")
    require(not capture("git", "status", "--porcelain", "--untracked-files=no"), "Dirty release checkout")
    validate_refs(pin)
    notes = body(version)
    tag = "v" + version
    ref = "refs/tags/" + tag
    # Use the fixed fork URL; do not follow a worktree's configurable push destination.
    remote = "https://github.com/" + REPO + ".git"
    current = capture("git", "ls-remote", "--refs", remote, ref)
    require(not current or current.split()[0] == commit, "Existing release tag differs")
    if not current:
        subprocess.run(["git", "push", remote, f"{commit}:{ref}"], cwd=ROOT, check=True)
    # A retry may resume only our matching draft; never edit a published release.
    # Draft lookup by tag is supported by gh even before public release.
    probe = subprocess.run(["gh", "release", "view", tag, "-R", REPO, "--json", "isDraft"],
                           capture_output=True, text=True)
    if probe.returncode:
        require("release not found" in probe.stderr.lower(), "Could not determine draft state: " + probe.stderr.strip())
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "notes.md"
            path.write_bytes(notes.encode("utf-8"))
            subprocess.run(["gh", "release", "create", tag, "-R", REPO, "--draft", "--verify-tag",
                            "--target", commit, "--title", "klava-nevinovata " + tag,
                            "--notes-file", str(path)], check=True)
    check_draft(draft_info(tag), pin, commit)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="step", required=True)
    stage_cmd = commands.add_parser("stage")
    stage_cmd.add_argument("group", choices=DESKTOP)
    stage_cmd.add_argument("target")
    stage_cmd.add_argument("directory", type=Path)
    prepare = commands.add_parser("pin")
    prepare.add_argument("verified_dir", type=Path)
    prepare.add_argument("desktop_run", type=int)
    go = commands.add_parser("launch")
    for field in ("version", "commit", "sha256"):
        go.add_argument(field)
    for step in ("collect", "sign", "verify", "upload"):
        commands.add_parser(step).add_argument("directory", type=Path)
    args = parser.parse_args()
    if args.step == "stage":
        stage(args.group, args.target, args.directory)
    elif args.step == "pin":
        make_pin(args.verified_dir, args.desktop_run)
    else:
        pin = read(PIN)
        if args.step == "launch":
            launch(pin, args.version, args.commit, args.sha256)
        elif args.step == "collect":
            collect(args.directory, pin)
        elif args.step == "sign":
            sign(args.directory, pin)
        elif args.step == "verify":
            check_bundle(args.directory, pin["version"])
        else:
            tag = "v" + pin["version"]
            commit = capture("git", "rev-parse", "HEAD")
            require(os.environ["GITHUB_REF"] == "refs/tags/" + tag and
                    api("git/ref/tags/" + tag)["object"]["sha"] == commit, "Tag moved")
            release = await_draft(tag)
            check_draft(release, pin, commit)
            subprocess.run(["gh", "release", "upload", tag, "-R", REPO, "--clobber",
                            *map(str, sorted(args.directory.iterdir()))], check=True)
            updated = draft_info(tag)
            check_draft(updated, pin, commit)
            require(updated["databaseId"] == release["databaseId"], "Draft identity changed")
            check_uploaded(args.directory, pin, updated)
            require(api("git/ref/tags/" + tag)["object"]["sha"] == commit, "Tag moved")
            subprocess.run(["gh", "api", "--method", "PATCH", f"repos/{REPO}/releases/{updated['databaseId']}",
                            "-F", "draft=false", "--silent"], check=True)
