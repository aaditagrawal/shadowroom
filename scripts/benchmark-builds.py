#!/usr/bin/env -S uv run --no-project python
"""Measure clean Blood builds in a disposable source tree. Never modify the running app."""

import argparse
import hashlib
import json
import os
import platform
import statistics
import subprocess
import tarfile
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=int, default=1)
    parser.add_argument(
        "--command", choices=("check", "test", "build"), default="build"
    )
    parser.add_argument("--output", type=Path, help="create a new JSON report here")
    args = parser.parse_args()
    if args.samples < 1 or args.samples > 100:
        parser.error("--samples must be in the range 1 to 100")
    if args.output and (args.output.exists() or args.output.is_symlink()):
        parser.error("--output must be an unused path")
    report = {
        "target": args.command,
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count(),
        "cache": "prepared packages, fresh compiler workspaces",
    }
    timings = []
    with tempfile.TemporaryDirectory(prefix="photo-build-") as temp:
        work = Path(temp)
        archive = work / "source.tar.xz"
        with (work / "build.log").open("w+") as log:

            def run(command, cwd):
                try:
                    subprocess.run(
                        command,
                        cwd=cwd,
                        stdout=log,
                        stderr=subprocess.STDOUT,
                        check=True,
                    )
                except subprocess.CalledProcessError as exc:
                    log.seek(0)
                    raise SystemExit(log.read()[-4096:]) from exc

            run(["scripts/blood-native/archive", archive], ROOT)
            with archive.open("rb") as stream:
                report["sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
            with tarfile.open(archive) as sources:
                sources.extractall(work, filter="data")
            (source,) = work.glob("*-blood")
            report["app"] = source.name
            run(["make", "-j1", "prepare"], source)
            for _ in range(args.samples):
                start = time.monotonic_ns()
                run(["make", "-j1", args.command], source)
                timings.append((time.monotonic_ns() - start) / 1e9)
            if args.command == "build":
                release = source / "target/blood-native/bin"
                report["release_bytes"] = sum(
                    p.stat().st_size for p in release.rglob("*") if p.is_file()
                )
    report["seconds"] = timings
    report["median_seconds"] = statistics.median(timings)
    content = json.dumps(report, indent=2) + "\n"
    if args.output:
        with args.output.open("x") as dest:
            dest.write(content)
    print(content, end="")


if __name__ == "__main__":
    main()
