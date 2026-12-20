#!/usr/bin/env python3
"""Exercise the native mixed-media Import page and persistent defaults on private X11."""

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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/shadowroom")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-import-"))
    )
    if args.output:
        root.mkdir(exist_ok=False, parents=True)
    binary = Path(args.binary).resolve()
    tool = s.xdotool_path(None)
    s.require(
        tool is not None and os.environ.get("DISPLAY"),
        "Private X11 DISPLAY and xdotool required",
    )
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env["TZ"] = "UTC"
    env["SHADOWROOM_FILE_CHOOSER"] = "builtin"
    for key in ("config", "cache", "data", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    config = root / "config/shadowroom"
    config.mkdir(parents=True)
    card = root / "New shoot"
    library = root / "Library"
    card.mkdir()
    library.mkdir()
    settings = config / "settings.json"
    settings.write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "ingest_library_root": str(library),
                "ingest_folder_template": "",
                "ingest_file_template": "{original}",
                "memory_budget_mb": 128,
                "ingest_include_videos": True,
            }
        )
    )
    for i in range(243):
        s.bmp(card / f"P{i:04d}.bmp", 120, 90, i % 24)
    (card / "Video.MOV").write_bytes(b"Opaque video payload")
    (card / "Video.LRV").write_bytes(b"Proxy payload")
    # A new card can contain only the after-midnight part of a shoot.
    # 2027-01-01 00:15 UTC, with no EXIF timestamp.
    for path in card.iterdir():
        os.utime(path, (1_798_762_500, 1_798_762_500))
    files = {p: (s.digest(p), p.stat().st_mtime_ns) for p in card.iterdir()}
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], text=True, env=tenv, timeout=8
        ).strip()

    def key(*keys):
        xd("key", "--clearmodifiers", "--delay", 55, *keys)
        time.sleep(0.2)

    def type_text(value):
        xd("type", "--clearmodifiers", "--delay", 25, value)
        # Wait for the UI thread to process this burst before clicking the
        # next control. Software rendering on a busy test host can lag input.
        run.state()
        time.sleep(0.2)

    def click(x, y):
        xd("mousemove", "--window", window, x, y)
        xd("click", 1)
        run.state()
        time.sleep(0.2)

    def replace_job(value):
        # The second word of "Old shoot 0123" at the default text size.
        xd("mousemove", "--window", window, 1044, 207)
        xd("click", "--repeat", 2, "--delay", 65, 1)
        s.wait_for(lambda: layout()["active_field"] == 3, 5, "Job code focus")
        type_text("Autumn")
        s.require(
            layout()["active_text"] == "Old Autumn 0123", "Double-click missed word"
        )
        # Blank space to the right of the text must also select the full field.
        xd("mousemove", "--window", window, 1210, 207)
        xd("click", "--repeat", 3, "--delay", 65, 1)
        type_text(value)
        s.require(layout()["active_text"] == value, "Triple-click missed full job code")

    def capture(name):
        time.sleep(0.3)
        subprocess.run(
            ["magick", "import", "-window", window, str(root / (name + ".png"))],
            check=True,
            timeout=10,
            env=env,
        )

    def layout():
        return run.state()["layout"]["import"]

    def settings_shortcut(opened):
        key("ctrl+comma")
        s.wait_for(
            lambda: run.state()["overlays"]["preferences"] == opened,
            5,
            "Ctrl+, opens Import preferences"
            if opened
            else "Ctrl+, closes preferences",
        )

    def status():
        return run.client.call("ingest_status", {"limit": 1})

    def plan(photos, videos):
        def ready():
            p = status()["plan"]
            return p if p and (p["photos"], p["videos"]) == (photos, videos) else None

        return s.wait_for(ready, 12, f"plan for {photos} photos and {videos} videos")

    run = ext.Run.__new__(ext.Run)

    def launch(number):
        nonlocal run
        run = ext.Run.__new__(ext.Run)
        ext.Run.__init__(run, binary, env, root, number)
        own = s.wait_for(
            lambda: xd(
                "search", "--onlyvisible", "--pid", run.process.pid
            ).splitlines()[0],
            10,
            "own window",
        )
        xd("windowfocus", "--sync", own)
        # Click the controls in the native 1280x880 layout on a private display.
        xd("windowsize", "--sync", own, 1280, 880)
        run.client.call("ingest_scan", {"path": str(card)})
        s.wait_for(
            lambda: not status()["scanning"] and status()["total"] == 244,
            20,
            "mixed shoot",
        )
        plan(243, 1)
        return own

    try:
        window = launch(1)
        counts = layout()["time_groups"][0]
        s.require(
            (counts["photos"], counts["videos"], counts["total"]) == (243, 1, 244),
            "proxy counted as a video",
        )
        xd("mousemove", "--window", window, 302, 225)
        time.sleep(1)
        capture("mixed-session")
        click(509, 111)
        plan(243, 0)
        click(571, 111)
        s.require(plan(0, 1)["files"] == 2, "missing proxy")
        click(302, 225)
        s.wait_for(
            lambda: layout()["time_groups"][0]["selected"] == 0,
            5,
            "uncheck the visible video",
        )
        click(416, 111)
        plan(243, 0)
        s.require(len(layout()["selected_ids"]) == 243, "hidden photo checks changed")
        checked = set(layout()["selected_ids"])
        # Hold through X11's auto-repeat delay. A single press should open
        # the dialog once, even as keyboard focus moves into it.
        xd("keydown", "ctrl", "comma")
        try:
            s.wait_for(
                lambda: run.state()["overlays"]["preferences"], 5, "grid shortcut"
            )
            for _ in range(12):
                time.sleep(0.1)
                s.require(
                    run.state()["overlays"]["preferences"], "held Ctrl+, toggled twice"
                )
        finally:
            xd("keyup", "comma", "ctrl")
        # Ctrl+, should land on Import. Edit its filename field and try to
        # close with the same chord. Discard must still require confirmation.
        click(620, 339)
        key("ctrl+a")
        type_text("Unsaved")
        key("ctrl+comma")
        s.require(run.state()["overlays"]["preferences"], "lost dirty draft")
        key("shift+Tab", "Return")
        s.wait_for(
            lambda: not run.state()["overlays"]["preferences"], 5, "discard draft"
        )
        s.require(
            run.client.call("settings_get")["ingest_file_template"] == "{original}",
            "Ctrl+, applied the draft",
        )
        key("j")
        type_text("Ol shoot 0123")
        key("Home", "Right", "Right")
        settings_shortcut(True)
        settings_shortcut(False)
        key("d")
        s.require(
            layout()["active_text"] == "Old shoot 0123"
            and set(layout()["selected_ids"]) == checked,
            "Ctrl+, changed the job code, caret or checked photos",
        )
        print("PASS Import settings shortcut from grid, Job code and dirty template")
        replace_job("Trip")
        key("Return")
        s.wait_for(
            lambda: (p := status()["plan"]) and p["options"]["job_code"] == "Trip",
            8,
            "job code",
        )
        click(1094, 577)
        s.wait_for(
            lambda: run.state()["overlays"]["preferences"], 5, "Import preferences"
        )
        key("ctrl+a")
        type_text("{job}-{original}")
        key("shift+Tab", "ctrl+a")
        type_text("Shots/{date}")
        click(896, 596)
        click(455, 647)
        key("ctrl+a")
        type_text("Clips/")
        capture("draft")
        before = run.client.call("settings_get")
        s.require(
            before["ingest_file_template"] == "{original}"
            and not before["ingest_video_folder"],
            "draft leaked",
        )
        key("ctrl+s", "Escape")
        s.wait_for(
            lambda: not run.state()["overlays"]["preferences"], 5, "apply and close"
        )
        p = plan(243, 0)
        s.require(
            p["options"]["job_code"] == "Trip" and "Trip-" in p["example"],
            "apply lost shoot or checks",
        )
        s.require(
            p["options"]["folder_template"] == "Shots/{date}"
            and p["options"]["video_folder"] == "Clips/",
            "draft not applied",
        )
        key("ctrl+k")
        type_text("Import Settings")
        key("Return")
        s.wait_for(
            lambda: run.state()["overlays"]["preferences"], 5, "palette shortcut"
        )
        key("ctrl+a")
        type_text("Discard")
        click(730, 745)
        s.wait_for(
            lambda: not run.state()["overlays"]["preferences"], 5, "cancel draft"
        )
        key("ctrl+q")
        run.finish()
        saved = json.loads(settings.read_text())
        s.require(
            saved["ingest_file_template"] == "{job}-{original}"
            and saved["ingest_video_folder"] == "Clips/",
            "wrong defaults on disk",
        )
        print("PASS draft, Apply, Cancel and selection preservation")
        window = launch(2)
        p = plan(243, 1)
        s.require(
            not p["options"]["job_code"]
            and p["options"]["file_template"] == "{job}-{original}",
            "wrong settings after restart",
        )
        s.require(
            "Clips/Shots/" in p["video_example"] and "Clips/" not in p["example"],
            "video destination",
        )
        click(571, 111)
        plan(0, 1)
        key("j")
        type_text("Old shoot 0123")
        key("Return")
        replace_job("Island")
        s.wait_for(
            lambda: (p := status()["plan"]) and p["options"]["job_code"] == "Island",
            8,
            "second job code",
        )
        key("ctrl+Return")
        s.wait_for(
            lambda: status()["progress"]["phase"] == "completed",
            20,
            "verified video-only copy",
        )
        s.require(not list(library.rglob("*.bmp")), "hidden files copied")
        for suffix in ["MOV", "LRV"]:
            copied = list((library / "Clips" / "Shots").rglob("*." + suffix))
            s.require(
                len(copied) == 1
                and copied[0].stem == "Island-Video"
                and s.digest(copied[0]) == files[card / ("Video." + suffix)][0],
                "bad video or proxy copy",
            )
        key("j")
        s.require(layout()["active_text"] == "", "Job code leaked to next shoot")
        key("Return")
        s.require(
            run.client.call("settings_get")["ingest_job_codes"][0] == "Island",
            "Job code missing from recent choices",
        )
        print(
            "PASS double-click word, triple-click all, approved filenames and fresh Job code"
        )
        click(322, 111)
        s.wait_for(
            lambda: layout()["new_only"] and layout()["shown"] == 0, 6, "no new videos"
        )
        s.require(
            all(
                (s.digest(p), p.stat().st_mtime_ns) == before
                for p, before in files.items()
            ),
            "source changed",
        )
        print(
            "PASS restart, media filters, timeline, verified proxy copy and original bytes"
        )
        # A separately routed video and its proxy consumed one daily number.
        # Changing the choice must refresh this scan without changing checks.
        click(509, 111)
        plan(243, 0)
        checked = layout()["selected_ids"]

        def naming():
            key("ctrl+k")
            type_text("Import Settings")
            key("Return")
            s.wait_for(
                lambda: run.state()["overlays"]["preferences"], 5, "naming options"
            )

        def daily_plan(restart, prefix):
            def ready():
                p = status()["plan"]
                return (
                    p
                    and p["options"]["restart_day_sequence"] == restart
                    and Path(p["example"]).name.startswith(prefix)
                )

            s.wait_for(ready, 10, f"daily naming preview {prefix}")
            s.require(
                layout()["selected_ids"] == checked, "daily numbering changed checks"
            )

        naming()
        key("ctrl+a")
        type_text("{seq_day:4}-{original}")
        key("ctrl+s", "Escape")
        daily_plan(False, "0002-")
        # The link below the live example should focus the choice directly.
        click(1120, 688)
        s.wait_for(
            lambda: run.state()["overlays"]["preferences"], 5, "daily numbering link"
        )
        key("Right")
        capture("daily-numbering")
        s.require(
            not run.client.call("settings_get")["ingest_restart_day_sequence"],
            "daily numbering leaked from the draft",
        )
        key("ctrl+s", "Escape")
        daily_plan(True, "0001-")
        naming()
        key("Tab", "Left")
        click(730, 745)
        s.wait_for(
            lambda: not run.state()["overlays"]["preferences"], 5, "cancel numbering"
        )
        daily_plan(True, "0001-")
        s.require(
            run.client.call("settings_get")["ingest_restart_day_sequence"],
            "Cancel changed daily numbering",
        )
        print("PASS Continue, Start at 1, active naming preview and Cancel")

        def dates():
            key("ctrl+k")
            type_text("Folder and Timeline Dates")
            key("Return")
            s.wait_for(lambda: run.state()["overlays"]["preferences"], 5, "date choice")

        def date_plan(shoot_day):
            day = "2026-12-31" if shoot_day else "2027-01-01"

            def ready():
                p = status()["plan"]
                if not p or p["options"]["group_by_shoot_day"] != shoot_day:
                    return False
                example = Path(p["example"])
                return (
                    example.parent.name == day
                    and example.name.startswith("2027-01-01_001500_0001-")
                    and layout()["time_groups"][0]["day"] == day
                )

            s.wait_for(ready, 10, f"folder and timeline on {day}")
            s.require(layout()["selected_ids"] == checked, "date mode changed checks")

        naming()
        key("ctrl+a")
        type_text("{date}_{time}_{seq_day:4}-{original}")
        key("ctrl+s", "Escape")
        date_plan(False)
        dates()
        key("Right")
        capture("shoot-day")
        date_plan(False)
        key("ctrl+s", "Escape")
        date_plan(True)
        dates()
        key("Left", "ctrl+comma", "shift+Tab", "Return")
        s.wait_for(
            lambda: not run.state()["overlays"]["preferences"], 5, "discard date edit"
        )
        date_plan(True)
        print("PASS overnight folder, timeline, capture filename and preserved checks")
        # At 390px the status and footer actions need two
        # rows. Exercise the actual button and a fresh draft at that size.
        xd("windowsize", "--sync", window, 390, 570)
        s.wait_for(
            lambda: run.state()["layout"]["workspace_width"] == 390,
            5,
            "narrow workspace",
        )
        key("ctrl+k")
        type_text("Import Settings")
        key("Return")
        s.wait_for(
            lambda: run.state()["overlays"]["preferences"], 5, "narrow preferences"
        )
        key("ctrl+a")
        type_text("Narrow-{original}")
        capture("narrow-draft")
        click(275, 515)
        s.wait_for(
            lambda: (
                not run.state()["overlays"]["preferences"]
                and run.client.call("settings_get")["ingest_file_template"]
                == "Narrow-{original}"
            ),
            8,
            "Apply & Close in a narrow window",
        )
        print("PASS narrow naming input and Apply & Close")
        key("ctrl+k")
        type_text("Import Settings")
        key("Return")
        s.wait_for(
            lambda: run.state()["overlays"]["preferences"], 5, "focused template"
        )
        key("ctrl+q")
        run.finish()
        s.require(
            json.loads(settings.read_text())["ingest_group_by_shoot_day"],
            "shoot day setting did not persist",
        )
        print("PASS Ctrl+Q from the filename field")
        print(root)
    finally:
        if hasattr(run, "process") and run.process.poll() is None:
            run.abort()


if __name__ == "__main__":
    main()
