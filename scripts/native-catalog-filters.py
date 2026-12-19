#!/usr/bin/env python3
"""Exercise real Catalog sidebar keys and scrolling with an isolated synthetic shoot."""

import argparse
import importlib.util
import json
import math
import os
import sqlite3
import struct
import subprocess
import tempfile
import time
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "extended", Path(__file__).with_name("native-extended.py")
)
ext = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ext)
s = ext.smoke


def jpeg(pixels, model):
    if not model:
        return pixels
    value = model.encode("ascii") + b"\0"
    # One little-endian TIFF IFD entry for EXIF Model, then the string.
    tiff = b"II*\0" + struct.pack("<IHHHIII", 8, 1, 272, 2, len(value), 26, 0) + value
    exif = b"Exif\0\0" + tiff
    return (
        pixels[:2] + b"\xff\xe1" + struct.pack(">H", len(exif) + 2) + exif + pixels[2:]
    )


def seed_eye_cache(root, files):
    """Simulate cached detector results. No real faces or photos are involved."""
    path = root / "cache/shadowroom/eyes.sqlite3"
    path.parent.mkdir(parents=True)
    with sqlite3.connect(path) as db:
        db.executescript("""
            CREATE TABLE eye_reports(content_hash TEXT PRIMARY KEY, version INTEGER, report TEXT);
            CREATE TABLE eye_sources(path TEXT PRIMARY KEY, fingerprint TEXT, content_hash TEXT);
        """)
        for kind, ear in [("blink", 0.1), ("open", 0.3)]:
            face = {
                "bbox": [0.1, 0.1, 0.5, 0.5],
                "detection": 1,
                "presence": 1,
                "ear": [ear, ear],
                "yaw": 0,
                "eye_distance": 60,
            }
            # Interleave ignored faces to catch mismatches between row
            # numbers and the original detector output.
            faces = [
                dict(face, bbox=[0.25, 0.13, 0.11, 0.15], eye_distance=8),
                dict(face, bbox=[0.08, 0.25, 0.21, 0.25]),
                dict(face, bbox=[0.44, 0.13, 0.09, 0.15], eye_distance=10),
                dict(face, bbox=[0.64, 0.42, 0.14, 0.28], ear=[0.32, 0.32]),
            ]
            report = {"version": 1, "width": 160, "height": 100, "faces": faces}
            db.execute(
                "INSERT INTO eye_reports VALUES (?,1,?)", (kind, json.dumps(report))
            )
        for i, photo in enumerate(files):
            st = photo.stat()
            ctime, ns = divmod(st.st_ctime_ns, 1_000_000_000)
            stamp = (
                f"v1:{st.st_size}:{st.st_mtime_ns}:{st.st_dev}:{st.st_ino}:{ctime}:{ns}"
            )
            db.execute(
                "INSERT INTO eye_sources VALUES (?,?,?)",
                (str(photo), stamp, "blink" if i % 5 == 0 else "open"),
            )


def check_outlines(root, capture, move):
    # Two horizontal lines through the fitted gradient. Only the two
    # vertical edges of the hovered box should change, never the interior.
    def pixels(name, y):
        data = subprocess.check_output(
            [
                "magick",
                root / f"{name}.png",
                "-crop",
                f"1000x1+270+{y}",
                "-depth",
                "8",
                "rgb:-",
            ]
        )
        s.require(len(data) == 3000, "Unexpected Review screenshot size")
        return [data[i : i + 3] for i in range(0, len(data), 3)]

    # Input and screen presentation use separate queues. A loaded software
    # renderer may still be presenting the previous row after capture's delay.
    rows = [(350, "face-1", (324, 546)), (520, "face-2", (916, 1064))]

    def gradient():
        capture("review")
        lines = {y: pixels("review", y) for y, _, _ in rows}
        if (
            all(len(set(line)) == 1 for line in lines.values())
            and lines[350] != lines[520]
        ):
            return lines

    before = s.wait_for(gradient, 5, "fitted Review gradient")

    def matches(name):
        capture(name)
        for y, active, edges in rows:
            line = pixels(name, y)
            changed = [i + 270 for i, p in enumerate(line) if p != before[y][i]]
            if name == active:
                if not (
                    all(any(abs(x - edge) <= 5 for x in changed) for edge in edges)
                    and all(min(abs(x - edge) for edge in edges) <= 5 for x in changed)
                ):
                    return False
            elif changed:
                return False
        return True

    for name, x, y in [
        ("face-1", 1350, 550),
        ("face-2", 1350, 574),
        ("face-exit", 1200, 550),
    ]:
        move(x, y)
        s.wait_for(lambda name=name: matches(name), 5, f"correct outline on {name}")


def exercise(binary, root):
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.update(
        HOME=str(root / "home"),
        TMPDIR=str(root / "tmp"),
        XDG_RUNTIME_DIR=str(root / "runtime"),
        DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent",
        GPUI_X11_SCALE_FACTOR="1",
    )
    for key in ("config", "cache", "data", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    for name in ("home", "tmp", "runtime", "data", "config/shadowroom"):
        (root / name).mkdir(mode=0o700, parents=True)
    (root / "config/shadowroom/settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "auto_advance": False,
                "show_getting_started": False,
                "grouping_mode": "off",
                "eyes_require_better_frame": False,
                "view_mode": "grid",
                "trash_mode": "in_app",
            }
        )
    )
    source = root / "photos"
    album, outside = source / "Shoot", source / "Shoot-backup"
    nested = album / "Day 2"
    for folder in (nested, outside):
        folder.mkdir(parents=True)
    data = subprocess.check_output(
        ["magick", "-size", "160x100", "gradient:#225252-#eeeabb", "jpeg:-"]
    )
    models = ["Atlas 5", "Boreal X", ""]
    variants = [jpeg(data, name) for name in models]
    files = []
    for index in range(910):
        parent = album if index < 898 else nested if index < 905 else outside
        path = parent / f"frame-{index:04}.jpg"
        path.write_bytes(variants[index % 3])
        files.append(path)
    seed_eye_cache(root, files)
    originals = {p: (s.digest(p), p.stat().st_mtime_ns) for p in files}
    tool = s.xdotool_path(None)
    s.require(tool and env.get("DISPLAY"), "Private X11 and xdotool required")
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], env=tenv, text=True, timeout=10
        ).strip()

    def key(*keys):
        xd("key", "--clearmodifiers", "--delay", 48, *keys)

    def capture(name):
        time.sleep(0.25)
        subprocess.run(
            ["magick", "import", "-window", window, str(root / f"{name}.png")],
            env=env,
            check=True,
            timeout=12,
        )

    def row(target):
        for _ in range(4):
            pane = run.state()["pane"]
            if pane["focused"] == "library" and pane["ring"]:
                break
            key("shift+F6")
            # The first F6 can show the focus ring without changing panes.
            s.wait_for(lambda pane=pane: run.state()["pane"] != pane, 5, "pane focus")
        key("Home")

        # Input and workspace_state arrive on different queues. Wait for the
        # cursor before sending another Down, or we can skip the target row.
        def cursor():
            return run.state()["pane"]["library_cursor"]

        s.wait_for(lambda: cursor() == f"folder-row:{source}", 5, "first folder")
        for _ in range(25):
            prior = cursor()
            if prior == target:
                key("Return")
                return
            key("Down")
            s.wait_for(lambda prior=prior: cursor() != prior, 5, f"row after {prior}")
        raise AssertionError(
            f"Could not reach {target} from Library, {run.state()['pane']}"
        )

    def visible(expected):
        s.wait_for(
            lambda: (
                (state := run.state())["folder"] == scope
                and state["filtered_count"] == expected
            ),
            5,
            f"{expected} frames in {scope}",
        )

    def flags():
        photos = c.call("library_list", {"scope": "all", "limit": 1000})["photos"]
        s.require(len(photos) == len(files), "Incomplete fixture")
        return {p["filename"]: p["flag"] for p in photos}

    run = ext.Run.__new__(ext.Run)
    try:
        ext.Run.__init__(run, binary, env, root, 1)
        c = run.client
        s.require(run.state()["total"] == 0, "Private catalog required")
        c.call("import", {"path": str(source)})
        s.wait_for(
            lambda: (
                (state := run.state())["total"] == len(files) and not state["indexing"]
            ),
            30,
            "generated catalog",
        )
        window = xd("search", "--onlyvisible", "--pid", run.process.pid).splitlines()[0]
        s.require(
            xd("getwindowpid", window) == str(run.process.pid), "Wrong X11 window"
        )
        xd("windowsize", "--sync", window, 1600, 1000)
        xd("windowfocus", "--sync", window)
        scope = f"folder-tree:{album}"
        c.call("filter", {"filter": "all", "folder": scope, "min_rating": 0})
        visible(905)
        photos = c.call("library_list", {"limit": 20})["photos"]
        picked = [
            next(p["id"] for p in photos if p["camera"] == model)
            for model in models[:2]
        ]
        c.call("flag", {"ids": picked, "flag": "pick"})
        run.durable()
        initial = flags()
        row("collection-1")
        visible(2)
        row("collection-0")
        visible(905)
        row("collection-2")
        visible(903)
        row("collection-0")
        visible(905)
        print("PASS Picks and Unreviewed return to the same folder and its descendants")
        row("smart-cameras")
        s.wait_for(lambda: run.state()["camera_choices"], 5, "camera choices")
        # No burst groups in this fixture. Camera must immediately follow
        # the star filter, including when navigating with the keyboard.
        key("Up")
        s.wait_for(
            lambda: run.state()["pane"]["library_cursor"] == "smart-rated",
            5,
            "no badge control in Smart filters",
        )
        s.require(
            run.state()["camera_choices"]
            == [["Atlas 5", 302], ["Boreal X", 302], ["", 301]],
            f"Wrong scoped EXIF counts {run.state()['camera_choices']}",
        )
        row("smart-camera-0")
        visible(302)
        row("collection-1")
        visible(1)
        s.require(run.state()["selected_id"] == picked[0], "Wrong camera in Picks")
        row("smart-camera-2")
        visible(0)
        capture("missing-camera")
        row("smart-camera-2")
        visible(2)
        row("collection-0")
        visible(905)
        print("PASS EXIF models, unknown camera, scoped counts, stacking and clearing")
        first = c.call("library_list", {"limit": 1})["photos"][0]["id"]
        c.call("select", {"id": first})
        key("Escape")
        key(*["shift+Right"] * 10)
        s.wait_for(lambda: len(run.state()["selection"]) == 11, 5, "11 selected")
        capture("batch")
        expected = initial.copy()
        for i in (5, 10):
            expected[files[i].name] = "Reject"
        # Hold one cache miss while navigating away. No partial edits may
        # appear, and changing selection must never retarget the operation.
        with sqlite3.connect(root / "cache/shadowroom/eyes.sqlite3") as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("DELETE FROM eye_sources WHERE path=?", (str(files[2]),))
            db.commit()
            db.execute("BEGIN IMMEDIATE")
            xd("mousemove", "--window", window, 1420, 499)
            xd("click", 1)
            s.wait_for(lambda: run.state()["eyes"]["scanning"], 2, "start batch")
            key("Right")
            s.wait_for(lambda: len(run.state()["selection"]) == 1, 2, "move away")
            s.require(flags() == initial, "Partial batch changed decisions")
        s.wait_for(lambda: flags() == expected, 12, "original batch only")
        s.require(run.state()["eyes"]["checked"] == 11, "Checked outside selection")
        run.durable()
        key("ctrl+z")
        s.wait_for(lambda: flags() == initial, 8, "undo entire batch")
        print(
            "PASS Catalog batch stays scoped during a scan, protects picks and undoes once"
        )

        c.call("select", {"id": first})
        key(*["shift+Right"] * 10)
        s.wait_for(lambda: len(run.state()["selection"]) == 11, 5, "reselect batch")
        key("Return")
        s.wait_for(lambda: run.state()["view"] == "loupe", 5, "Review selection")
        visible(11)
        key("i")
        s.wait_for(
            lambda: not run.state()["layout"]["inspector_visible"], 5, "hide panel"
        )
        key("ctrl+k")
        s.wait_for(lambda: run.state()["overlays"]["palette"], 5, "batch command")
        xd(
            "type",
            "--clearmodifiers",
            "--delay",
            18,
            "auto-reject closed eyes in selection",
        )
        key("Return")
        s.wait_for(lambda: flags() == expected, 8, "Review batch only")
        key("ctrl+z")
        s.wait_for(lambda: flags() == initial, 8, "undo Review batch")
        key("i", "g")
        s.wait_for(lambda: run.state()["view"] == "grid", 5, "Catalog")
        visible(905)
        c.call("select", {"id": first})
        print("PASS Review selection uses the cached batch with the inspector closed")
        capture("before-badges")

        def toggle_badges():
            xd("mousemove", "--window", window, 1410, 523)
            xd("click", 1)

        toggle_badges()
        s.wait_for(
            lambda: run.state()["eyes"]["checked"] == 905, 18, "cached eye reports"
        )
        visible(905)
        state = run.state()
        s.require(
            state["selected_id"] == first
            and state["eyes"]["closed"] == 181
            and state["eyes"]["selected_badge"],
            f"Badge or selection mismatch {state['eyes']}",
        )
        capture("badges")
        toggle_badges()
        visible(905)
        s.wait_for(lambda: not run.state()["eyes"]["badges"], 5, "hidden badges")
        s.require(run.state()["eyes"]["closed"] == 181, "Toggle lost blink results")
        key("i")
        s.wait_for(
            lambda: not run.state()["layout"]["inspector_visible"], 5, "hide inspector"
        )
        key("ctrl+k")
        s.wait_for(lambda: run.state()["overlays"]["palette"], 5, "command palette")
        xd("type", "--clearmodifiers", "--delay", 18, "toggle closed-eye badges")
        key("Return")
        s.wait_for(lambda: run.state()["eyes"]["selected_badge"], 5, "cached badge")
        s.require(
            not run.state()["layout"]["inspector_visible"], "Palette opened inspector"
        )
        key("i")
        s.wait_for(
            lambda: run.state()["layout"]["inspector_visible"], 5, "show inspector"
        )
        print(
            "PASS Culling > Eyes and command palette toggle badges independently of filters"
        )
        print(
            "PASS 181 simulated blink badges preserve all 905 frames and the selected photo"
        )
        s.require(flags() == initial, "Checking eyes changed decisions")
        row("smart-camera-0")
        visible(302)
        key("Escape")
        s.require(run.state()["eyes"]["closed"] == 61, "Wrong camera blink count")
        # Explicitly reject blinks only in this camera and folder. The first
        # frame is a pick and must survive even with the Always preference.
        expected = initial.copy()
        for i, photo in enumerate(files[:905]):
            if i % 3 == 0 and i % 5 == 0 and initial[photo.name] == "None":
                expected[photo.name] = "Reject"
        xd("mousemove", "--window", window, 1449, 641)
        xd("click", 1)
        s.wait_for(lambda: flags() == expected, 8, "camera-scoped blink rejections")
        run.durable()
        key("ctrl+z")
        s.wait_for(lambda: flags() == initial, 8, "undo blink rejections")
        run.durable()
        visible(302)
        row("collection-0")
        visible(905)
        key("Escape")
        c.call("select", {"id": first})
        print(
            "PASS explicit auto-reject respects picks, folder and camera and undoes in one step"
        )
        state = run.state()
        s.require(
            state["catalog_scroll"]["visible_photos"][0] == 1,
            "Expected first visible row",
        )
        xd("mousemove", "--window", window, 840, 500)
        xd("click", "--repeat", 12, "--delay", 22, 5)
        s.wait_for(
            lambda: run.state()["catalog_scroll"]["visible_photos"][0] > 1,
            5,
            "wheel scroll",
        )
        state = run.state()
        scroll = state["catalog_scroll"]
        height = state["layout"]["grid_row_height"]
        a = math.floor(-scroll["offset"] / height)
        b = math.ceil((-scroll["offset"] + state["layout"]["photo_height"]) / height)
        s.require(
            scroll["visible_photos"]
            == [a * scroll["columns"] + 1, min(905, b * scroll["columns"])]
            and state["selected_id"] == first,
            f"Scroll changed selection or misreported range {scroll}",
        )
        capture("scroll")
        x = 1600 - state["layout"]["inspector_width"] - 7
        xd("mousemove", "--window", window, int(x), 93)
        xd("mousedown", 1)
        for y in range(100, 941, 70):
            xd("mousemove", "--window", window, int(x), y)
            time.sleep(0.03)
        xd("mouseup", 1)
        s.wait_for(
            lambda: run.state()["catalog_scroll"]["visible_photos"][1] == 905,
            5,
            "last row",
        )
        s.require(
            run.state()["selected_id"] == first,
            "Dragging the scrollbar moved selection",
        )
        capture("last")
        # Click the playhead for the still-selected first photo. This should
        # bring it back into view even though the selection does not change.
        xd(
            "mousemove",
            "--window",
            window,
            int(state["layout"]["sidebar_width"]) + 17,
            962,
        )
        xd("click", 1)
        s.wait_for(
            lambda: run.state()["catalog_scroll"]["visible_photos"][0] == 1,
            5,
            "playhead jump",
        )
        s.require(
            run.state()["selected_id"] == first, "Playhead did not keep the first photo"
        )
        print(
            "PASS wheel and scrollbar follow visible rows through the final partial row"
        )
        key("Return")
        s.wait_for(lambda: run.state()["view"] == "loupe", 5, "Review")
        check_outlines(
            root, capture, lambda x, y: xd("mousemove", "--window", window, x, y)
        )
        s.require(flags() == initial, "Hover changed decisions")
        print(
            "PASS Face outlines skip ignored detections, switch rows and clear on exit"
        )
        key("ctrl+q")
        run.finish()
        s.require(
            all(
                (s.digest(p), p.stat().st_mtime_ns) == prior
                for p, prior in originals.items()
            ),
            "Original JPEG changed",
        )
        print("PASS Review, Ctrl+Q and untouched originals")
    finally:
        if hasattr(run, "process") and run.process.poll() is None:
            run.abort()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/shadowroom")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-catalog-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True, exist_ok=False)
    exercise(Path(args.binary).resolve(), root)
