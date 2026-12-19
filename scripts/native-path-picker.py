#!/usr/bin/env python3
"""Exercise the built-in picker with XTEST and a private native app profile."""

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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/shadowroom")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-path-picker-"))
    )
    if args.output:
        root.mkdir(parents=True, exist_ok=False)
    binary = Path(args.binary).resolve()
    tool = s.xdotool_path(None)
    s.require(
        tool is not None and os.environ.get("DISPLAY"),
        "Private X11 DISPLAY and xdotool required",
    )
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("SHADOWROOM_FILE_CHOOSER", None)
    # Never open a dialog on the host session. The first run uses the
    # inspectable picker for automation and the explicit multi-folder command.
    env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={root / 'no-session-bus'}"
    env["XDG_CURRENT_DESKTOP"] = "GNOME"
    for key in ("config", "data", "cache", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    config = root / "config/shadowroom"
    config.mkdir(parents=True)
    folders = root / "folders"
    child = folders / "photo folder"
    nested = child / "nested"
    nested.mkdir(parents=True)
    rolls = root / "rolls"
    rolls.mkdir()
    for index in range(512):
        (rolls / f"Roll-{index:03}").mkdir()
    library = root / "library"
    library.mkdir()
    (root / "config/user-dirs.dirs").write_text(f'XDG_PICTURES_DIR="{folders}"\n')
    photo = child / "photo.bmp"
    second = nested / "second.bmp"
    outside = folders / "outside.bmp"
    s.bmp(photo, 80, 50, 7)
    s.bmp(second, 80, 50, 8)
    s.bmp(outside, 80, 50, 9)
    originals = {
        path: (s.digest(path), path.stat().st_mtime_ns)
        for path in (photo, second, outside)
    }
    theme = root / "picker-theme.json"
    theme.write_text(
        json.dumps(
            {
                "name": "Picker family",
                "author": "test",
                "themes": [
                    {
                        "name": "Picker theme",
                        "appearance": "dark",
                        "style": {"background": "#102030"},
                    }
                ],
            }
        )
    )
    (config / "settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "last_open_dir": str(folders),
                "ingest_library_root": str(library),
                "ingest_folder_template": "",
                "ingest_file_template": "{original}",
                "ingest_video_folder": "Clips/",
                "eject_after_ingest": True,
                "memory_budget_mb": 128,
            }
        )
    )
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + (
            ":" + env["LD_LIBRARY_PATH"] if env.get("LD_LIBRARY_PATH") else ""
        )
    run = ext.Run.__new__(ext.Run)
    checks = []

    def xd(*arguments):
        return subprocess.check_output(
            [str(tool), *map(str, arguments)], env=tenv, text=True, timeout=8
        ).strip()

    def picker():
        value = run.state().get("folder_picker")
        return value if value and not value["loading"] else None

    def opened(path):
        value = picker()
        return (
            value
            if value
            and value["directory"] == str(path.resolve())
            and not value["error"]
            else None
        )

    def enter_path(path, key="Return"):
        xd("key", "--clearmodifiers", "ctrl+l", "ctrl+a")
        xd("type", "--clearmodifiers", "--delay", "1", str(path))
        xd("key", "--clearmodifiers", key)

    def ingest():
        return run.client.call("ingest_status")

    try:
        ext.Run.__init__(run, binary, env, root, 1)
        window = s.wait_for(
            lambda: xd(
                "search", "--onlyvisible", "--pid", run.process.pid
            ).splitlines()[0],
            10,
            "own X11 window",
        )
        xd("windowfocus", "--sync", window)
        run.client.call("import", {"path": str(nested)})
        s.wait_for(
            lambda: run.state()["total"] == 1 and not run.state()["indexing"],
            10,
            "fixture photo indexed",
        )
        run.client.call("command", {"name": "open_folder_picker"})
        value = s.wait_for(lambda: opened(folders), 10, "built-in folder picker")
        s.require(
            any(entry["path"] == str(child) for entry in value["entries"]),
            "Folder listing omitted fixture",
        )
        enter_path(rolls)
        listing = s.wait_for(lambda: opened(rolls), 10, "large folder listing")
        s.require(len(listing["entries"]) == 512, "Incomplete large folder listing")
        xd("key", "--clearmodifiers", "Tab", "End")
        s.wait_for(lambda: picker()["selected"] == 511, 5, "last row")
        xd("key", "--clearmodifiers", "Page_Up")
        s.wait_for(lambda: 0 < picker()["selected"] < 511, 5, "previous page")
        xd("key", "--clearmodifiers", "Home")
        s.wait_for(lambda: picker()["selected"] == 0, 5, "first row")
        xd("key", "--clearmodifiers", "Page_Down")
        s.wait_for(lambda: 0 < picker()["selected"] < 511, 5, "next page")
        xd("key", "--clearmodifiers", "End", "Return")
        s.wait_for(lambda: opened(rolls / "Roll-511"), 10, "open last folder")
        checks.append("keyboard paging and entry at both ends of a 512-folder list")
        enter_path(child)
        s.wait_for(lambda: opened(child), 10, "path with spaces")
        # Modal input must consume photo rating shortcuts instead of touching a catalog.
        xd("key", "--clearmodifiers", "ctrl+l", "ctrl+a")
        xd("type", "--clearmodifiers", str(root / "missing"))
        xd("key", "--clearmodifiers", "Return")
        s.wait_for(
            lambda: value if (value := picker()) and value["error"] else None,
            10,
            "unavailable path error",
        )
        s.require(
            run.state()["folder_picker"]["directory"] == str(child),
            "Failed navigation changed current directory",
        )
        enter_path(child)
        s.wait_for(lambda: opened(child), 10, "recovered navigation")
        xd("key", "--clearmodifiers", "Tab", "Return")
        s.wait_for(lambda: opened(nested), 10, "keyboard entry navigation")
        subprocess.run(
            ["magick", "import", "-window", window, str(root / "picker.png")],
            env=env,
            check=True,
            timeout=10,
        )
        xd("key", "--clearmodifiers", "Escape")
        s.wait_for(
            lambda: run.state()["folder_picker"] is None, 5, "picker cancellation"
        )
        checks.append(
            "background listing, paths with spaces, recoverable errors, keyboard navigation and cancellation"
        )
        photo_state = run.client.call("library_list", {"scope": "all", "limit": 1})[
            "photos"
        ][0]
        s.require(
            photo_state["rating"] == 0 and photo_state["flag"] == "None",
            "Picker input changed photo decisions",
        )

        run.client.call("command", {"name": "open_folder_picker"})
        s.wait_for(picker, 10, "folder picker reopen")
        enter_path(child, "ctrl+Return")
        s.wait_for(
            lambda: run.state()["folder_picker"] is None, 10, "folder confirmation"
        )
        s.wait_for(
            lambda: run.state()["total"] == 2 and not run.state()["indexing"],
            10,
            "Open Folder indexes in place",
        )
        s.require(
            not ingest()["source"] and not list(library.iterdir()), "Open copied photos"
        )
        checks.append("Open Folder indexes in place without starting an import")

        # Invoke the folder menu using its real keyboard route.
        for _ in range(4):
            if run.state()["pane"]["focused"] == "library":
                break
            xd("key", "--clearmodifiers", "shift+F6")
        xd("key", "--clearmodifiers", "shift+F10")
        menu = s.wait_for(
            lambda: run.state()["folder_actions"]["menu"], 5, "folder menu"
        )
        s.require(menu["folder"] == str(child), "Wrong catalog folder under the cursor")
        action = menu["actions"].index("Import from This Folder…")
        xd("key", "--clearmodifiers", "Home", *(["Down"] * action), "Return")
        s.wait_for(
            lambda: (
                (status := ingest())["source"] == str(child)
                and not status["scanning"]
                and status["total"] == 2
            ),
            10,
            "import directly from catalog folder",
        )
        xd("key", "--clearmodifiers", "Escape")
        checks.append("the selected catalog folder opens directly in Import")

        # A previous source must not take precedence over an explicit folder.
        run.client.call("ingest_scan", {"path": str(nested)})
        s.wait_for(
            lambda: not ingest()["scanning"] and ingest()["total"] == 1,
            10,
            "initial source scan",
        )
        xd("key", "--clearmodifiers", "ctrl+i")
        value = s.wait_for(picker, 10, "source picker while Import is open")
        s.require(value["purpose"] == "Import from folder", "Wrong folder picker")
        xd("key", "--clearmodifiers", "Escape")
        s.wait_for(
            lambda: run.state()["folder_picker"] is None, 5, "cancel source change"
        )
        s.require(
            ingest()["source"] == str(nested) and ingest()["items"][0]["selected"],
            "Cancelling lost the current source or selection",
        )
        xd("key", "--clearmodifiers", "ctrl+i")
        s.wait_for(picker, 10, "reopen source picker")
        enter_path(child, "ctrl+Return")
        s.wait_for(
            lambda: (
                (status := ingest())["source"] == str(child)
                and not status["scanning"]
                and (status["plan"] or {}).get("ready")
            ),
            10,
            "plan for the chosen folder",
        )
        s.require(
            {i["path"] for i in ingest()["items"]} == {str(photo), str(second)}
            and not list(library.iterdir()),
            "Folder scan must include only the selected tree and wait for confirmation",
        )
        subprocess.run(
            ["magick", "import", "-window", window, str(root / "import.png")],
            env=env,
            check=True,
            timeout=10,
        )
        xd("key", "--clearmodifiers", "ctrl+Return")
        s.wait_for(
            lambda: ingest()["progress"]["phase"] == "completed", 15, "verified copies"
        )
        s.require(
            sorted(s.digest(path) for path in library.rglob("*.bmp"))
            == sorted(originals[path][0] for path in (photo, second)),
            "Destination does not match selected folder",
        )
        s.require(not ingest()["error"], "Folder import attempted to eject a directory")
        checks.append(
            "Ctrl+I switches sources, scans subfolders and verifies only confirmed copies"
        )
        xd("key", "--clearmodifiers", "g")
        s.wait_for(
            lambda: "import" not in run.state()["layout"], 10, "return to Catalog"
        )

        # Check two non-adjacent folders in one dialog. A highlighted row
        # should neither replace the checked folders nor join them implicitly.
        series = folders / "series"
        left, middle, right = [series / name for name in ("A", "B", "C")]
        for i, path in enumerate((left, middle, right)):
            path.mkdir(parents=True)
            still = path / f"take-{i}.bmp"
            s.bmp(still, 84, 56, 20 + i)
            originals[still] = (s.digest(still), still.stat().st_mtime_ns)
        clip = right / "clip.MOV"
        clip.write_bytes(b"video import fixture")
        originals[clip] = (s.digest(clip), clip.stat().st_mtime_ns)
        xd("key", "--clearmodifiers", "ctrl+k")
        xd("type", "--clearmodifiers", "Import from Multiple Folders")
        xd("key", "--clearmodifiers", "Return")
        s.wait_for(picker, 10, "multiple-source picker from the palette")
        s.require(
            not run.state()["accessibility"]["native_chooser_failed"],
            "Explicit multiple-folder command tried to open the portal",
        )
        enter_path(series)
        s.wait_for(lambda: opened(series), 10, "browse three folders")
        xd("key", "--clearmodifiers", "Tab", "space", "Down", "Down", "space", "Up")
        s.wait_for(
            lambda: picker()["marked"] == [str(left), str(right)], 5, "checked folders"
        )
        subprocess.run(
            ["magick", "import", "-window", window, str(root / "folders.png")],
            env=env,
            check=True,
            timeout=10,
        )
        xd("key", "--clearmodifiers", "ctrl+Return")
        combined = s.wait_for(
            lambda: (
                status
                if (status := ingest())["source"] == str(left)
                and not status["scanning"]
                and (status["plan"] or {}).get("ready")
                else None
            ),
            10,
            "combined folder review",
        )
        wanted = {left / "take-0.bmp", right / "take-2.bmp", clip}
        s.require(
            {Path(i["path"]) for i in combined["items"]} == wanted
            and combined["additional_sources"] == [str(right)]
            and (combined["plan"]["photos"], combined["plan"]["videos"]) == (2, 1)
            and not list(library.rglob("take-*")),
            "Folder review escaped the selection or started a copy",
        )
        xd("key", "--clearmodifiers", "ctrl+Return")
        s.wait_for(
            lambda: (
                (p := ingest()["progress"])["phase"] == "completed"
                and p["source"] == str(left)
                and p["completed"] == 3
            ),
            15,
            "multi-folder copy",
        )
        s.require(
            sorted(
                s.digest(p) for p in [*library.rglob("take-*"), *library.rglob("*.MOV")]
            )
            == sorted(originals[p][0] for p in wanted),
            "Multi-folder copy differs from the reviewed selection",
        )
        checks.append("A and C share one review and verified import without B")
        xd("key", "--clearmodifiers", "g")
        s.wait_for(
            lambda: "import" not in run.state()["layout"],
            10,
            "return from multi-folder import",
        )

        def imported_pair():
            state = run.state()
            return (
                state["import_scope_count"] == state["filtered_count"] == 2
                and state["total"] >= 6
                and not state["indexing"]
            )

        s.wait_for(imported_pair, 10, "only this job's verified stills in Catalog")
        visible = run.client.call("library_list", {"limit": 10})["photos"]
        by_name = {photo["filename"]: photo["id"] for photo in visible}
        s.require(
            set(by_name) == {"take-0.bmp", "take-2.bmp"} and (library / "Clips" / clip.name).is_file(),
            "The separately routed clip exposed other shoots in the same library",
        )
        xd("key", "--clearmodifiers", "ctrl+a")
        s.wait_for(
            lambda: set(run.state()["selection"]) == set(by_name.values()),
            5,
            "Select All stays within the imported pair",
        )
        checks.append("mixed import excludes the earlier shoot from Select All")

        # Send Enter immediately after the final letter. Search rendering may
        # coalesce edits but the action must use the current query.
        for target in ("take-2.bmp", "take-0.bmp"):
            xd("key", "--clearmodifiers", "ctrl+f")
            s.wait_for(lambda: run.state()["overlays"]["palette"], 5, "photo search")
            xd("type", "--clearmodifiers", "--delay", "0", target)
            xd("key", "--clearmodifiers", "--delay", "0", "Return")
            s.wait_for(
                lambda: (
                    not (state := run.state())["overlays"]["palette"]
                    and state["selected_id"] == by_name[target]
                ),
                5,
                f"search for {target}",
            )
        s.require(imported_pair(), "Finding a visible photo widened the import")
        checks.append("rapid photo search and Enter use the latest query")

        run.client.call("command", {"name": "toggle_preferences"})
        run.client.call("command", {"name": "open_theme_picker"})
        s.wait_for(picker, 10, "theme picker")
        enter_path(theme, "ctrl+Return")
        s.wait_for(lambda: run.state()["folder_picker"] is None, 10, "theme selection")
        s.require(
            run.state()["overlays"]["preferences"], "Theme selection closed preferences"
        )
        run.client.call("command", {"name": "close_overlay"})
        s.require(
            all(
                (s.digest(path), path.stat().st_mtime_ns) == expected
                for path, expected in originals.items()
            ),
            "Picker changed source photo",
        )
        checks.append(
            "theme selection stays in preference draft; original bytes and timestamps unchanged"
        )
        # Keep Editing has focus. Choose Discard in this private profile.
        xd("key", "--clearmodifiers", "shift+Tab", "Return")
        s.wait_for(
            lambda: not run.state()["overlays"]["preferences"], 5, "discard theme draft"
        )
        xd("key", "--clearmodifiers", "ctrl+i")
        s.wait_for(picker, 10, "source picker for quit")
        xd("key", "--clearmodifiers", "ctrl+l", "ctrl+q")
        run.finish()
        checks.append("Ctrl+Q quits while the source picker address field is focused")

        # Press Ctrl+I before the first automation request. Once the app has
        # been driven, the automation fallback would mask a bad KDE default.
        env["XDG_CURRENT_DESKTOP"] = "KDE"
        run = ext.Run(binary, env, root, 2, dismiss_guide=False)
        window = s.wait_for(
            lambda: xd("search", "--onlyvisible", "--pid", run.process.pid),
            10,
            "KDE session window",
        ).splitlines()[0]
        xd("windowfocus", "--sync", window)
        xd("key", "--clearmodifiers", "ctrl+i")
        s.wait_for(picker, 10, "KDE import picker")
        s.require(
            not run.state()["accessibility"]["native_chooser_failed"],
            "KDE tried its single-directory chooser before the built-in picker",
        )
        xd("key", "--clearmodifiers", "Escape", "ctrl+k")
        xd("type", "--clearmodifiers", "Import with System Picker")
        xd("key", "--clearmodifiers", "Return")
        s.wait_for(
            lambda: run.state()["accessibility"]["native_chooser_failed"] and picker(),
            10,
            "explicit system picker attempts the missing portal and falls back",
        )
        xd("key", "--clearmodifiers", "ctrl+q")
        run.finish()
        checks.append(
            "KDE uses checkboxes by default and keeps the system picker available"
        )
        report = {"result": "PASS", "binary_sha256": s.digest(binary), "checks": checks}
        (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
        for check in checks:
            print("PASS " + check)
        print(root)
    finally:
        if hasattr(run, "process") and run.process.poll() is None:
            run.abort()


if __name__ == "__main__":
    main()
