#!/usr/bin/env python3
"""Browse and navigate the native Review, Compare and Survey filmstrips on private X11."""

import argparse
import importlib.util
import json
import os
import subprocess
import tempfile
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "extended", Path(__file__).with_name("native-extended.py")
)
ext = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ext)
s = ext.smoke


def exercise(binary, root):
    tool = s.xdotool_path(None)
    s.require(tool and os.environ.get("DISPLAY"), "Private X11 and xdotool required")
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
    for name in ("home", "tmp", "runtime", "config/shadowroom", "photos"):
        (root / name).mkdir(mode=0o700, parents=True)
    (root / "config/shadowroom/settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "auto_advance": False,
                "grouping_mode": "off",
                "view_mode": "grid",
                "memory_budget_mb": 256,
            }
        )
    )
    count = 32
    photos = root / "photos"
    for i in range(count):
        s.bmp(photos / f"frame-{i:02}.bmp", 160, 96, i)

    def originals():
        return {p: (s.digest(p), p.stat().st_mtime_ns) for p in photos.glob("*.bmp")}

    before = originals()
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        s.require(run.process.poll() is None, "Owned app closed unexpectedly")
        return subprocess.check_output(
            [str(tool), *map(str, args)], text=True, env=tenv, timeout=8
        ).strip()

    def key(value):
        s.require(xd("getwindowfocus") == window, "Private window lost focus")
        xd("key", "--clearmodifiers", "--delay", 50, value)

    def point(strip, cell):
        x = strip["cells"][cell]
        left, top, width, height = strip["bounds"]
        s.require(left <= x < left + width and height > 0, "Cell outside filmstrip")
        xd("mousemove", "--window", window, round(x), round(top + height / 2))
        pointer = dict(
            line.split("=", 1)
            for line in xd("getmouselocation", "--shell").splitlines()
        )
        s.require(pointer["WINDOW"] == window, "Pointer outside owned window")

    def wheel(amount, shift=False):
        if shift:
            xd("keydown", "Shift_L")
        try:
            xd("click", "--repeat", abs(amount), "--delay", 25, 5 if amount > 0 else 4)
        finally:
            if shift:
                xd("keyup", "Shift_L")

    def decisions():
        return {
            p["id"]: (p["rating"], p["flag"], p["label"])
            for p in client.call("library_list")["photos"]
        }

    def idle():
        # Wait through several idle samples so read-ahead kicked off at the
        # next paint is included. The whole synthetic roll fits in memory.
        last = None
        stable = 0

        def settled():
            nonlocal last, stable
            stats = client.call("cache_stats")
            s.require(not stats["errors"], repr(stats["recent_errors"]))
            counts = stats["source_reads"], stats["decoded"]
            if stats["queued"] or stats["active"] or counts != last:
                stable = 0
            else:
                stable += 1
            last = counts
            return counts if stable >= 3 else None

        return s.wait_for(settled, 10, "idle preview workers")

    def check_view(mode):
        client.call("view", {"mode": "grid"})
        s.wait_for(
            lambda: run.state()["filmstrip"] is None, 5, "hidden strip in Catalog"
        )
        client.call("select", {"id": ids[1]})
        if mode == "compare":
            # Put the pin immediately in the way of Next and Previous.
            client.call("pin", {"id": ids[2]})
        client.call("view", {"mode": mode})
        selection = {ids[1], ids[3], ids[5]} if mode == "survey" else set()
        if selection:
            # Select in Survey itself. A selection made in Catalog would
            # restrict the collection and leave too few items to scroll.
            client.call("select", {"ids": [ids[1], ids[3], ids[5]]})

        def current():
            state = run.state()
            s.require(
                state["view"] == mode and state["filtered_count"] == count,
                f"Left {mode} or changed the collection",
            )
            if mode == "compare":
                s.require(state["reference_id"] == ids[2], "Moved Compare pin")
            return state

        def active(position):
            def visible():
                state = current()
                strip = state["filmstrip"]
                if (
                    strip
                    and state["selected_index"] == position
                    and state["selected_id"] == ids[position]
                    and strip["start"] <= position < strip["end"]
                ):
                    return strip
                return None

            return s.wait_for(visible, 5, f"{mode} reveals active frame {position}")

        initial = active(1)
        width = len(initial["cells"])
        last_start = count - width
        s.require(
            initial["start"] == 0 and 3 <= width < last_start, "Need two full windows"
        )
        s.require(set(current()["selection"]) == selection, "Wrong initial selection")
        point(initial, width // 2)

        def browse(start, amount):
            expected = max(0, min(last_start, start + amount))
            wheel(amount)

            def reached():
                state = current()
                s.require(
                    state["selected_index"] == 1
                    and state["selected_id"] == ids[1]
                    and state["focused_id"] == ids[1]
                    and set(state["selection"]) == selection
                    and state["zoom"] == "fit",
                    f"Browsing {mode} changed the active photo, selection or zoom",
                )
                strip = state["filmstrip"]
                if strip and strip["start"] == expected:
                    s.require(
                        strip["end"] == expected + width
                        and len(strip["cells"]) == width
                        and strip["cells"] == sorted(strip["cells"]),
                        f"{mode} inconsistent strip {strip}",
                    )
                    return strip
                return None

            return s.wait_for(
                reached, 5, f"{mode} strip from {start} by {amount} to {expected}"
            )

        browse(0, -1)
        browse(0, 1)
        browse(1, -1)
        # Let every window finish loading once before measuring replay. A
        # rapid initial sweep may correctly skip photos never actually painted.
        idle()
        for start in range(0, last_start, width):
            browse(start, width)
            idle()
        browse(last_start, 1)
        browse(last_start, -last_start - 2)
        warm = idle()
        s.require(warm[1] > 0, "No decoded previews in the private catalog")
        browse(0, last_start)
        replay = idle()
        s.require(
            replay == warm,
            f"{mode} warm replay changed (source reads, decodes) from {warm} to {replay}",
        )

        # The current frame is now offscreen. Both an arrow and a modified
        # detent should bring back exactly the same candidate, skipping the pin.
        candidate = 3 if mode == "compare" else 2
        key("Right")
        active(candidate)
        key("Left")
        active(1)
        selection.clear()
        browse(0, last_start)
        wheel(1, shift=True)
        active(candidate)
        wheel(-1, shift=True)
        active(1)
        wheel(-1, shift=True)
        active(0)
        wheel(-1, shift=True)
        active(0)

        # Click the actual painted cell at the new position, including the
        # last frame, and verify modified scrolling clamps at both ends.
        wheel(1, shift=True)
        active(1)
        strip = browse(0, last_start)
        point(strip, -1)
        xd("click", 1)
        active(count - 1)
        wheel(1, shift=True)
        active(count - 1)
        wheel(-1, shift=True)
        active(count - 2)
        s.require(decisions() == rated, f"{mode} changed photo decisions")
        print(
            f"PASS {mode} browsing, warm replay, click, arrows and Shift+wheel through both ends"
        )

    run = ext.Run.__new__(ext.Run)
    try:
        ext.Run.__init__(run, binary, env, root, 1)
        client = run.client
        window = xd("search", "--onlyvisible", "--pid", run.process.pid).splitlines()[0]
        s.require(xd("getwindowpid", window) == str(run.process.pid), "Wrong window")
        xd("windowfocus", "--sync", window)
        xd("windowsize", "--sync", window, 1600, 1000)
        s.require(run.state()["total"] == 0, "Private catalog required")
        client.call("import", {"path": str(photos)})
        s.wait_for(
            lambda: (state := run.state())["total"] == count and not state["indexing"],
            20,
            "private Catalog",
        )
        ids = [p["id"] for p in client.call("library_list")["photos"]]
        client.call("rate", {"rating": 4, "ids": [ids[1], ids[-1]]})
        client.call("flag", {"flag": "pick", "ids": [ids[2]]})
        run.durable()
        rated = decisions()
        s.require(
            rated[ids[1]][0] == 4 and rated[ids[2]][1] == "Pick",
            "Missing fixture decisions",
        )
        for mode in ("loupe", "compare", "survey"):
            check_view(mode)
        key("ctrl+q")
        run.finish()
        s.require(originals() == before, "Originals changed")
        print(
            "PASS preserved ratings, flags, Compare pin and Survey selection during browsing, Ctrl+Q and original files"
        )
    finally:
        if hasattr(run, "process"):
            run.abort()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=Path("target/release/shadowroom")
    )
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-filmstrip-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
    exercise(args.binary.resolve(), root)


if __name__ == "__main__":
    main()
