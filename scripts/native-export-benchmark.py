#!/usr/bin/env python3
"""Time a real selection export with sidecars on an isolated X11 display.

Use a fresh output directory and a dedicated 1920 × 1200 XTEST display at
scale 1. Requires xdotool. Use --count 1 for a single selection or --count
256 --quit-during-export to also check Ctrl+Q after the running manifest.
"""

import argparse
import ctypes as ct
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import time
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "fixture", Path(__file__).with_name("native-rename-benchmark.py")
)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
native = fixture.load("native-extended")
regressions = fixture.load("native-regressions")
require, wait_for = fixture.require, fixture.wait_for
now = time.monotonic_ns


def make_shoot(root, count):
    shoot = root / "shoot"
    shoot.mkdir()
    seed = root / "seed.bmp"
    native.smoke.bmp(seed, 64, 40, 1)
    data = bytearray(seed.read_bytes())
    start = int.from_bytes(data[10:14], "little")
    for i in range(count):
        data[start : start + 3] = i.to_bytes(3, "little")
        photo = shoot / f"capture-{i:04}.bmp"
        photo.write_bytes(data)
        photo.with_suffix(".xmp").write_text(f"<xmp>original-{i}</xmp>")
        for path in (photo, photo.with_suffix(".xmp")):
            os.utime(path, (1700000000 + i,) * 2)
    return shoot


def snapshot(folder):
    return {
        p.name: (native.smoke.digest(p), p.stat().st_mtime_ns) for p in folder.iterdir()
    }


def verify(manifest, source, originals, tool):
    dest = manifest.parent
    data = json.loads(manifest.read_text())
    count = len(originals) // 2
    require(
        data["schema_version"] == 1
        and data["state"] == "completed"
        and data["completed_groups"] == count
        and data["completed_files"] == 2 * count
        and not data["failed_groups"]
        and len(data["groups"]) == count,
        "Wrong final manifest",
    )
    records = []
    for i, group in enumerate(data["groups"]):
        stem = f"capture-{i:04}"
        require(
            group["photo_id"] == i + 1
            and group["basename"] == stem
            and Path(group["original"]) == source / (stem + ".bmp")
            and group["status"] == "verified"
            and group["error"] is None
            and [f["kind"] for f in group["files"]] == ["original", "sidecar"],
            f"Wrong group for {stem}",
        )
        for ext, item in zip((".bmp", ".xmp"), group["files"]):
            name = stem + ext
            src, target = source / name, dest / name
            require(
                item["status"] == "verified"
                and item["error"] is None
                and item["output_retained"]
                and Path(item["source"]) == src
                and Path(item["destination"]) == target
                and target.is_file()
                and not target.is_symlink()
                and item["bytes"] == src.stat().st_size == target.stat().st_size
                and native.smoke.digest(target) == originals[name][0]
                and target.read_bytes() == src.read_bytes()
                and re.fullmatch("[0-9a-f]{64}", item["blake3"])
                and (
                    tool is None or regressions.blake3(target, tool) == item["blake3"]
                ),
                f"Wrong exported file or digest for {name}",
            )
            records.append((i + 1, name, item["bytes"], item["blake3"]))
    require(
        {p.name for p in dest.iterdir()} == set(originals) | {manifest.name},
        "Extra output",
    )
    require(snapshot(source) == originals, "An original changed")
    return hashlib.sha256(json.dumps(records).encode()).hexdigest()


def measure(app, env, dest, count, quit_now):
    x = app.x
    tool = native.smoke.xdotool_path(None)
    require(tool and tool.is_file(), "xdotool required")
    libs = tool.parent.parent / "lib64"
    if libs.is_dir():
        env = env.copy()
        env["LD_LIBRARY_PATH"] = str(libs) + os.pathsep + env.get("LD_LIBRARY_PATH", "")

    def command(*args):
        return subprocess.check_output(
            [tool, *args], env=env, timeout=10, text=True
        ).strip()

    def guard():
        require(
            app.process.poll() is None
            and x.cardinal(app.window, "_NET_WM_PID") == app.process.pid
            and int(command("getwindowfocus")) == app.window,
            "Private window lost focus",
        )

    def ctrl(key):
        guard()
        x.key("Control_L", True)
        try:
            stamp = x.key(key, True)
            x.key(key, False)
            return stamp
        finally:
            x.key("Control_L", False)

    dest.mkdir()
    ctrl("e")
    picker = wait_for(
        lambda: p if (p := app.state()["folder_picker"]) and not p["loading"] else None,
        10,
        "export picker",
    )
    require(picker["purpose"] == "Export selection", "Wrong export mode")
    ctrl("l")
    ctrl("a")
    guard()
    command("type", "--clearmodifiers", "--delay", "3", "--", str(dest))
    wait_for(
        lambda: app.state()["folder_picker"]["address"] == str(dest), 10, "destination"
    )
    time.sleep(0.35)
    jobs = len(app.state()["export_jobs"])
    sample = fixture.window.reader(app)

    def footer():
        pixels = bytearray(sample((180, 874, 430, 24)))
        del pixels[3::4]
        return hashlib.sha256(pixels).hexdigest()

    before = footer()
    manifest = dest / "shadowroom-selection-manifest.json"
    started = ctrl("Return")

    def running():
        try:
            with manifest.open("rb") as handle:
                stat = os.fstat(handle.fileno())
                if stat.st_size:
                    return stat.st_ino, now(), json.load(handle)
        except FileNotFoundError:
            pass

    inode, marker, data = wait_for(running, 60, "running manifest", 0.0008)
    require(
        data["state"] == "running"
        and data["mode"] == "selection"
        and data["schema_version"] == 1,
        "Missed the running manifest",
    )
    result = {"confirm_to_marker_ms": (marker - started) / 1e6}
    if quit_now:
        sent = ctrl("q")
        app.process.wait(timeout=120)
        result["quit_to_exit_ms"] = (now() - sent) / 1e6
        app.finish()
        return manifest, result

    # The running manifest is atomically replaced on completion. Read back
    # the exact final status text independently, including the status fade.
    wait_for(lambda: manifest.stat().st_ino != inode, 120, "published manifest", 0.0008)
    published = now()
    samples = []
    while now() - published < 750_000_000:
        pixels = footer()
        if not samples or pixels != samples[-1][1]:
            samples.append((now(), pixels))
        time.sleep(0.002)
    state = app.state()
    stable = footer()
    text = "photo" if count == 1 else "photos"
    require(
        len(state["export_jobs"]) == jobs + 1
        and state["export_jobs"][-1]["state"] == "completed"
        and state["export_jobs"][-1]["completed"] == 2 * count
        and state["notice"]
        == f"Exported {count} {text} ({2 * count} files) to {dest.name}"
        and stable != before
        and stable == samples[-1][1],
        "Missing export confirmation",
    )
    visible = next(t for t, pixels in samples if pixels == stable)
    result.update(
        confirm_to_manifest_ms=(published - started) / 1e6,
        confirm_to_pixels_ms=(visible - started) / 1e6,
        footer_sha256=stable,
    )
    return manifest, result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--private-display", required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--count", type=int, default=256)
    parser.add_argument("--samples", type=int, default=2)
    parser.add_argument("--quit-during-export", action="store_true")
    parser.add_argument(
        "--blake3-tool", type=Path, help="Optional b3sum-compatible executable"
    )
    args = parser.parse_args()
    require(args.private_display.strip(), "A dedicated XTEST display is required")
    require(1 <= args.count <= 1000 and 1 <= args.samples <= 20, "Invalid fixture size")
    root = args.output.resolve()
    binary = args.binary.resolve(strict=True)
    env = fixture.private_environment(root, args.private_display)
    env["SHADOWROOM_FILE_CHOOSER"] = "builtin"
    settings = {
        "auto_discover_drives": False,
        "auto_advance": False,
        "show_getting_started": False,
        "grouping_mode": "off",
        "view_mode": "grid",
        "memory_budget_mb": 192,
    }
    (root / "config/shadowroom/settings.json").write_text(json.dumps(settings))
    source = make_shoot(root, args.count)
    originals = snapshot(source)
    x = fixture.window.driver.X(args.private_display)
    x.x.XCloseDisplay.argtypes = [ct.c_void_p]
    app = native.Run.__new__(native.Run)
    try:
        require(
            not any(x.cardinal(w, "_NET_WM_PID") for w in x.children(x.root)),
            "Display in use",
        )
        app.__init__(binary, env, root, 1)
        app.x = x
        app.window = wait_for(
            lambda: x.find_window(app.process.pid), 12, "private app window"
        )
        x.place(app.window, (1440, 900))
        x.focus(app.window)
        app.client.call("import", {"path": str(source)})
        wait_for(
            lambda: (s := app.state())["total"] == args.count and not s["indexing"],
            30,
            "shoot",
        )
        app.client.call("command", {"name": "select_all"})
        wait_for(lambda: len(app.state()["selection"]) == args.count, 10, "selection")
        time.sleep(1)
        report = {
            "binary_sha256": native.smoke.digest(binary),
            "photos": args.count,
            "checked_blake3": bool(args.blake3_tool),
            "trials": [],
        }
        for index in range(args.samples + int(args.quit_during_export)):
            quitting = index == args.samples
            manifest, result = measure(
                app, env, root / f"copy-{index}", args.count, quitting
            )
            result["record_digest"] = verify(
                manifest, source, originals, args.blake3_tool
            )
            if quitting:
                report["quit"] = result
            else:
                require(
                    all(
                        t["footer_sha256"] != result["footer_sha256"]
                        for t in report["trials"]
                    ),
                    "Expected different status text for each destination",
                )
                report["trials"].append(result)
            print(json.dumps(result), flush=True)
        if not args.quit_during_export:
            require(
                app.process.poll() is None
                and x.cardinal(app.window, "_NET_WM_PID") == app.process.pid,
                "Private window disappeared",
            )
            x.focus(app.window)
            x.key("Control_L", True)
            try:
                x.key("q", True)
                x.key("q", False)
            finally:
                x.key("Control_L", False)
            app.finish()
        require(snapshot(source) == originals, "An original changed during shutdown")
        (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    finally:
        if hasattr(app, "process") and app.process.poll() is None:
            app.abort()
        x.x.XCloseDisplay(x.d)


if __name__ == "__main__":
    main()
