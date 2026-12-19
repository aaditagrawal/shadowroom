#!/usr/bin/env python3
"""Time Shift+F2 and live preview edits on a private 1920x1200 X11 display.

Use a fresh output directory for each run. This generates a disposable library
and injects keys on the specified display. It never confirms a rename.
For a shoot with existing suffixes use --selection 1000 --total 5120
--occupied 1024. The file list then includes taken.bmp through taken-1023.bmp.
"""

import argparse
import ctypes as ct
import hashlib
import importlib.util
import json
import os
import time
from pathlib import Path


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


bench = load("native-benchmark")
window = load("native-window-latency")
require = bench.smoke.require
wait_for = window.driver.wait_for
SELECTION = 2048
TOTAL = 100_000


def fixtures(root, selection, total, occupied):
    shoot = root / "originals/Shoot"
    shoot.mkdir(parents=True)
    seeds = [root / f"seed-{i}.bmp" for i in range(2)]
    for i, seed in enumerate(seeds):
        bench.smoke.bmp(seed, 16, 16, i)
    data = bytearray(seeds[0].read_bytes())
    start = int.from_bytes(data[10:14], "little")
    for i in range(selection + occupied):
        if i < selection:
            path = shoot / f"IMG_{i:06}.bmp"
        else:
            path = shoot / ("taken.bmp" if i == selection else f"taken-{i - selection}.bmp")
        data[start : start + 3] = (i // 2).to_bytes(3, "little")
        path.write_bytes(data)
        timestamp = 1_700_000_000_000_000_000 + i * 1_000_000
        os.utime(path, ns=(timestamp, timestamp))
    # Two seeds keep each inode below the ext4 hard link limit.
    for i in range(selection + occupied, total):
        folder = shoot.parent / f"other-{i // 500:04}"
        if i == selection + occupied or i % 500 == 0:
            folder.mkdir()
        os.link(seeds[i % 2], folder / f"IMG_{i:06}.bmp")
    return shoot


def measure(app, count, selection, batch_ids, check_paging):
    x = app.x
    sample = window.reader(app)
    x.x.XGetInputFocus.argtypes = [ct.c_void_p, ct.POINTER(ct.c_ulong), ct.POINTER(ct.c_int)]

    def tap(key, modifier=None):
        focus = ct.c_ulong()
        x.x.XGetInputFocus(x.d, ct.byref(focus), ct.byref(ct.c_int()))
        require(focus.value == app.window and app.process.poll() is None, "Private window lost focus")
        if modifier:
            x.key(modifier, True)
        sent = x.key(key, True)
        x.key(key, False)
        if modifier:
            x.key(modifier, False)
        return sent

    def ready():
        # Enabled primary button in Shadowroom Dark, after the opening fade.
        return sample((968, 650, 4, 248)).count(bytes([213, 155, 91])) > 60

    def names():
        # First two destination names, away from the blinking input caret.
        return sample((726, 585, 164, 47))

    def elapsed(sent, finished):
        wait_for(finished, 60 if batch_ids else 10, "completed rename preview", 0.002)
        return round((time.monotonic_ns() - sent) / 1e6, 3)

    def live_edits():
        # Warm both plans. Each timed edit must show the expected pixels
        # and enable Rename, so a stale or partial repaint cannot pass.
        time.sleep(0.3)
        original = names()
        tap("x")
        wait_for(lambda: ready() and names() != original, 10, "template plus x")
        added = names()
        tap("BackSpace")
        wait_for(lambda: ready() and names() == original, 60 if batch_ids else 10, "original template")
        targets = [("x", added), ("BackSpace", original)]
        result["preview_sha256"] = {k: hashlib.sha256(v).hexdigest() for k, v in targets}
        edits = []
        for j in range(count):
            for key, target in targets:
                time.sleep(0.185 + 0.017 * (j % 4))
                require(ready() and names() != target, "Previous edit did not settle")
                edits.append(elapsed(tap(key), lambda target=target: names() == target and ready()))
        result["edit_ms"] = edits
        if batch_ids:
            result["free_prefix_ms"] = edits[::2]
            result["occupied_prefix_ms"] = edits[1::2]
        if check_paging:
            # Read the exact painted rows, independent of focus and caret.
            tap("Page_Down")
            wait_for(lambda: ready() and names() != original, 3, "second preview page")
            second = names()
            tap("End", "Alt_L")
            wait_for(lambda: ready() and names() not in (original, second), 3, "last preview page")
            last = names()
            tap("Page_Up")
            wait_for(lambda: ready() and names() not in (original, last), 3, "previous preview page")
            tap("Home", "Alt_L")
            wait_for(lambda: ready() and names() == original, 3, "first preview page")
            result["paging"] = "passed"

    result = {}
    for label, size in (("one", 1), ("batch", selection)):
        if label == "batch":
            if batch_ids:
                app.client.call("select", {"ids": batch_ids})
                require(set(app.state()["selection"]) == set(batch_ids), "Occupied names selected")
            else:
                app.client.call("command", {"name": "select_all"})
            time.sleep(0.4)
        require(len(app.state()["selection"]) == size, "Unexpected selection")
        x.focus(app.window)
        samples = []
        for i in range(count + 1):
            require(not ready(), "Rename dialog already visible")
            opened = elapsed(tap("F2", "Shift_L"), ready)
            if i:
                samples.append(opened)
            elif label == "batch":
                live_edits()
            tap("Escape")
            wait_for(lambda: not ready(), 3, "dialog dismissed", 0.004)
            time.sleep((0.332, 0.381, 0.328, 0.473, 0.427, 0.365, 0.404)[i % 7])
        result[label + "_ms"] = samples
    tap("q", "Control_L")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--private-display", required=True, help="Dedicated X11 display for XTEST")
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--selection", type=int, default=SELECTION)
    parser.add_argument("--total", type=int, default=TOTAL)
    parser.add_argument("--occupied", type=int, default=0)
    parser.add_argument("--check-paging", action="store_true", help="Exercise keyboard paging in a long preview")
    args = parser.parse_args()
    require(not args.check_paging or args.selection >= 100, "Paging test requires at least 100 photos")
    require(
        2 <= args.selection and 0 <= args.occupied
        and args.selection + args.occupied <= args.total <= TOTAL
        and (not args.occupied or args.selection <= 1000),
        "Need at least 2 selected, enough total photos, and at most 1000 IDs for occupied tests",
    )
    run_private(args, lambda app, ids: measure(app, args.samples, args.selection, ids, args.check_paging))


def private_environment(root, display):
    """Use a fresh profile, an explicit X11 display and no session portal."""
    root.mkdir(mode=0o700, parents=True)
    env = os.environ.copy()
    for key in ("WAYLAND_DISPLAY", "WAYLAND_SOCKET"):
        env.pop(key, None)
    env.setdefault("XAUTHORITY", str(Path.home() / ".Xauthority"))
    for key in ("config", "data", "cache", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    for subdir in ("home", "config/shadowroom", "runtime"):
        (root / subdir).mkdir(mode=0o700, parents=True)
    env.update(
        HOME=str(root / "home"),
        DISPLAY=display,
        TZ="UTC",
        XDG_RUNTIME_DIR=str(root / "runtime"),
        DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent",
        GPUI_X11_SCALE_FACTOR="1",
        SHADOWROOM_REDUCE_MOTION="0",
    )
    return env


def run_private(args, probe):
    """Open the generated shoot on an isolated display, run a probe and save its result."""
    binary, root = args.binary.resolve(), args.output.resolve()
    require(
        os.access(binary, os.X_OK) and binary.is_file() and args.samples > 0,
        "Need an executable and a positive sample count",
    )
    env = private_environment(root, args.private_display)
    settings = {
        "auto_discover_drives": False,
        "auto_advance": False,
        "show_getting_started": False,
        "grouping_mode": "off",
        "view_mode": "grid",
        "theme_mode": "manual",
        "theme": "Shadowroom Dark",
        "ingest_file_template": "taken" if args.occupied else "{date}",
        "ingest_library_root": str(root / "library"),
        "cache_budget_mb": 128,
    }
    (root / "config/shadowroom/settings.json").write_text(json.dumps(settings))
    shoot = fixtures(root, args.selection, args.total, args.occupied)
    app = bench.BenchmarkRun.__new__(bench.BenchmarkRun)
    try:
        app.__init__(binary, env, root)
        app.x = window.driver.X(args.private_display)
        app.window = wait_for(lambda: app.x.find_window(app.process.pid), 10, "owned window")
        app.x.place(app.window, (1440, 900))
        app.x.motion(1250, 830)
        app.client.call("import", {"path": str(shoot.parent)})
        wait_for(lambda: (s := app.state())["total"] == args.total and not s["indexing"], 135, "catalog", 0.1)
        app.client.call("filter", {"filter": "all", "folder": f"folder-tree:{shoot}", "min_rating": 0})
        wait_for(lambda: app.state()["filtered_count"] == args.selection + args.occupied, 5, "shoot")
        batch_ids = None
        if args.occupied:
            first = app.client.call("library_list", {"limit": args.selection})["photos"]
            require(
                len(first) == args.selection and all(p["filename"].startswith("IMG_") for p in first),
                "Unexpected name or order in the selection",
            )
            batch_ids = [p["id"] for p in first]
        app.client.call("select", {"index": 0})
        time.sleep(0.5)
        result = probe(app, batch_ids)
        result.update(selection=args.selection, occupied=args.occupied, total=args.total)
        app.finish()
    except BaseException:
        if hasattr(app, "process"):
            app.abort()
        raise
    result["binary_sha256"] = bench.smoke.digest(binary)
    (root / "report.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
