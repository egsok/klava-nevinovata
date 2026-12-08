"""Download the exact installer from a successful personal Windows upgrade run."""

import argparse
import hashlib
import json
import re
import subprocess
import tempfile
from pathlib import Path

from watch import FORK, read


def verify(run, manifest, revision, directory):
    version = manifest["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+-\d+", version):
        raise ValueError("Unexpected candidate version")
    name = f"klava-nevinovata_{version}_x64-setup.exe"
    if not (run["status"] == "completed" and run["conclusion"] == "success"
            and run["event"] == "push" and run["headBranch"] == f"candidate/windows/v{version}"
            and run["headSha"] == revision == manifest["commit"]
            and str(run["attempt"]) == manifest["attempt"]
            and str(run["databaseId"]) == manifest["run_id"]
            and manifest["file"] == name):
        raise ValueError("Run identity or verification record does not match the request")
    with (directory / name).open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != manifest["sha256"]:
            raise ValueError("Installer checksum mismatch")
    return name


def collect(run_id, revision, destination, expected=None):
    if not re.fullmatch(r"[a-f0-9]{40}", revision):
        raise ValueError("Expected a full Git commit SHA")
    run = json.loads(read("gh", "run", "view", str(run_id), "-R", FORK, "--json",
                          "attempt,conclusion,databaseId,event,headBranch,headSha,status,workflowDatabaseId"))
    workflow = json.loads(read("gh", "api", f"repos/{FORK}/actions/workflows/{run['workflowDatabaseId']}"))
    if workflow["path"] != ".github/workflows/personal-windows.yml":
        raise ValueError("Unexpected workflow")
    if run["conclusion"] != "success" or run["headSha"] != revision:
        raise ValueError("Expected a successful run for the requested commit")
    name = f"verified-windows-{revision}-{run['attempt']}"
    destination.mkdir(exist_ok=True, parents=True)
    final = destination / f"{run_id}-{run['attempt']}"
    def checked_file(directory):
        manifest = json.loads((directory / "verification.json").read_text())
        if expected and any(manifest.get(k) != v for k, v in expected.items()):
            raise ValueError("Installer was tested against a different release pair")
        return verify(run, manifest, revision, directory)

    if final.exists():
        return final / checked_file(final)
    with tempfile.TemporaryDirectory(dir=destination) as tmp:
        directory = Path(tmp, "artifact")
        subprocess.run(["gh", "run", "download", str(run_id), "-R", FORK, "-n", name,
                        "-D", directory], check=True)
        file_name = checked_file(directory)
        directory.rename(final)
        return final / file_name


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run_id", type=int)
    parser.add_argument("revision")
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    print(collect(args.run_id, args.revision, args.destination))
