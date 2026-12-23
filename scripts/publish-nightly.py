"""Publish one verified target. The Release workflow serializes these writers."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True).strip()


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def artifacts(directory, archive):
    files = {p.name: p for p in directory.iterdir() if p.is_file()}
    packages = {}
    for name, path in files.items():
        if name.endswith(".sha256"):
            continue
        if not re.fullmatch(r"mirrorproxy[-_][\w.+-]+\.(tar\.gz|zip|exe|deb|rpm)", name):
            raise ValueError(f"Unexpected artifact: {name}")
        digest = sha256(path)
        if files[name + ".sha256"].read_text().split() != [digest, name]:
            raise ValueError(f"Invalid checksum for {name}")
        packages[name] = digest
    expected_archives = {item.strip() for item in archive.split(",") if item.strip()}
    if not expected_archives or not expected_archives <= packages.keys() or len(files) != 2 * len(packages):
        raise ValueError(f"Incomplete artifact set for {archive}")
    return packages


def current_packages(assets, sha):
    # The rolling release also contains files from older runs. Only advertise
    # pairs whose GitHub digests match the labeled checksum for this commit.
    uploaded = {a["name"]: a for a in assets if a["state"] == "uploaded"}
    result = {}
    for name, asset in uploaded.items():
        checksum = uploaded.get(name + ".sha256")
        if not checksum or checksum["label"] != f"{name}.sha256 ({sha})":
            continue
        digest = (asset.get("digest") or "").removeprefix("sha256:")
        if not re.fullmatch("[a-f0-9]{64}", digest):
            continue
        expected = hashlib.sha256(f"{digest}  {name}\n".encode()).hexdigest()
        if checksum.get("digest") == "sha256:" + expected:
            result[name] = digest
    return result


def main():
    repo = os.environ["GITHUB_REPOSITORY"]
    sha = os.environ["GITHUB_SHA"]
    directory = Path("release-artifacts")
    packages = artifacts(directory, os.environ["EXPECTED_ARCHIVE"])
    api = f"repos/{repo}"
    if gh("api", f"{api}/git/ref/heads/main", "--jq", ".object.sha") != sha:
        print("Skipping superseded Nightly commit", sha)
        return

    tags = json.loads(gh("api", f"{api}/git/matching-refs/tags/nightly"))
    if any(tag["ref"] == "refs/tags/nightly" for tag in tags):
        gh("api", "-X", "PATCH", f"{api}/git/refs/tags/nightly", "-f", f"sha={sha}", "-F", "force=true")
    else:
        gh("api", f"{api}/git/refs", "-f", "ref=refs/tags/nightly", "-f", f"sha={sha}")
    releases = gh("api", "--paginate", f"{api}/releases?per_page=100",
                  "--jq", '.[] | select(.tag_name == "nightly") | .id')
    if not releases:
        gh("release", "create", "nightly", "--verify-tag", "--title", "Nightly",
           "--prerelease", "--latest=false", "--notes", f"Building {sha}")

    def assets():
        return json.loads(gh("api", f"{api}/releases/tags/nightly"))["assets"]

    files = []
    for name, digest in packages.items():
        sidecar = directory / (name + ".sha256")
        sidecar.write_bytes(f"{digest}  {name}\n".encode())
        files.extend([str(directory / name), f"{sidecar}#{sidecar.name} ({sha})"])
    existing = {a["name"]: a.get("digest") for a in assets()}
    for script in [Path("scripts/install.sh"), Path("scripts/install.ps1")]:
        if existing.get(script.name) != "sha256:" + sha256(script):
            files.append(str(script))
    gh("release", "upload", "nightly", "--clobber", *files)

    published = current_packages(assets(), sha)
    if not packages.items() <= published.items():
        raise ValueError("Uploaded Nightly files failed digest verification")
    with tempfile.TemporaryDirectory() as tmp:
        index = Path(tmp) / "index"
        index.mkdir()
        sums = Path(tmp) / "SHA256SUMS"
        body = Path(tmp) / "body.md"
        with sums.open("w") as out:
            for name, digest in sorted(published.items()):
                (index / name).touch()
                print(f"{digest}  {name}", file=out)
        subprocess.run([sys.executable, "scripts/generate-release-body.py", index, repo,
                        "nightly", body], check=True)
        gh("release", "upload", "nightly", "--clobber", str(sums))
        gh("release", "edit", "nightly", "--title", "Nightly", "--prerelease",
           "--latest=false", "--notes-file", str(body))
        print(f"Verified {len(published)} Nightly packages for {sha}")


if __name__ == "__main__":
    main()
