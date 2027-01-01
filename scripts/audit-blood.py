#!/usr/bin/env -S uv run --no-project python
"""Check every first-party Blood package and inspect the native release binaries."""

import argparse
import hashlib
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PARTS = {
    "desktop": "desktop-blood",
    "engine": "engine-blood",
    "mcp": "mcp-blood",
    "remote": "remote-blood",
    "inspector": "agent",
    "kernels": "kernels",
    "launcher": "scripts/blood-native/launcher",
    "renderer": "scripts/blood-native/renderer/adapter",
}
# A new script inside an application package deserves the same review as a
# new native source. Only these entry points belong to build and test tooling.
SUPPORT = {
    "desktop-blood/build.sh",
    "desktop-blood/gen_assets.py",
    "desktop-blood/live_check.py",
    "desktop-blood/scripts/ax-abi.sh",
    "desktop-blood/tests/test_workflows.py",
    "desktop-blood/tests/ui-workflows",
    "engine-blood/build.sh",
    "engine-blood/embed-models.sh",
    "engine-blood/tests/test_engine.py",
    *(f"engine-blood/tests/jpeg/{name}.jpg" for name in (
        "411", "420", "420-progressive", "420-restart", "422", "440", "444", "gray-progressive"
    )),
    "mcp-blood/build.sh",
    "mcp-blood/check.py",
    "remote-blood/build.sh",
    "remote-blood/check.py",
    "remote-blood/client_check.py",
}
SQLITE = "sqlite/vendor/sqlite3.c"
IGNORED = {"target", ".blood", ".git", ".venv", "__pycache__", "node_modules"}
INTEROP = {
    "scripts/blood-native/renderer/abi.h": "compile-time checks against Dawn",
    "scripts/blood-native/renderer/wgpu.h": "WebGPU declarations and aliases",
    "scripts/blood-native/linux-input.patch": "upstream Linux host callback wiring",
}
NATIVE_EXTENSIONS = {
    ".c", ".cc", ".cpp", ".cxx", ".m", ".mm", ".h", ".hpp", ".go", ".rs",
    ".swift", ".zig", ".s", ".asm", ".so", ".a", ".o", ".patch",
}


def check_integration(root):
    for relative in INTEROP:
        if not (root / relative).is_file() or (root / relative).is_symlink():
            raise SystemExit(f"Missing native interface {relative}")
    for base in (root / "src", root / "scripts/blood-native"):
        for path in base.rglob("*"):
            if IGNORED.intersection(path.relative_to(base).parts):
                continue
            relative = path.relative_to(root).as_posix()
            if path.is_symlink():
                raise SystemExit(f"Unexpected link at {relative}")
            if not path.is_file() or relative in INTEROP:
                continue
            if path.suffix.lower() in NATIVE_EXTENSIONS:
                raise SystemExit(f"Unexpected native source or object at {relative}")
            if base.name == "src":
                raise SystemExit(f"Unexpected legacy application file at {relative}")


def source_report(root=ROOT):
    packages = {}
    for name in ("Cargo.toml", "Cargo.lock", "build.rs"):
        if (root / name).exists():
            raise SystemExit(f"Unexpected legacy build input {name}")
    check_integration(root)
    for part, relative in PARTS.items():
        base = root / relative
        manifest = base / "package.blood"
        sources = []
        for path in sorted(base.rglob("*")):
            if IGNORED.intersection(path.relative_to(base).parts):
                continue
            if path.is_symlink():
                raise SystemExit(f"Unexpected link in {relative}: {path.name}")
            if not path.is_file():
                continue
            if path.suffix == ".blood":
                sources.append(path)
            elif (path.suffix not in {".md", ".txt"} and path.name != "package.lock"
                  and path.relative_to(root).as_posix() not in SUPPORT):
                raise SystemExit(f"Unexpected build input in {relative}: {path.name}")
        if len(sources) < 2 or manifest not in sources:
            raise SystemExit(f"Missing Blood package in {relative}")
        c_inputs = re.findall(r"\bc_sources\s*:\s*\[([^]]*)]", manifest.read_text())
        expected = [f'"{SQLITE}"'] if part in ("engine", "inspector") else []
        if [line.strip() for line in c_inputs] != expected:
            raise SystemExit(f"Unexpected native sources in {relative}/package.blood")
        packages[part] = {
            "blood_files": len(sources),
            "blood_bytes": sum(p.stat().st_size for p in sources),
            "external_c_sources": [SQLITE] if c_inputs else [],
        }
    return packages


def artifacts(app, directory):
    records = {}
    for suffix in ("", "-engine", "-remote", "-mcp", "-launch"):
        exe = directory / (app + suffix)
        if not exe.is_file() or exe.is_symlink() or not (exe.stat().st_mode & 0o111):
            raise SystemExit(f"Expected a native executable at {exe}")
        dynamic = subprocess.check_output(
            ["readelf", "-dW", exe],
            text=True,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        )
        if re.search(
            r"lib(?:gpui|wgpu_native|std-[a-fA-F0-9]{12,}|blood_rt_dev)|/builddir/|/home/",
            dynamic,
        ):
            raise SystemExit(f"Unexpected dependency or build path in {exe}")
        libs = sorted(re.findall(r"\(NEEDED\).*\[([^\]]+)\]", dynamic))
        if not libs or (
            not suffix
            and not {"libwebgpu_dawn.so", "libatk-bridge-2.0.so.0"}.issubset(libs)
        ):
            raise SystemExit(f"Missing native libraries for {exe.name}")
        with exe.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        records[exe.name] = {
            "sha256": digest,
            "bytes": exe.stat().st_size,
            "needed": libs,
        }
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binaries",
        type=Path,
        metavar="DIR",
        help="inspect the ELF files in this release",
    )
    args = parser.parse_args()
    manifest = (ROOT / "desktop-blood/package.blood").read_text()
    match = re.search(
        r'^\s*name:\s*"(shadowroom)\.desktop"', manifest, re.MULTILINE
    )
    if not match:
        raise SystemExit("Unrecognized desktop manifest")
    app = match[1]
    result = {"application": app, "packages": source_report(), "native_interfaces": INTEROP}
    if args.binaries is not None:
        result["release"] = artifacts(app, args.binaries)
    print(json.dumps(result, sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
