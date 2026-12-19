#!/usr/bin/env python3
"""Measure Open Folder and relaunch to visible JPEGs on an isolated X11 display.

Run once per build and trial with a fresh output directory. Requires ImageMagick,
xdotool and a dedicated 1920 × 1200 XTEST display at 1×. Never pass a user display.
Use --camera-grid --count 96 --folders 1 to exercise the first 12 fully visible
20 MP thumbnails, End to unseen rows, Home, and repeated jumps.
Add --embedded to distinguish first recognizable cells from final pixels.
"""

import argparse
import ctypes as ct
import hashlib
import importlib.util
import json
import os
import struct
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "fixture", Path(__file__).with_name("native-rename-benchmark.py")
)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
native = fixture.load("native-extended")
require, wait_for = fixture.require, fixture.wait_for
now = time.monotonic_ns


def generate(folder, count, folders, camera=False, embedded=False):
    def gradient(colour, marker):
        data = subprocess.check_output(
            [
                "magick",
                "-limit",
                "thread",
                "1",
                "-size",
                "5184x3888" if camera else "640x480",
                "gradient:" + colour,
                *(
                    [
                        "-seed",
                        "42",
                        "-attenuate",
                        "6",
                        "+noise",
                        "Uniform",
                        "-sampling-factor",
                        "4:2:0",
                    ]
                    if camera
                    else []
                ),
                "-quality",
                "90",
                "jpg:-",
            ]
        )
        if not camera:
            return data
        # A normal camera header avoids timing the separate 2 MiB
        # metadata search limit for large JPEGs without EXIF.
        tiff = b"II*\0" + struct.pack("<IH", 8, 3)
        for tag, kind, value in [(256, 4, 5184), (257, 4, 3888), (274, 3, 1)]:
            tiff += struct.pack("<HHII", tag, kind, 1, value)
        if embedded:
            # Same hue test, less blue. One scanline can identify whether
            # each tile still shows the temporary image or the real decode.
            thumb = subprocess.check_output(
                ["magick", "-size", "160x120", "xc:" + marker, "jpg:-"]
            )
            thumbnail_ifd = len(tiff) + 4
            payload = thumbnail_ifd + 2 + 4 * 12 + 4
            tiff += struct.pack("<IH", thumbnail_ifd, 4)
            for tag, kind, value in [
                (0x103, 3, 6),
                (0x112, 3, 1),
                (0x201, 4, payload),
                (0x202, 4, len(thumb)),
            ]:
                tiff += struct.pack("<HHII", tag, kind, 1, value)
            tiff += bytes(4) + thumb
        else:
            tiff += bytes(4)
        exif = b"Exif\0\0" + tiff
        header = b"\xff\xe1" + struct.pack(">H", len(exif) + 2) + exif
        return data[:2] + header + data[2:]

    first = gradient("#12dade-#26f584", "#12de54")
    last = gradient("#ed27c5-#f43994", "#ed2450") if camera else first
    per_folder = count // folders
    for i in range(count):
        roll = i // per_folder
        directory = folder / f"Wedding{roll // 15:02d}" / f"Roll{roll:03d}"
        if i % per_folder == 0:
            directory.mkdir(parents=True)
        path = directory / (
            "DSC_0001.JPG" if i % per_folder == 0 else f"IMG_{i:06d}.JPG"
        )
        # An eight-byte JPEG comment makes every original distinct.
        jpeg = first if i < count // 2 else last
        path.write_bytes(
            jpeg[:2] + b"\xff\xfe\x00\x0a" + f"{i:08d}".encode() + jpeg[2:]
        )
        os.utime(path, (1780806645 + i,) * 2)


def manifest(folder):
    return {
        str(p.relative_to(folder)): (native.smoke.digest(p), p.stat().st_mtime_ns)
        for p in folder.rglob("*")
        if p.is_file()
    }


def grid_trial(app, sample, origin, count, check_focus):
    """Match the center of every complete tile. Ignore the partially visible row."""

    def page(start, end):
        result = {"max_temporary": 0}

        # These positions are specific to the 1440 × 940 default window.
        # With End the partial row is above the three complete rows.
        def observe():
            cells = final = 0
            for y in (260, 476, 692) if end else (185, 401, 617):
                pixels = sample((300, y, 760, 1))
                for offset in (40, 268, 496, 724):
                    i = offset * 4
                    delta = pixels[i + 1] - pixels[i + 2]
                    match = delta < -80 if end else delta > 80
                    cells += match
                    final += match and pixels[i] > 110
            elapsed = round((now() - start) / 1e6, 3)
            result["max_temporary"] = max(result["max_temporary"], cells - final)
            for n, name in ((1, "first_ms"), (6, "half_ms"), (12, "all_ms")):
                if cells >= n:
                    result.setdefault(name, elapsed)
            if final == 12:
                result["final_ms"] = elapsed
                return True
            return False

        wait_for(observe, 15, "12 fully refined camera thumbnails", 0.003)
        return result

    results = {"open": page(origin, False)}
    wait_for(
        lambda: (s := app.state())["total"] == count and not s["indexing"],
        60,
        "camera grid",
    )
    for i in range(2):
        for key in ("End", "Home"):
            end = key == "End"
            time.sleep((0.28, 0.307, 0.296, 0.324)[i * 2 + int(end)])
            state = app.state()
            require(not state.get("error"), f"Camera grid error: {state.get('error')}")
            require(
                state["view"] == "grid"
                and state["layout"]["grid_columns"] == 4
                and state["layout"]["grid_row_height"] == 216
                and state["selected_index"] == (0 if end else count - 1),
                "Unexpected grid geometry or starting selection",
            )
            check_focus()
            sent = app.x.key(key, True)
            app.x.key(key, False)
            results[key.lower() + str(i + 1)] = page(sent, end)
            state = app.state()
            bounds = state["catalog_scroll"]["visible_photos"]
            require(
                state["selected_index"] == (count - 1 if end else 0)
                and (bounds[1] == count if end else bounds[0] == 1)
                and not state.get("error"),
                "Wrong photo after grid jump",
            )
    stats = app.client.call("cache_stats")
    require(not stats["errors"], "A thumbnail failed to decode")
    require(
        stats["peak_estimated_bytes"] <= stats["memory_budget_bytes"],
        "Preview memory budget exceeded",
    )
    results["cache"] = {
        k: stats.get(k)
        for k in ("source_reads", "camera_thumbnail_bytes", "camera_thumbnails")
    }
    return results


def trial(binary, env, root, folder, count, warm, passive=False, camera=False):
    x = fixture.window.driver.X(env["DISPLAY"])
    x.x.XCloseDisplay.argtypes = [ct.c_void_p]
    require(
        not any(x.cardinal(w, "_NET_WM_PID") for w in x.children(x.root)),
        "Private display already has app windows",
    )
    tool = native.smoke.xdotool_path(None)
    require(tool and tool.is_file(), "xdotool required")
    tools = env.copy()
    lib = tool.parent.parent / "lib64"
    if lib.is_dir():
        tools["LD_LIBRARY_PATH"] = (
            str(lib) + os.pathsep + env.get("LD_LIBRARY_PATH", "")
        )

    def command(*args):
        return subprocess.check_output(
            [tool, *map(str, args)], env=tools, timeout=10, text=True
        ).strip()

    app = native.Run.__new__(native.Run)

    def visible():
        if not hasattr(app, "process"):
            return None
        pid = app.process.pid
        require(app.process.poll() is None, "App exited before mapping")
        if not x.find_window(pid):
            return None
        try:
            windows = command("search", "--onlyvisible", "--pid", pid).splitlines()
        except subprocess.CalledProcessError:
            return None
        return next(
            (int(w) for w in windows if x.cardinal(int(w), "_NET_WM_PID") == pid), None
        )

    def check_focus():
        require(
            app.process.poll() is None and int(command("getwindowfocus")) == app.window,
            "Lost focus on the owned window",
        )

    def chord(key):
        check_focus()
        x.key("Control_L", True)
        try:
            stamp = x.key(key, True)
            x.key(key, False)
            return stamp
        finally:
            x.key("Control_L", False)

    def launch():
        env["SHADOWROOM_FRAME_TRACE"] = str(
            root / ("relaunch.jsonl" if warm else "open.jsonl")
        )
        app.started = now()
        app.__init__(binary, env, root, 2 if warm else 1, dismiss_guide=not warm)

    try:
        # Watch the window independently. Waiting for the automation client
        # first would impose a lower bound on the warm launch measurement.
        with ThreadPoolExecutor(max_workers=1) as pool:
            ready = pool.submit(launch)
            app.x = x
            app.window = wait_for(visible, 20, "owned visible window", 0.002)
            mapped = now()
            width, height = x.geometry(app.window)
            require(width >= 1420 and height >= 280, "Display too small for probe")
            sample = fixture.window.reader(app)

            def hits():
                # Sparse samples on two scanlines across the first row. The
                # neutral UI and picker must not pass this color threshold.
                lines = [sample((280, y, 1140, 1)) for y in (170, 270)]
                return sum(
                    line[i + 1] - line[i + 2] > 80
                    for line in lines
                    for i in range(0, len(line), 4 * 35)
                )

            origin = app.started
            if not warm:
                ready.result()
                x.focus(app.window)
                x.motion(720, 480)
                time.sleep(0.8)
                require(
                    app.state()["total"] == 0 and hits() <= 8, "Contaminated profile"
                )
                chord("o")
                wait_for(
                    lambda: (p := app.state().get("folder_picker")) and not p["loading"]
                )
                chord("l")
                chord("a")
                command("type", "--clearmodifiers", "--delay", 1, "--", folder)
                wait_for(
                    lambda: (
                        (app.state().get("folder_picker") or {}).get("address")
                        == str(folder)
                    )
                )
                time.sleep(0.18)
                require(hits() <= 8, "Picker resembles a thumbnail")
                origin = chord("Return")
            probes = []
            focus_ms = None

            def painted():
                nonlocal focus_ms
                if (
                    warm
                    and not passive
                    and focus_ms is None
                    and ready.done()
                    and now() - mapped >= 32_000_000
                ):
                    # A bare X server has no manager to focus the app. Allow
                    # two refresh periods for startup and keep sampling from
                    # launch, including any pixels that arrive before focus.
                    ready.result()
                    x.focus(app.window)
                    focus_ms = round((now() - origin) / 1e6, 3)
                n = hits()
                probes.append([round((now() - origin) / 1e6, 3), n])
                return n > 8

            try:
                wait_for(painted, 20, "visible JPEG pixels", 0.002)
            except AssertionError:
                ready.result()
                (root / "failed-probe.json").write_text(
                    json.dumps([app.state(), probes])
                )
                raise
            ready.result()
        grid = None
        if camera:
            x.focus(app.window)
            grid = grid_trial(app, sample, origin, count, check_focus)
        state = wait_for(
            lambda: (
                s
                if (s := app.state())["total"] == count and not s["indexing"]
                else None
            ),
            180,
            "complete catalog",
            0.02,
        )
        require(
            not state.get("error") and state["filtered_count"] == count,
            "Wrong catalog scope",
        )
        app.durable()
        x.focus(app.window)
        chord("q")
        app.finish()
        return {
            "first_ms": probes[-1][0],
            "mapped_ms": round((mapped - app.started) / 1e6, 3),
            "probes_ms_and_hits": probes,
            "focus_ms": focus_ms,
            "grid": grid,
        }
    finally:
        if hasattr(app, "process"):
            app.abort()
        x.x.XCloseDisplay(x.d)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--private-display", required=True)
    parser.add_argument("--count", type=int, default=12000)
    parser.add_argument("--folders", type=int, default=120)
    parser.add_argument(
        "--camera-grid",
        action="store_true",
        help="Use two-tone 20 MP JPEGs for first-page and jump timing",
    )
    parser.add_argument(
        "--embedded",
        action="store_true",
        help="Include distinguishable, valid IFD1 thumbnails in the camera fixture",
    )
    parser.add_argument(
        "--passive-relaunch",
        action="store_true",
        help="Require visible pixels before any external focus or input",
    )
    args = parser.parse_args()
    require(args.private_display.strip(), "Name a dedicated X11 display")
    require(not args.embedded or args.camera_grid, "Use --embedded with --camera-grid")
    if args.camera_grid:
        require(
            args.folders == 1 and 64 <= args.count <= 512 and args.count % 8 == 0,
            "Camera grid needs one folder of 64 to 512 photos in multiples of eight",
        )
    require(
        32 <= args.count < 10**8
        and args.folders > 0
        and args.count % args.folders == 0,
        "Use at least 32 photos split evenly across folders",
    )
    root, binary = args.output.resolve(), args.binary.resolve(strict=True)
    env = fixture.private_environment(root, args.private_display)
    env["SHADOWROOM_FILE_CHOOSER"] = "builtin"
    folder = root / "My Library"
    settings = {
        "auto_discover_drives": False,
        "show_getting_started": False,
        "grouping_mode": "off",
        "view_mode": "grid",
        "memory_budget_mb": 512,
        "cache_budget_mb": 256,
        "ingest_library_root": str(root / "library"),
        "last_open_dir": str(root),
    }
    (root / "config/shadowroom/settings.json").write_text(json.dumps(settings))
    generate(folder, args.count, args.folders, args.camera_grid, args.embedded)
    before = manifest(folder)
    require(len(before) == args.count, "Missing fixture")
    report = {
        "binary_sha256": native.smoke.digest(binary),
        "count": args.count,
        "folders": args.folders,
        "camera_grid": args.camera_grid,
        "embedded": args.embedded,
        "originals_sha256": hashlib.sha256(
            json.dumps(before, sort_keys=True).encode()
        ).hexdigest(),
    }
    for name in ("open_folder", "relaunch"):
        report[name] = trial(
            binary,
            env,
            root,
            folder,
            args.count,
            name == "relaunch",
            args.passive_relaunch,
            args.camera_grid,
        )
        print(name, report[name]["first_ms"], "ms")
    require(manifest(folder) == before, "An original changed")
    (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
