#!/usr/bin/env python3
"""Check Import highlights, inclusion checkboxes and the resulting plan on private X11."""

import argparse
import importlib.util
import json
import os
import shutil
import sqlite3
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
    card, library, config = root / "card", root / "library", root / "config/shadowroom"
    for folder in (
        card,
        library,
        config,
        root / "home",
        root / "tmp",
        root / "runtime",
    ):
        folder.mkdir(mode=0o700, parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "grouping_mode": "off",
                "ingest_library_root": str(library),
                "ingest_folder_template": "",
                "ingest_file_template": "{original}",
                "ingest_include_videos": True,
            }
        )
    )

    # Capture order differs from filename order. Photos filters out the
    # clip at position 2 while keeping its check for All media.
    video = 2
    ordered = []
    for position, number in enumerate((4, 7, 2, 0, 8, 3, 1, 6, 5)):
        if position == video:
            path = card / f"shot-{number}.MOV"
            path.write_bytes(b"Video placeholder for the media filter")
        else:
            path = card / f"shot-{number}.bmp"
            s.bmp(path, 120, 90, number)
        when = 1780806645 + position
        os.utime(path, (when, when))
        ordered.append(path)

    def originals():
        return {p.name: (s.digest(p), p.stat().st_mtime_ns) for p in card.iterdir()}

    before = originals()
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], text=True, env=tenv, timeout=8
        ).strip()

    def key(*keys):
        s.require(xd("getwindowfocus") == window, "Private window lost focus")
        xd("key", "--clearmodifiers", "--delay", 50, *keys)

    def click(x, y, modifier=None):
        xd("mousemove", "--window", window, x, y)
        if modifier:
            xd("keydown", modifier)
        try:
            xd("click", 1)
        finally:
            if modifier:
                xd("keyup", modifier)

    def tile(position, modifier=None, checkbox=False):
        # The 1280×880 profile has two columns, with three full rows visible.
        row, column = divmod(position, 2)
        x, y = (449, 276) if checkbox else (555, 207)
        click(x + 262 * column, y + 184 * row, modifier)

    def page():
        return run.state()["layout"].get("import")

    def capture(name):
        if magick := shutil.which("magick"):
            subprocess.run(
                [magick, "import", "-window", window, str(root / f"{name}.png")],
                check=True,
                timeout=8,
                env=env,
            )

    def expect(action, highlighted, focus=None, unchecked=(), photos=False):
        """Use positions in the original timeline, even when a filter hides a tile."""
        marked = {ids[i] for i in highlighted}
        checked = set(ids) - {ids[i] for i in unchecked}
        visible = set(ids) - ({ids[video]} if photos else set())
        expected = {
            "highlighted": marked,
            "checked": checked,
            "media": "photos" if photos else "all",
            "shown": len(visible),
            "session_checks": len(visible & checked),
            "day_checks": len(visible & checked),
            "preview": None,
        }
        if focus is not None:
            expected["focus"] = ids[focus]
        actual = {}

        def matches():
            p = page()
            actual.update(
                highlighted=set(p["highlighted_ids"]),
                checked=set(p["selected_ids"]),
                media=p["media"],
                shown=p["shown"],
                session_checks=sum(g["selected"] for g in p["time_groups"]),
                day_checks=sum(d["selected"] for d in p["time_days"]),
                preview=p["preview"],
            )
            if "focus" in expected:
                actual["focus"] = p["focused_id"]
            return actual == expected

        try:
            s.wait_for(matches, 5, action)
        except AssertionError as error:
            raise AssertionError(
                f"{action} with IDs {ids} expected {expected}, got {actual}"
            ) from error

    def plan(positions):
        included = [ids[i] for i in positions]
        clips = int(ids[video] in included)
        s.wait_for(
            lambda: (
                (p := run.client.call("ingest_status")["plan"])
                and p["ready"]
                and p["options"]["selected_ids"] == included
                and p["photos"] == len(included) - clips
                and p["videos"] == clips
            ),
            10,
            f"import plan for exactly {included}",
        )

    run = ext.Run.__new__(ext.Run)
    try:
        ext.Run.__init__(run, binary, env, root, 1)
        window = xd("search", "--onlyvisible", "--pid", run.process.pid).splitlines()[0]
        s.require(xd("getwindowpid", window) == str(run.process.pid), "Wrong window")
        xd("windowfocus", "--sync", window)
        xd("windowsize", "--sync", window, 1280, 880)
        s.require(run.state()["total"] == 0, "Private catalog required")
        run.client.call("ingest_scan", {"path": str(card)})
        s.wait_for(
            lambda: (
                (p := page())
                and p["shown"] == len(ordered)
                and p["columns"] == 2
                and p["time_days"]
                and p["visible_rows"]
            ),
            15,
            "two-column mixed scan",
        )
        items = run.client.call("ingest_status")["items"]
        s.require(
            [Path(i["path"]) for i in items] == ordered, "Unexpected timeline order"
        )
        ids = [i["id"] for i in items]
        plan(range(9))

        tile(1)
        expect("plain click", [1], 1)
        tile(4, "Shift_L")
        expect("Shift-click across rows", range(1, 5), 4)
        capture("highlighted")
        key("shift+Right")
        expect("extend right", range(1, 6), 5)
        key("shift+Up")
        expect("shrink up", range(1, 4), 3)
        key("shift+Left")
        expect("shrink left", [1, 2], 2)
        key("shift+Down")
        expect("extend down", range(1, 5), 4)
        key("space")
        expect("uncheck range", range(1, 5), 4, range(1, 5))
        plan([0, 5, 6, 7, 8])
        capture("unchecked")
        key("space")
        expect("recheck range", range(1, 5), 4)
        key("Escape")
        expect("Escape collapses the range but keeps focus", [4], 4)
        key("shift+Up")
        expect("re-anchor after Escape", [2, 3, 4], 2)
        print(
            "PASS Shift highlights across rows, Space changes those checks and Escape collapses"
        )

        tile(0, checkbox=True)
        expect("outside checkbox", [0], 0, [0])
        tile(3, "Shift_L")
        expect("extend from unchecked anchor", range(4), 3, [0])
        key("space")
        expect("check mixed range", range(4), 3)
        tile(1, checkbox=True)
        expect("inside checkbox", range(4), 3, range(4))
        key("space")
        expect("restore checkbox range", range(4), 3)
        tile(4, "Control_L")
        expect("Ctrl-click single check", [4], 4, [4])
        tile(1, "Shift_L", checkbox=True)
        expect("apply unchecked anchor backwards", range(1, 5), 1, range(1, 5))
        tile(3, "Shift_L", checkbox=True)
        expect("shorten checkbox range", [3, 4], 3, [3, 4])
        key("space")
        expect("restore reverse range", [3, 4], 3)
        print(
            "PASS mixed checks, inside and outside checkboxes, Ctrl-click and Shift-checkbox"
        )

        key("Left")
        expect("plain arrow collapses the range", [2], 2)
        key("shift+Down")
        expect("new anchor", [2, 3, 4], 4)
        click(481, 111)  # Photos
        expect("retain visible focus", [4], 4, photos=True)
        key("Home", "shift+Down")
        expect("skip hidden clip", [0, 1, 3], 3, photos=True)
        key("space")
        expect("uncheck visible range only", [0, 1, 3], 3, [0, 1, 3], photos=True)
        plan(range(4, 9))
        click(400, 111)  # All media
        expect("retain hidden check", [3], 3, [0, 1, 3])
        plan([2, 4, 5, 6, 7, 8])
        key("Left")
        expect("focus clip", [2], 2, [0, 1, 3])
        click(481, 111)
        expect("clear hidden focus", [], unchecked=[0, 1, 3], photos=True)
        key("Home", "shift+End")
        all_photos = [0, 1, 3, 4, 5, 6, 7, 8]
        expect("extend past viewport", all_photos, 8, [0, 1, 3], photos=True)
        key("space")
        expect("check full photo range", all_photos, 8, photos=True)
        plan(all_photos)
        print(
            "PASS filters keep hidden checks and the plan matches visible checked items"
        )

        # Exercise a job large enough to need its own scrolling error list.
        # Seed only this test's private catalog, without copying any media.
        with sqlite3.connect(root / "data/shadowroom/catalog.sqlite3") as db:
            db.executemany(
                """INSERT INTO ingest_jobs
                   (id, started, finished, source, options, counts, errors, verification)
                   VALUES (?, ?, ?, ?, '{}', '{}', ?, ?)""",
                [
                    (
                        f"job-{n}",
                        1000 - n,
                        1001 - n,
                        f"/card-{n}",
                        json.dumps([f"IMG_{i:04}.JPG failed" for i in range(2500)])
                        if n == 0
                        else "[]",
                        "failed" if n == 0 else "completed",
                    )
                    for n in range(200)
                ],
            )
        click(1216, 66)  # History
        s.wait_for(
            lambda: page()["history"] and page()["history_rows"] == 100, 10, "History"
        )
        click(313, 114)
        s.wait_for(
            lambda: page()["history_expanded"] == {"job-0": 0}, 5, "expanded History"
        )
        xd("mousemove", "--window", window, 330, 225)
        xd("click", 5)
        s.wait_for(
            lambda: page()["history_expanded"]["job-0"] > 0, 5, "scrolled error list"
        )
        s.require(page()["history_top"] == 0, "Scrolling errors also moved History")
        capture("expanded-history")
        click(313, 114)
        s.wait_for(lambda: not page()["history_expanded"], 5, "collapsed History")
        key("End")
        s.wait_for(lambda: 75 < page()["history_top"] < 100, 5, "History end")
        last_page = page()["history_top"]
        key("Page_Up")
        s.wait_for(
            lambda: last_page - 20 < page()["history_top"] < last_page - 10,
            5,
            "previous History page",
        )
        key("Home", "space", "ctrl+a", "ctrl+Return")
        s.wait_for(lambda: page()["history_top"] == 0, 5, "History home")
        expect("History protects the selection", all_photos, 8, photos=True)
        s.require(
            not run.client.call("ingest_status")["progress"]["job_id"],
            "Hidden import started",
        )
        key("Escape")
        s.wait_for(lambda: not page()["history"], 5, "History closed")
        expect("return from History", all_photos, 8, photos=True)
        plan(all_photos)
        print(
            "PASS History navigation and large error details preserve grid checks and plan"
        )
        s.require(run.state()["total"] == 0, "Range selection indexed the source")
        key("ctrl+q")
        run.finish()
        s.require(
            originals() == before and not list(library.iterdir()), "Files changed"
        )
        print("PASS Ctrl+Q with a highlighted range and original files intact")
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
        else Path(tempfile.mkdtemp(prefix="shadowroom-import-range-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
    exercise(args.binary.resolve(), root)


if __name__ == "__main__":
    main()
