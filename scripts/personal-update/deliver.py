"""Stage a verified Windows installer in Downloads. Never execute the artifact."""

import argparse
import json
import re
from pathlib import Path
from urllib.parse import urlencode

from collect import collect
from watch import FORK, UPSTREAM, latest, read


def candidate(refs, base, upstream):
    prefix = f"refs/heads/candidate/windows/{upstream}-"
    current = tuple(map(int, re.findall(r"\d+", base)))
    matches = []
    for item in refs:
        ref = item["ref"]
        if ref.startswith(prefix) and re.fullmatch(r"[1-9][0-9]*", ref[len(prefix):]):
            branch = ref.removeprefix("refs/heads/")
            version = branch.rsplit("/v", 1)[1]
            number = tuple(map(int, re.findall(r"\d+", version)))
            if number > current and item["object"]["type"] == "commit":
                matches.append((number, branch, version, item["object"]["sha"]))
    return max(matches)[1:] if matches else None


def deliver(destination):
    base, upstream = latest(FORK), latest(UPSTREAM)
    repo = f"repos/{FORK}"
    refs = json.loads(read("gh", "api", f"{repo}/git/matching-refs/heads/candidate/windows/{upstream}-"))
    match = candidate(refs, base, upstream)
    if not match:
        return None
    branch, version, sha = match
    query = urlencode(dict(event="push", branch=branch, head_sha=sha, per_page=1))
    endpoint = f"{repo}/actions/workflows/personal-windows.yml/runs?{query}"
    runs = json.loads(read("gh", "api", endpoint))["workflow_runs"]
    if not runs or runs[0]["status"] != "completed" or runs[0]["conclusion"] != "success":
        return None
    expected = dict(version=version, base=base, upstream_tag=upstream,
                    base_commit=read("gh", "api", f"{repo}/commits/{base}", "--jq", ".sha"),
                    upstream_commit=read("gh", "api", f"repos/{UPSTREAM}/commits/{upstream}", "--jq", ".sha"))
    return collect(runs[0]["id"], sha, destination, expected)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    ready = deliver(parser.parse_args().destination)
    if ready:
        # Printable ASCII also survives the scheduler's default OEM code page.
        print(json.dumps(str(ready)))
