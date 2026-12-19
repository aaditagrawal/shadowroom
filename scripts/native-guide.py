#!/usr/bin/env python3
"""Exercise offline help, upgrade notes, and an opt-in check on an isolated desktop."""

import argparse
import importlib.util
import json
import os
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


def exercise(binary, root, capture):
    tool = s.xdotool_path(None)
    s.require(tool and os.environ.get("DISPLAY"), "Private X11 and xdotool required")
    config = root / "config/shadowroom"
    settings = config / "settings.json"
    card, other, catalog, library = [
        root / name for name in ("card", "next", "catalog", "library")
    ]
    for folder in (
        config,
        card,
        other,
        catalog,
        library,
        root / "home",
        root / "tmp",
        root / "runtime",
    ):
        folder.mkdir(mode=0o700, parents=True)
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.update(
        HOME=str(root / "home"),
        TMPDIR=str(root / "tmp"),
        XDG_RUNTIME_DIR=str(root / "runtime"),
        DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent",
        GPUI_X11_SCALE_FACTOR="1",
    )
    for name in ("data", "cache", "config", "state"):
        env[f"XDG_{name.upper()}_HOME"] = str(root / name)
    settings.write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "auto_advance": False,
                "view_mode": "grid",
                "show_getting_started": False,
                "grouping_mode": "off",
                "ingest_library_root": str(library),
                "ingest_include_videos": True,
                "ingest_folder_template": "",
                "ingest_file_template": "{original}",
            }
        )
    )
    for path, seed in [
        (catalog / "old copy.bmp", 7),
        (catalog / "has no sidecar.bmp", 9),
        (catalog / "old location A.bmp", 17),
        (catalog / "old location B.bmp", 18),
        (card / "renamed.bmp", 7),
        (card / "changed.bmp", 9),
        (card / "different.bmp", 11),
        (other / "different.bmp", 14),
    ]:
        s.bmp(path, 192, 128, seed)
    (card / "changed.xmp").write_text("<xmpmeta/>")
    (card / "movie.mp4").write_bytes(b"invalid clip for photo-only check")

    def originals():
        return {
            p: (s.digest(p), p.stat().st_mtime_ns)
            for folder in (card, other, catalog, library)
            for p in folder.iterdir()
            if p.is_file()
        }

    before = originals()
    tenv = env.copy()
    libs = tool.parent.parent / "lib64"
    if libs.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libs) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], env=tenv, text=True, timeout=10
        ).strip()

    def key(*args):
        xd("key", "--clearmodifiers", "--delay", 55, *args)

    def text(value):
        xd("type", "--clearmodifiers", "--delay", 16, value)

    def wait(fn, name):
        return s.wait_for(fn, 15, name)

    def run_once(launch):
        def screenshot(name):
            if capture:
                time.sleep(0.4)
                subprocess.run(
                    [
                        "magick",
                        "import",
                        "-window",
                        window,
                        "-strip",
                        str(root / f"{name}.png"),
                    ],
                    check=True,
                    timeout=10,
                )

        def reader():
            return run.state().get("user_guide")

        def page():
            return run.state()["layout"].get("import")

        def deep():
            return page()["deep_check"]

        def status():
            return c.call("ingest_status", {"limit": 10})

        def palette(label):
            key("ctrl+k")
            wait(lambda: run.state()["overlays"]["palette"], "command palette")
            text(label)
            key("Return")
            wait(reader, label)

        run = ext.Run.__new__(ext.Run)
        try:
            ext.Run.__init__(run, binary, env, root, launch, dismiss_guide=False)
            c = run.client
            window = xd(
                "search", "--onlyvisible", "--pid", run.process.pid
            ).splitlines()[0]
            s.require(
                xd("getwindowpid", window) == str(run.process.pid), "Wrong X11 window"
            )
            xd("windowsize", "--sync", window, 1344, 840)
            xd("windowfocus", "--sync", window)
            xd("mousemove", "--window", window, 12, 819)
            version = run.state()["version"]
            if launch == 1:
                s.require(not reader(), "First install displayed update notes")
                c.call("import", {"path": str(catalog)})
                wait(
                    lambda: run.state()["total"] == 4 and not run.state()["indexing"],
                    "four catalog originals",
                )
                photos = c.call("library_list", {"scope": "all"})["photos"]
                palette("user guide")
                key("Right", "p", "5", "Right", "x", "Right", "p")
                wait(lambda: reader()["sample_picks"] == 2, "practice choices")
                screenshot("practice")
                key("ctrl+z")
                wait(lambda: reader()["sample_picks"] == 1, "practice undo")
                key("ctrl+f")
                text("video")
                wait(lambda: "video" in reader()["topic"].lower(), "search videos")
                for query, topic in (
                    ("unavailable in library", "What are skipped library paths?"),
                    ("6003", "A photo has no preview"),
                ):
                    key("ctrl+f")
                    text(query)
                    wait(lambda: reader()["matches"] and reader()["topic"] == topic, query)
                key("Escape", "Escape")
                wait(lambda: not reader(), "close guide")
                after = c.call("library_list", {"scope": "all"})["photos"]
                # A background thumbnail may finish the one-time perceptual
                # hash. Check all other fields and any previously known hash.
                for original, current in zip(photos, after, strict=True):
                    if original["dhash"] is None:
                        original["dhash"] = current["dhash"]
                    s.require(original == current, "Practice changed a catalog entry")
                print("PASS practice, Undo, search, and original catalog")
                c.call("ingest_scan", {"path": str(card)})
                wait(
                    lambda: page() and page()["shown"] == 4 and status()["plan"],
                    "ready mixed card",
                )
                ids = {g["filename"]: g["id"] for g in status()["items"]}
                selected = set(page()["selected_ids"])
                s.require(
                    selected == set(ids.values()) and deep()["bytes_read"] == 0,
                    "Normal scan did a deep check",
                )
                screenshot("before")
                temporarily_moved = list(catalog.glob("old location *.bmp"))
                for path in temporarily_moved:
                    path.rename(root / path.name)
                key("d")
                wait(lambda: deep()["complete"] or deep()["error"], "full comparison")
                report = deep()
                s.require(
                    report["open"]
                    and report["checked"] == 3
                    and report["matched"] == 1
                    and report["uncertain"] == 1
                    and report["unavailable"] == 2,
                    report,
                )
                s.require(
                    set(page()["selected_ids"]) == selected, "Check changed selection"
                )
                screenshot("report")
                key("v", "End")
                wait(lambda: deep()["skipped_cursor"] == 1, "two skipped library paths")
                screenshot("skipped")
                key("u", "Return")
                s.require(
                    deep()["open"] and deep()["skipped_cursor"] == 1
                    and set(page()["selected_ids"]) == selected,
                    "Skipped library paths changed the source selection",
                )
                key("Escape")
                wait(
                    lambda: deep()["open"] and deep()["skipped_cursor"] is None,
                    "Escape returns to photo results",
                )
                for path in temporarily_moved:
                    (root / path.name).rename(path)
                key("r")
                wait(
                    lambda: deep()["complete"] and deep()["unavailable"] == 0
                    and deep()["matched"] == 1 and deep()["uncertain"] == 1,
                    "Check Again clears restored paths without changing matches",
                )
                print("PASS skipped library paths, separate navigation, restored files and recheck")
                key("u")
                expected = selected - {ids["renamed.bmp"]}
                wait(
                    lambda: (
                        set(page()["selected_ids"]) == expected and deep()["undo"] == 1
                    ),
                    "skip exact only",
                )
                wait(
                    lambda: (
                        (plan := status()["plan"])
                        and plan["photos"] == 2
                        and plan["videos"] == 1
                    ),
                    "updated plan",
                )
                screenshot("unchecked")
                key("ctrl+z")
                wait(
                    lambda: set(page()["selected_ids"]) == selected,
                    "restore previous checks",
                )
                key("Home", "Return")
                wait(
                    lambda: (
                        not deep()["open"]
                        and page()["focused_id"] == ids["changed.bmp"]
                    ),
                    "review uncertain row",
                )
                key("d", "u", "Escape")
                wait(
                    lambda: (
                        not deep()["open"] and set(page()["selected_ids"]) == expected
                    ),
                    "return to grid",
                )
                c.call("ingest_scan", {"path": str(other)})
                wait(
                    lambda: page()["shown"] == 1 and not status()["scanning"],
                    "second scan",
                )
                s.require(
                    not deep()["complete"]
                    and deep()["undo"] == 0
                    and len(page()["selected_ids"]) == 1,
                    "Stale report on next card",
                )
                key("d")
                wait(
                    lambda: deep()["complete"] and deep()["matched"] == 0,
                    "empty report",
                )
                screenshot("empty")
                key("ctrl+k")
                wait(lambda: run.state()["overlays"]["palette"], "command palette")
                text("Import History")
                key("Return")
                wait(
                    lambda: page()["history"] and not deep()["open"],
                    "History takes over from Deep Check",
                )
                key("Escape")
                wait(
                    lambda: not page()["history"] and not deep()["open"]
                    and deep()["complete"] and len(page()["selected_ids"]) == 1,
                    "History returns to the grid with the report and checks intact",
                )
                key("d")
                wait(lambda: deep()["open"] and deep()["complete"], "reopen Deep Check")
                print(
                    "PASS renamed file, differing sidecar, skipped video, updated plan, Undo and new card"
                )
            elif launch == 2:
                wait(
                    lambda: reader() and reader()["topic"] == f"Shadowroom {version}",
                    "update notes",
                )
                screenshot("updates")
                key("Escape")
                wait(lambda: not reader(), "close notes")
                palette("user guide")
                s.require(
                    reader()["sample_picks"] == 0, "Practice leaked across sessions"
                )
                key("ctrl+f")
                text("install")
                wait(lambda: reader()["searching"], "guide search focus")
            else:
                s.require(not reader(), "Notes repeated on same version")
                palette("What's New")
                s.require(
                    reader()["topic"] == f"Shadowroom {version}",
                    "Release notes unavailable",
                )
            key("ctrl+q")
            run.finish()
            saved = json.loads(settings.read_text())
            s.require(
                saved.get("last_started_version") == version,
                "Version marker missing after quit",
            )
            if launch == 1:
                # Emulate an actual older profile without a marker.
                saved.pop("last_started_version")
                settings.write_text(json.dumps(saved))
            s.require(originals() == before, "Source, library or card files changed")
        finally:
            if hasattr(run, "process"):
                run.abort()

    for launch in (1, 2, 3):
        run_once(launch)
    print("PASS upgrade notes once, manual reopen, and Ctrl+Q in results and search")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/dev-fast/shadowroom", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--capture", action="store_true")
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-guide-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
    exercise(args.binary.resolve(), root, args.capture)


if __name__ == "__main__":
    main()
