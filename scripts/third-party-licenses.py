"""Write src-tauri/resources/licenses/THIRD-PARTY.txt: what the app ships and under which licenses.

Run before a release, after any change to Cargo.lock, bun.lock, vendor/ or the fonts:
    python scripts/third-party-licenses.py [--node-modules <dir>]
Reads the downloaded packages only: no network, no package code is executed.
Fails on a license that is not in ALLOWED, so a new one gets looked at first.
"""

import argparse
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "src-tauri/resources/licenses/THIRD-PARTY.txt"
TARGETS = [
    f"{arch}-{system}"
    for system in ("pc-windows-msvc", "apple-darwin", "unknown-linux-gnu")
    for arch in ("x86_64", "aarch64")
]
# Each can be part of a GPL-3.0-or-later program.
ALLOWED = set(
    "MIT MIT-0 Apache-2.0 LLVM-exception MPL-2.0 Zlib Unicode-3.0 Unlicense ISC 0BSD "
    "BSD-2-Clause BSD-3-Clause BSL-1.0 CDLA-Permissive-2.0 CC0-1.0".split()
)
LICENSE_FILE = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense)", re.I)
# Build-time only, nothing of it is in the app.
SKIP_NPM = {"@tailwindcss/vite"}
# Crates whose Cargo.toml has no `license` field; read from their license files.
NO_FIELD = {"tauri-nspanel": "MIT OR Apache-2.0"}
VENDORED = "vendor/transcribe-cpp-sys/"
NATIVE = [
    ("transcribe.cpp", "MIT", VENDORED + "LICENSE"),
    ("ggml", "MIT", VENDORED + "ggml/LICENSE"),
    ("miniz", "MIT", VENDORED + "src/third_party/miniz/LICENSE"),
    ("Silero VAD, code and model", "MIT", VENDORED + "src/third_party/silero_vad/LICENSE"),
]
FONTS = [
    "IBM Plex Sans, IBM Plex Mono: Copyright 2017, 2019 IBM Corp. with Reserved Font Name \"Plex\"",
    "Unbounded: Copyright 2022 The Unbounded Project Authors (https://github.com/googlefonts/unbounded)",
    "Noto Sans CJK SC (subset): Copyright 2014-2021 Adobe (http://www.adobe.com/), with Reserved Font Name 'Source'",
]

MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""
BSD_HEAD = """Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.
"""
BSD_3 = """
3. Neither the name of the copyright holder nor the names of its contributors
   may be used to endorse or promote products derived from this software
   without specific prior written permission.
"""
BSD_TAIL = """
THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""
STANDARD = {
    "MIT": MIT,
    "BSD-2-Clause": BSD_HEAD + BSD_TAIL,
    "BSD-3-Clause": BSD_HEAD + BSD_3 + BSD_TAIL,
}
# Long texts are taken from a package that carries the complete one.
COMPLETE = {
    "Apache-2.0": ("Version 2.0, January 2004", "END OF TERMS AND CONDITIONS"),
    "MPL-2.0": ("Mozilla Public License Version 2.0", "Incompatible With Secondary Licenses"),
    "BSL-1.0": ("Boost Software License - Version 1.0", "DEALINGS IN THE SOFTWARE"),
}


def read(path: Path) -> str:
    text = path.read_bytes().decode("utf-8-sig", "replace").replace("\r\n", "\n").replace("\r", "\n")
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n")


def license_files(folder: Path) -> list[Path]:
    return sorted(
        p for p in folder.iterdir()
        if p.is_file() and LICENSE_FILE.match(p.name) and p.suffix.lower() not in (".html", ".rs", ".js", ".json")
    )


def rust_packages() -> list[dict]:
    found = {}
    for target in TARGETS:
        meta = json.loads(subprocess.run(
            ["cargo", "metadata", "--offline", "--locked", "--format-version", "1", "--filter-platform", target],
            cwd=ROOT / "src-tauri", capture_output=True, check=True,
        ).stdout)
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        root = meta["resolve"]["root"]
        queue, seen = [root], set()
        while queue:
            node = queue.pop()
            if node in seen:
                continue
            seen.add(node)
            # Normal dependencies only: build scripts and tests are not shipped.
            queue += [d["pkg"] for d in nodes[node]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
        for node in seen - {root}:
            p = packages[node]
            found[p["name"], p["version"]] = dict(
                name=p["name"], version=p["version"], license=p["license"] or NO_FIELD.get(p["name"]),
                url=re.sub(r"^git\+|\?.*#|#", lambda m: "" if m[0].startswith("git") else " at ", p["source"])
                if (p["source"] or "").startswith("git+")
                else p["repository"] or f"https://crates.io/crates/{p['name']}",
                authors=[re.sub(r"\s*<.*?>", "", a) for a in p["authors"]], folder=Path(p["manifest_path"]).parent,
            )
    return list(found.values())


def npm_packages(modules: Path) -> list[dict]:
    def locate(name: str, base: Path) -> Path:
        while True:
            folder = (base if base == modules else base / "node_modules") / name
            if (folder / "package.json").exists():
                return folder
            if base == modules:
                raise SystemExit(f"{name} is not in {modules}")
            base = base.parent

    root = json.loads((ROOT / "package.json").read_text("utf-8"))
    queue, found = [(d, modules) for d in root["dependencies"] if d not in SKIP_NPM], {}
    while queue:
        name, base = queue.pop()
        folder = locate(name, base)
        p = json.loads((folder / "package.json").read_text("utf-8"))
        if (p["name"], p["version"]) in found:
            continue
        author = p.get("author") or ""
        author = author.get("name", "") if isinstance(author, dict) else re.sub(r"\s*[<(].*", "", author)
        found[p["name"], p["version"]] = dict(
            name=p["name"], version=p["version"], license=p.get("license"),
            url=f"https://www.npmjs.com/package/{p['name']}", authors=[author] if author else [], folder=folder,
        )
        queue += [(d, folder) for d in p.get("dependencies", {})]
    return list(found.values())


def check(p: dict) -> list[str]:
    ids = re.findall(r"[A-Za-z0-9][A-Za-z0-9.\-]*", re.sub(r"\b(OR|AND|WITH)\b", " ", p["license"] or ""))
    if not ids or set(ids) - ALLOWED:
        raise SystemExit(f"Look at the license of {p['name']} {p['version']}: {p['license']}")
    return ids


def texts_of(p: dict, complete: dict) -> list[str]:
    ids, files = check(p), license_files(p["folder"])
    if files:
        # Where MIT is one of the choices, its text is enough.
        mit = [f for f in files if "mit" in f.name.lower()]
        if mit and "AND" not in p["license"]:
            files = mit + [f for f in files if "notice" in f.name.lower()]
        texts = [read(f) for f in files]
        if any(len(t) > 150 for t in texts):
            return texts
    name = next(i for i in ("MIT", "Apache-2.0", "BSD-3-Clause", "BSD-2-Clause", "BSL-1.0", "MPL-2.0") if i in ids)
    project = p["url"].split("github.com/")[-1].split("/tree/")[0].removesuffix(".git") if "github.com/" in p["url"] else p["name"]
    holders = ", ".join(p["authors"]) or f"the {project} authors"
    if name in STANDARD:
        return [f"Copyright (c) {holders}\n\n{STANDARD[name]}"]
    return [complete[name]]


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--node-modules", type=Path, default=ROOT / "node_modules")
    rust, npm = rust_packages(), npm_packages(parser.parse_args().node_modules.resolve())
    packages = sorted(rust, key=lambda p: (p["name"].lower(), p["version"])) + sorted(npm, key=lambda p: (p["name"], p["version"]))

    complete = {}
    for name, marks in COMPLETE.items():
        texts = [t for p in packages for f in license_files(p["folder"]) if all(m in (t := read(f)) for m in marks)]
        complete[name] = min(texts, key=len)

    groups: dict[str, tuple[str, list[str]]] = {}

    def add(text: str, label: str) -> None:
        users = groups.setdefault(re.sub(r"\W+", " ", text).strip().lower(), (text, []))[1]
        if label not in users:
            users.append(label)

    for name, _, path in NATIVE:
        add(read(ROOT / path), name)
    add(f"Copyright (c) The Rust Project Developers\n\n{MIT}", "Rust standard library")
    for p in packages:
        for text in texts_of(p, complete):
            add(text, f"{p['name']} {p['version']}")

    line = "=" * 78
    listing = lambda items: "\n".join(f"{p['name']} {p['version']} | {p['license']} | {p['url']}" for p in items)
    parts = [
        "THIRD-PARTY COMPONENTS OF KLAVA-NEVINOVATA\n\n"
        "Generated by scripts/third-party-licenses.py. One list for Windows, macOS and\n"
        "Linux, so some components are not in your build. The app is based on Handy,\n"
        "see MIT-Handy.txt. Speech models are downloaded separately under their own\n"
        "licenses.\n\n"
        "Source code. Every version below is available at its link or from crates.io and\n"
        "npmjs.com. Components under MPL-2.0 are used unmodified. Our changes to\n"
        "handy-keys and transcribe-cpp-sys are in vendor/ in the source code of the app.",
        "NATIVE CODE\n\n" + "\n".join(f"{n} | {l} | {p}" for n, l, p in NATIVE)
        + "\nRust standard library | MIT OR Apache-2.0 | https://github.com/rust-lang/rust"
        "\n\nWindows builds include the Microsoft Visual C++ runtime under Microsoft's terms."
        "\nThe Linux AppImage includes libraries of the Ubuntu release it was built on, such"
        "\nas GTK and WebKitGTK (LGPL). Their licenses and source code are available from"
        "\nhttps://packages.ubuntu.com.",
        "FONTS, SIL Open Font License 1.1\n\n" + "\n".join(FONTS) + "\n\n" + read(ROOT / "LICENSES/OFL-1.1.txt"),
        f"RUST PACKAGES ({len(rust)})\n\n" + listing(packages[: len(rust)]),
        f"JAVASCRIPT PACKAGES ({len(npm)})\n\n" + listing(packages[len(rust):]),
    ]
    parts += ["Used by: " + ", ".join(users) + "\n\n" + text for text, users in groups.values()]
    OUT.write_text(f"\n\n{line}\n\n".join(parts) + "\n", encoding="utf-8", newline="\n")
    print(f"{OUT.name}: {len(rust)} Rust, {len(npm)} JavaScript, {len(groups)} license texts, {OUT.stat().st_size // 1024} KB")


if __name__ == "__main__":
    main()
