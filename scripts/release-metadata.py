#!/usr/bin/env python3
"""Validate Blood entry points, frozen dependencies and the release tag."""

import argparse
import hashlib
import json
import os
import re
import subprocess
from pathlib import Path

APP = "shadowroom"
DESKTOP_SHA = "632865de62056bb2ba82a0c4e043d50dd2dea96e409292dc68bcfa0cfe5ad828"
IMAGE_SHA = "f3fbf032083f2a07e1d547f1e578ae06f01441ca5f38c55ba041af9d123b96fa"
LOCKS = {
    "scripts/blood-native/desktop.lock": DESKTOP_SHA,
    "engine-blood/package.lock": IMAGE_SHA,
}
if APP == "shadowroom":
    LOCKS["remote-blood/package.lock"] = IMAGE_SHA


def check_release(root: Path, tag: str = "") -> str:
    for relative, expected in LOCKS.items():
        lock = root / relative
        if (
            lock.is_symlink()
            or not lock.is_file()
            or hashlib.sha256(lock.read_bytes()).hexdigest() != expected
        ):
            raise SystemExit(f"{relative} differs from the reviewed dependency lock")
    for name in ("desktop", "engine", "mcp", "remote"):
        folder = root / f"{name}-blood"
        package = folder / "package.blood"
        build = folder / "build.sh"
        if (
            not (build.is_file() and package.is_file())
            or build.is_symlink()
            or package.is_symlink()
        ):
            raise SystemExit(f"Missing regular {name} manifest or build script")
        expected = (
            f"{APP}.{name}.main" if APP == "shadowroom" or name == "desktop" else "main"
        )
        text = package.read_text()
        if re.findall(r'^\s*entry:\s*"([^"]+)"', text, re.MULTILINE) != [expected]:
            raise SystemExit(f"{name} must declare entry {expected}")
        if name == "desktop":
            versions = re.findall(
                r'^\s*version:\s*"(\d+\.\d+\.\d+)"', text, re.MULTILINE
            )
            if len(versions) != 1:
                raise SystemExit("Expected a single numeric desktop version")
            version = versions[0]
    if tag and tag != f"v{version}":
        raise SystemExit(
            f"Release tag {tag!r} must match desktop-blood/package.blood v{version}"
        )
    return version


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--source-only",
        action="store_true",
        help="Check an unpacked archive without using Git",
    )
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    tag = (
        os.environ.get("GITHUB_REF_NAME", "")
        if os.environ.get("GITHUB_REF_TYPE") == "tag"
        else ""
    )
    values = {"version": check_release(root, tag)}
    if not args.source_only:
        for key, command in (
            ("commit", ["rev-parse", "HEAD"]),
            ("source_date_epoch", ["show", "-s", "--format=%ct", "HEAD"]),
        ):
            values[key] = subprocess.check_output(
                ["git", *command], cwd=root, text=True
            ).strip()
        if output := os.environ.get("GITHUB_OUTPUT"):
            with Path(output).open("a") as destination:
                destination.writelines(
                    f"{name}={value}\n" for name, value in values.items()
                )
    print(json.dumps(values))


if __name__ == "__main__":
    main()
