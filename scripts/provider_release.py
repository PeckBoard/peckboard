"""Identify provider tags and sign the exact release manifest served to clients."""
import base64
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib


ROOT = Path(__file__).resolve().parents[1]
PROVIDERS = ("antigravity", "claude", "codex", "cursor", "gemini", "grok", "kimi",
             "mock", "ollama", "openai-compat")
TARGETS = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin", "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
)


def identify(tag):
    for provider in PROVIDERS:
        prefix = f"provider-{provider}-"
        if tag.startswith(prefix):
            package = ROOT / "peck-plugins" / provider / "Cargo.toml"
            version = tomllib.loads(package.read_text())["package"]["version"]
            if tag != prefix + version:
                raise SystemExit(f"Tag must match package version {version}")
            return provider, version
    raise SystemExit("Unknown provider tag")


def sign(tag, provider, version, dry_run):
    directory = Path(os.environ["ASSET_DIR"])
    minimum = os.environ["MIN_PECKBOARD"]
    if not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", minimum):
        raise SystemExit("MIN_PECKBOARD must be a release version")
    base = f"https://github.com/{os.environ['GITHUB_REPOSITORY']}/releases/download/{tag}"
    artifacts = {}
    for target in TARGETS:
        suffix = ".exe" if "windows" in target else ""
        name = f"peckboard-provider-{provider}-{target}{suffix}"
        with (directory / name).open("rb") as asset:
            if not os.fstat(asset.fileno()).st_size:
                raise SystemExit(f"Empty artifact: {name}")
            digest = hashlib.file_digest(asset, "sha256").hexdigest()
        artifacts[target] = {"url": f"{base}/{name}", "sha256": digest}
    if dry_run:
        key = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519"])
    else:
        key = os.environ.pop("PECKBOARD_PROVIDER_SIGNING_PRIVATE_KEY", "").encode()
        if not key.strip():
            raise SystemExit("Missing provider signing key")
    public = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=key)
    # RFC 8410 SubjectPublicKeyInfo prefix and 32-byte Ed25519 public key.
    if len(public) != 44 or not public.startswith(bytes.fromhex("302a300506032b6570032100")):
        raise SystemExit("Provider signing key must be Ed25519")
    if not dry_run:
        configured = os.environ.get("PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY", "")
        if not configured:
            raise SystemExit("Missing PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY")
        if not re.fullmatch(r"[0-9A-Fa-f]{64}", configured):
            raise SystemExit("PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY must be 64 hex digits")
        if bytes.fromhex(configured) != public[-32:]:
            raise SystemExit("PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY does not match the signing private key")
    manifest = directory / "provider-release.json"
    metadata = dict(provider_id=provider, version=version, protocol=1,
                    min_peckboard=minimum, artifacts=artifacts)
    manifest.write_bytes((json.dumps(metadata, indent=2) + "\n").encode())
    signature = subprocess.check_output(["openssl", "pkeyutl", "-sign", "-rawin",
                                         "-inkey", "/dev/stdin", "-in", str(manifest)], input=key)
    (directory / "provider-release.json.sig").write_text(signature.hex(), encoding="ascii")
    entry = dict(id=provider, version=version, min_peckboard=minimum,
                 manifest_url=f"{base}/provider-release.json",
                 signature_url=f"{base}/provider-release.json.sig")
    (directory / "provider-registry-entry.json").write_text(
        json.dumps(entry, indent=2) + "\n", encoding="utf-8")


def semver(value):
    number = r"(0|[1-9][0-9]*)"
    identifier = r"[0-9A-Za-z-]+"
    identifiers = rf"{identifier}(?:\.{identifier})*"
    match = re.fullmatch(rf"{number}\.{number}\.{number}(?:-({identifiers}))?(?:\+{identifiers})?", value)
    if not match:
        raise ValueError(f"Invalid semantic version: {value}")
    major, minor, patch, prerelease = match.groups()
    parts = []
    for part in prerelease.split(".") if prerelease else ():
        if part.isdigit() and len(part) > 1 and part.startswith("0"):
            raise ValueError(f"Invalid numeric prerelease identifier: {part}")
        parts.append((0, int(part)) if part.isdigit() else (1, part))
    return int(major), int(minor), int(patch), prerelease is None, parts


def github_api(method, path, payload=None):
    url = f"https://api.github.com/repos/{os.environ['GITHUB_REPOSITORY']}/{path}"
    request = Request(url, method=method, headers={
        "Authorization": "Bearer " + os.environ["GH_TOKEN"],
        "Content-Type": "application/json",
    }, data=json.dumps(payload).encode() if payload is not None else None)
    with urlopen(request, timeout=30) as response:
        return json.load(response)


def update_catalog(api, entry, commit, pause=time.sleep):
    branch = "provider-catalog"
    ref = f"git/ref/heads/{branch}"
    try:
        api("GET", ref)
    except HTTPError as error:
        if error.code != 404:
            raise
        try:
            api("POST", "git/refs", {"ref": f"refs/heads/{branch}", "sha": commit})
        except HTTPError as race:
            if race.code not in (409, 422):
                raise
            api("GET", ref)  # Confirm another release initialized the branch.

    path = "contents/provider-index.json"
    incoming = semver(entry["version"])
    for attempt in range(8):
        try:
            file = api("GET", f"{path}?ref={branch}")
        except HTTPError as error:
            if error.code != 404:
                raise
            file = None
        index = json.loads(base64.b64decode(file["content"])) if file else {"provider_releases": []}
        entries = index["provider_releases"]
        for existing in entries:
            if existing["id"] == entry["id"] and semver(existing["version"]) >= incoming:
                return
        index["provider_releases"] = sorted(
            [row for row in entries if row["id"] != entry["id"]] + [entry], key=lambda row: row["id"])
        contents = (json.dumps(index, indent=2) + "\n").encode()
        payload = dict(branch=branch, message=f"Index {entry['id']} {entry['version']}",
                       content=base64.b64encode(contents).decode())
        if file:
            payload["sha"] = file["sha"]
        try:
            api("PUT", path, payload)
            return
        except HTTPError as error:
            if error.code not in (409, 422) or attempt == 7:
                raise
            pause(min(2 ** attempt, 8))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=("identify", "sign", "dry-run", "catalog"))
    action = parser.parse_args().action
    tag = os.environ["PROVIDER_TAG"]
    provider, version = identify(tag)
    if action == "identify":
        print(f"provider={provider}")
    elif action == "catalog":
        entry = json.loads((Path(os.environ["ASSET_DIR"]) / "provider-registry-entry.json").read_bytes())
        if (entry["id"], entry["version"]) != (provider, version):
            raise SystemExit("Registry entry does not match the published tag")
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        update_catalog(github_api, entry, commit)
    else:
        sign(tag, provider, version, action == "dry-run")
