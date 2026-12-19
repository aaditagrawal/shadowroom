#!/usr/bin/env python3
"""Owned-window X11 acceptance for Review activation and image context actions."""

import argparse
import importlib.util
import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import time
import traceback

SPEC = importlib.util.spec_from_file_location(
    "extended", pathlib.Path(__file__).with_name("native-extended.py")
)
extended = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(extended)
s = extended.smoke


def exercise(args, root, report):
    binary = pathlib.Path(args.binary).resolve()
    tool = s.xdotool_path(None)
    s.require(binary.is_file() and tool, "Built native app and xdotool required")
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env["GPUI_X11_SCALE_FACTOR"] = "1"
    env["SHADOWROOM_FILE_CHOOSER"] = "builtin"
    env.update(
        {
            f"XDG_{name.upper()}_HOME": str(root / name)
            for name in ("config", "data", "cache", "state")
        }
    )
    config = root / "config/shadowroom"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "auto_advance": False,
                "show_getting_started": False,
                "grouping_mode": "off",
                "view_mode": "grid",
                "memory_budget_mb": 256,
            }
        )
    )
    source = root / "photos"
    source.mkdir()
    for index in range(12):
        s.bmp(source / f"frame-{index:02}.bmp", 256, 160, index)
    originals = {p: (s.digest(p), p.stat().st_mtime_ns) for p in source.iterdir()}
    tenv = dict(env)
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + (
            ":" + env["LD_LIBRARY_PATH"] if env.get("LD_LIBRARY_PATH") else ""
        )
    report.update(binary_sha256=s.digest(binary), backend="native GPUI X11 / XTEST")
    run = None

    def xd(*arguments):
        s.require(run.process.poll() is None, "Owned native app exited")
        return subprocess.check_output(
            [str(tool), *map(str, arguments)], env=tenv, text=True, timeout=10
        ).strip()

    def focus():
        s.require(
            xd("getwindowpid", window) == str(run.process.pid),
            "Refusing input to a window outside the test PID",
        )
        xd("windowraise", window)
        xd("windowfocus", window)
        s.require(xd("getwindowfocus") == window, "Owned window must hold focus")

    def key(value):
        focus()
        xd("key", "--clearmodifiers", value)
        time.sleep(0.15)

    def move(x, y):
        focus()
        xd("mousemove", "--window", window, int(x), int(y))
        time.sleep(0.12)
        pointer = dict(
            line.split("=", 1)
            for line in xd("getmouselocation", "--shell").splitlines()
        )
        s.require(
            pointer.get("WINDOW") == window,
            "Pointer did not enter the owned test window; use an isolated Xvfb display",
        )

    def cell(position):
        state = run.state()
        columns = state["catalog_scroll"]["columns"]
        width = (state["layout"]["center_width"] - 32 - 12 * (columns - 1)) / columns
        return (
            state["layout"]["sidebar_width"]
            + 16
            + (position % columns) * (width + 12)
            + width / 2,
            90 + 16 + (position // columns) * 216 + 80,
        )

    def hover(position):
        move(*cell(position))
        s.wait_for(
            lambda: run.state()["catalog_hover"] == ids[position], 3, "image hover"
        )

    def context(position):
        hover(position)
        xd("click", 3)
        return s.wait_for(lambda: run.state()["image_context"], 3, "image context menu")

    def action(label):
        menu = run.state()["image_context"]
        actions = {item["label"]: item for item in menu["actions"]}
        s.require(label in actions, f"Missing {label} in {list(actions)}")
        item = actions[label]
        move(item["x"], item["y"])
        xd("click", 1)
        s.wait_for(lambda: run.state()["image_context"] is None, 3, "menu action")

    def ctrl_click():
        xd("keydown", "Control_L")
        try:
            xd("click", 1)
        finally:
            xd("keyup", "Control_L")

    def film_cell(index):
        strip = s.wait_for(
            lambda: (
                strip
                if (strip := run.state()["filmstrip"])
                and strip["start"] <= index < strip["end"]
                and len(strip["cells"]) > index - strip["start"]
                else None
            ),
            5,
            f"painted filmstrip cell {index}",
        )
        _, y, _, height = strip["bounds"]
        move(strip["cells"][index - strip["start"]], y + height / 2)

    def expect_comparison(left, right, *, count=2, focus_left=False):
        active = ids[left if focus_left else right]

        def matches():
            state = run.state()
            return (
                state["view"] == "compare"
                and state["reference_id"] == ids[left]
                and state["selected_id"] == ids[right]
                and state["filtered_count"] == count
                and state["focused_id"] == active
                and not state["selection"]
            )

        s.wait_for(
            matches, 3,
            f"Compare {ids[left]} and {ids[right]} in order, focus {active}, "
            f"{count} filtered photos and no other edit targets",
        )

    def grid():
        c.call("view", {"mode": "grid"})
        move(400, 20)
        time.sleep(0.1)

    def record(name):
        report["checks"].append(name)
        print("PASS " + name, flush=True)

    def export_to(name, expected, mode="selection"):
        destination = root / name
        destination.mkdir()
        before = len(run.state()["export_jobs"])
        picker = s.wait_for(
            lambda: (
                value
                if (value := run.state()["folder_picker"]) and not value["loading"]
                else None
            ),
            5,
            "export destination",
        )
        s.require(picker["purpose"] == f"Export {mode}", "Wrong export mode")
        focus()
        xd("key", "--clearmodifiers", "ctrl+l", "ctrl+a")
        xd("type", "--clearmodifiers", "--delay", "2", str(destination))
        xd("key", "--clearmodifiers", "ctrl+Return")
        job = s.wait_for(
            lambda: (
                jobs[-1]
                if len(jobs := run.state()["export_jobs"]) > before
                and jobs[-1]["state"] in ("completed", "failed")
                else None
            ),
            10,
            "tracked export",
        )
        s.require(job["state"] == "completed", f"Export failed: {job}")
        manifest = json.loads(
            (destination / f"shadowroom-{mode}-manifest.json").read_text()
        )
        groups = manifest["groups"]
        s.require(
            len(groups) == len(expected)
            and {group["photo_id"] for group in groups} == set(expected),
            f"Wrong export scope: {groups}",
        )
        for group in groups:
            for item in group["files"]:
                s.require(
                    item["status"] == "verified"
                    and s.digest(pathlib.Path(item["source"]))
                    == s.digest(pathlib.Path(item["destination"])),
                    "Export bytes changed",
                )

    def expect_full(photo_id, reason):
        state = run.state()
        s.require(
            state["view"] == "loupe"
            and state["filtered_count"] == 12
            and state["review_subset"] is None
            and state["selected_id"] == photo_id,
            reason,
        )

    try:
        run = extended.Run.__new__(extended.Run)
        extended.Run.__init__(run, binary, env, root, 1)
        c = run.client
        window = s.owned_window(tool, run.process, env)
        focus()
        xd("windowsize", window, 1600, 1000)
        c.call("import", {"path": str(source)})
        s.wait_for(
            lambda: run.state()["total"] == 12 and not run.state()["indexing"],
            20,
            "catalog",
        )
        ids = [
            photo["id"] for photo in c.call("library_list", {"scope": "all"})["photos"]
        ]
        for shortcut in ("Return", "l"):
            grid()
            c.call("select", {"id": ids[0]})
            hover(1)
            key(shortcut)
            expect_full(
                ids[0],
                f"{shortcut} followed the hovered image instead of the selected one",
            )
        record("Enter and L open the selected singleton, not the hovered one")

        grid()
        c.call("select", {"id": ids[0]})
        key("Right")
        key("Return")
        expect_full(ids[1], "Enter lost the keyboard-focused singleton")
        record("Keyboard navigation followed by Enter keeps the full collection")

        # Choose in reverse order and right-click the first photo. Neither a
        # pre-existing pin nor the menu's click may change these two sides.
        grid()
        c.call("pin", {"id": ids[1]})
        hover(3)
        xd("click", 1)
        hover(1)
        ctrl_click()
        context(3)
        action("Compare")
        expect_comparison(3, 1)
        key("shift+b")
        expect_comparison(1, 3)
        film_cell(0)
        xd("click", 1)
        expect_comparison(1, 3, focus_left=True)
        key("l")
        s.require(run.state()["selected_id"] == ids[1], "Lost the active side")
        grid()
        s.require(
            set(run.state()["selection"]) == {ids[1], ids[3]},
            "Compare lost the Catalog selection",
        )
        record(
            "Compare respects click order, swaps sides and focuses the pinned thumbnail"
        )

        c.call("select", {"id": ids[5]})
        key("l")
        key("c")
        expect_comparison(5, 6, count=12)
        film_cell(2)
        xd("click", 1)
        expect_comparison(5, 2, count=12)
        key("l")
        s.wait_for(lambda: run.state()["view"] == "loupe", 3, "leave Compare for Review")
        c.call("select", {"id": ids[-1]})
        key("c")
        expect_comparison(11, 10, count=12)
        grid()
        s.require(
            run.state()["selection"] == [ids[10]],
            "Old singleton still owns Catalog decisions after Compare",
        )
        record(
            "Review starts a fresh comparison at the current photo, including the last one"
        )

        key("l")
        c.call("select", {"id": ids[2]})
        film_cell(6)
        ctrl_click()
        film_cell(2)
        xd("click", 3)
        s.wait_for(lambda: run.state()["image_context"], 3, "filmstrip menu")
        action("Compare")
        expect_comparison(2, 6)
        key("4")
        s.require(
            [c.call("photo_get", {"id": ids[i]})["photo"]["rating"] for i in (2, 6)]
            == [0, 4],
            "Compare rating leaked to the other selected photo",
        )
        key("ctrl+z")
        grid()
        c.call("select", {"id": ids[7]})
        key("s")
        c.call("select", {"id": ids[4], "extend": True})
        key("c")
        expect_comparison(7, 4)
        grid()
        c.call("select", {"ids": [ids[8], ids[2]]})
        c.call("settings_set", {"settings": {"view_mode": "compare"}})
        expect_comparison(8, 2)
        c.call("filter", {"filter": "unrated"})
        for left, right, focus_left in [(8, 2, False), (2, 8, True)]:
            if focus_left:
                key("shift+b")
                key("Tab")
            expect_comparison(left, right, focus_left=focus_left)
            for command in ("x", "ctrl+shift+z"):
                key(command)
                state = run.state()
                s.require(
                    state["view"] == "compare"
                    and state["filtered_count"] == 1
                    and state["reference_id"] is None
                    and state["focused_id"] == ids[right if focus_left else left],
                    "A hidden comparison pane still owns the next decision",
                )
                key("ctrl+z")
                expect_comparison(left, right, focus_left=focus_left)
            key("5")
            s.require(
                [
                    c.call("photo_get", {"id": ids[i]})["photo"]["rating"]
                    for i in (left, right)
                ]
                == ([5, 0] if focus_left else [0, 5]),
                "The next rating after Undo went to the wrong comparison pane",
            )
            key("ctrl+z")
            expect_comparison(left, right, focus_left=focus_left)
        c.call("filter", {"filter": "all"})
        record("Filtered Compare restores pane order and focus after Undo and Redo")
        grid()
        record(
            "Review filmstrip and Survey pairs open together and rate one side at a time"
        )

        def expect_single(index):
            state = run.state()
            s.require(
                state["focused_id"] == state["selected_id"] == ids[index]
                and state["selection"] == [ids[index]],
                f"Catalog focus and edit target disagree for {ids[index]}",
            )

        c.call("select", {"id": ids[0]})
        key("5")
        c.call("select", {"id": ids[3]})
        key("ctrl+z")
        expect_single(0)
        key("p")
        s.require(
            [c.call("photo_get", {"id": ids[i]})["photo"]["flag"] for i in (0, 3)]
            == ["Pick", "None"],
            "Pick after Undo went to the previous selection",
        )
        key("ctrl+z")
        for i in (6, 1):
            c.call("flag", {"ids": [ids[i]], "flag": "pick"})
        c.call("select", {"ids": [ids[0], ids[6]]})
        c.call("filter", {"filter": "picks"})
        expect_single(6)
        key("ctrl+z")
        expect_single(6)
        key("ctrl+shift+z")
        expect_single(1)
        key("5")
        c.call("filter", {"filter": "all", "min_rating": 5})
        s.require(
            run.state()["filtered_count"] == 1 and run.state()["selected_id"] == ids[1],
            "Rating after Redo went to the wrong Pick",
        )
        key("ctrl+z")
        s.require(
            run.state()["filtered_count"] == 0, "Star filter retained a hidden row"
        )
        key("ctrl+shift+z")
        s.require(run.state()["selected_id"] == ids[1], "Redo lost the restored row")
        key("ctrl+z")
        c.call("filter", {"filter": "all", "min_rating": 0})
        key("ctrl+z")
        key("ctrl+z")
        record("Filtering, Undo and Redo keep Catalog focus and decisions together")

        for shortcut, end in (("shift+Home", 9), ("ctrl+a", len(ids))):
            c.call("select", {"id": ids[8]})
            key(shortcut)
            c.call("select", {"id": ids[3], "extend": True})
            expected = [photo for photo in ids[:end] if photo != ids[3]]
            key("Return")
            page = c.call("library_list", {"scope": "filtered"})
            s.require(
                [p["id"] for p in page["photos"]] == expected
                and run.state()["focused_id"] == ids[2],
                f"Review lost the order or unchecked photo after {shortcut}",
            )
            key("4")
            key("g")
            s.require(
                set(run.state()["selection"]) == set(expected)
                and c.call("photo_get", {"id": ids[2]})["photo"]["rating"] == 4,
                f"Rating in Review changed the selection after {shortcut}",
            )
            key("ctrl+z")
        record("Review preserves gaps in Shift ranges and Select All after a rating")

        subset = ids[4:7]
        for shortcut in ("Return", "l"):
            grid()
            c.call("select", {"ids": subset})
            hover(1)
            key(shortcut)
            state = run.state()
            s.require(
                state["filtered_count"] == 3
                and set(state["review_subset"]) == set(subset),
                f"{shortcut} did not restrict Review to the deliberate multi-selection",
            )
            s.require(
                not state["selection"], "Review retained a batch decision selection"
            )
            for _ in range(6):
                key("Right")
                s.require(
                    run.state()["selected_id"] in subset,
                    "Review escaped selected subset",
                )
            grid()
            s.require(
                set(run.state()["selection"]) == set(subset),
                "Catalog lost saved selection",
            )
        record(
            "Multi-selection Enter/L restrict navigation and restore the Catalog selection"
        )

        c.call("select", {"ids": subset})
        key("Return")
        current = run.state()["selected_id"]
        move(600, 260)
        xd("click", 3)
        menu = s.wait_for(
            lambda: run.state()["image_context"], 3, "subset Review context menu"
        )
        s.require(
            all(item["label"] != "Open in Review" for item in menu["actions"]),
            "Review offered to open itself",
        )
        action("Export Photo…")
        export_to("one", [current])
        key("ctrl+e")
        export_to("subset", subset)
        record(
            "Review exports just the clicked photo or the selected subset with Ctrl+E"
        )
        move(600, 260)
        xd("click", 3)
        s.wait_for(lambda: run.state()["image_context"], 3, "reopen Review menu")
        action("Survey")
        state = run.state()
        s.require(
            state["view"] == "survey"
            and state["filtered_count"] == 12
            and state["review_subset"] is None
            and state["selected_id"] == current,
            "Context Survey did not expand the Review subset at the current photo",
        )
        grid()
        s.require(
            set(run.state()["selection"]) == set(subset),
            "Leaving a Review subset discarded the saved Catalog selection",
        )
        record("Survey expands a Review subset without losing its Catalog selection")

        c.call("select", {"ids": subset})
        hover(2)
        xd("click", "--repeat", 2, "--delay", 90, 1)
        time.sleep(0.2)
        expect_full(
            ids[2], "Double-click restricted the collection or focused the wrong photo"
        )
        record("Double-click always opens full-context Review at the clicked image")

        grid()
        c.call("select", {"ids": subset})
        menu = context(1)
        s.require(
            menu["photo_id"] == ids[1] and set(run.state()["selection"]) == {ids[1]},
            "Right-click on an unrelated image retained a dangerous old batch selection",
        )
        labels = {item["label"] for item in menu["actions"]}
        s.require(
            {
                "Show in Files",
                "Open in Review",
                "Survey",
                "Export Photo…",
                "Move to Trash…",
                "Delete Permanently…",
            }
            <= labels,
            "Required image actions missing",
        )
        s.require("Export Selection…" not in labels, "Unrelated batch still targeted")
        action("Pick")
        s.wait_for(
            lambda: c.call("photo_get", {"id": ids[1]})["photo"]["flag"] == "Pick",
            3,
            "context pick",
        )
        s.require(
            all(
                c.call("photo_get", {"id": photo_id})["photo"]["flag"] == "None"
                for photo_id in subset
            ),
            "Context action changed an unrelated earlier selection",
        )
        record(
            "Right-click targets the clicked image and provides the requested file/review/burst/delete actions"
        )

        run.durable()
        c.call("select", {"ids": subset})
        context(1)
        action("Export Photo…")
        export_to("clicked", [ids[1]])
        c.call("select", {"ids": ids[:2]})
        context(0)
        action("Export Selection…")
        export_to("batch", ids[:2])
        key("ctrl+shift+e")
        export_to("picks", [ids[1]], "picks")
        s.require(
            [c.call("photo_get", {"id": i})["photo"]["flag"] for i in ids[:2]]
            == ["None", "Pick"],
            "Export changed flags",
        )
        record("Export Selection includes unmarked photos and keeps Picks independent")

        c.call("select", {"ids": ids[:2]})
        menu = context(1)
        s.require(
            menu["selection_count"] == 2,
            "Right-click discarded a batch containing the clicked image",
        )
        action("Reject")
        s.require(
            all(
                c.call("photo_get", {"id": photo_id})["photo"]["flag"] == "Reject"
                for photo_id in ids[:2]
            ),
            "Context action did not apply to the clicked batch",
        )
        context(1)
        key("Down")
        key("Up")
        key("Return")
        expect_full(ids[1], "Open in Review opened a subset")
        grid()
        s.require(
            set(run.state()["selection"]) == set(ids[:2]),
            "Full-context Review lost the saved batch",
        )
        record(
            "Right-click within a batch preserves it; context Review opens all photos and restores selection"
        )

        c.call("view", {"mode": "compare"})
        state = run.state()
        reference, candidate = state["reference_id"], state["selected_id"]
        candidate_before = c.call("photo_get", {"id": candidate})["photo"]["flag"]
        move(450, 260)
        xd("click", 3)
        menu = s.wait_for(
            lambda: run.state()["image_context"], 3, "reference context menu"
        )
        s.require(
            menu["photo_id"] == reference and run.state()["selected_id"] == candidate,
            "Right-clicking a reference replaced the comparison candidate",
        )
        action("Export Photo…")
        export_to("reference", [reference])
        move(450, 260)
        xd("click", 3)
        s.wait_for(lambda: run.state()["image_context"], 3, "reopen reference menu")
        action("Pick")
        s.require(
            c.call("photo_get", {"id": reference})["photo"]["flag"] == "Pick"
            and c.call("photo_get", {"id": candidate})["photo"]["flag"]
            == candidate_before,
            "Reference context action affected the candidate",
        )
        grid()
        record(
            "Comparison reference actions target the reference and preserve the candidate"
        )

        c.call("group", {"mode": "time", "gap_ms": 2000})
        s.wait_for(lambda: run.state()["groups"], 5, "time grouping")
        context(1)
        action("Survey Burst")
        s.require(
            run.state()["view"] == "survey" and run.state()["filtered_count"] == 12,
            "Survey context action failed",
        )
        c.call("view", {"mode": "loupe"})
        move(600, 260)
        xd("click", 3)
        s.wait_for(lambda: run.state()["image_context"], 3, "Review image context menu")
        current = run.state()["selected_id"]
        before = c.call("photo_get", {"id": current})["photo"]["flag"]
        # U is a workspace shortcut, P is the menu's own Pick accelerator.
        key("u")
        s.require(
            before != "None"
            and run.state()["image_context"] is not None
            and c.call("photo_get", {"id": current})["photo"]["flag"] == before,
            "Photo shortcut escaped the open context menu",
        )
        key("p")
        s.require(
            run.state()["image_context"] is None
            and c.call("photo_get", {"id": current})["photo"]["flag"] == "Pick",
            "Pick accelerator did not act on the menu photo",
        )
        key("shift+F10")
        s.wait_for(lambda: run.state()["image_context"], 3, "keyboard photo menu")
        key("Escape")
        s.require(
            run.state()["image_context"] is None, "Escape did not dismiss image actions"
        )
        record(
            "Survey burst and Review right-click work; the menu owns keyboard shortcuts and Escape"
        )

        grid()
        context(0)
        if shutil.which("magick"):
            subprocess.run(
                [
                    "magick",
                    "import",
                    "-window",
                    window,
                    str(root / "image-context.png"),
                ],
                env=env,
                check=True,
                timeout=10,
            )
        move(400, 20)
        xd("click", 1)
        s.wait_for(
            lambda: run.state()["image_context"] is None, 3, "outside-click dismissal"
        )
        record("Clicking outside dismisses the image menu")

        def flags():
            return {
                photo["id"]: photo["flag"]
                for photo in c.call("library_list", {"scope": "all"})["photos"]
            }

        before = flags()
        for mode, chosen in (("loupe", ids[4:7]), ("compare", [ids[7], ids[10]])):
            c.call("select", {"ids": chosen})
            c.call("view", {"mode": mode})
            active = run.state()["focused_id"]
            key("shift+p")
            expected = before.copy()
            for photo in chosen:
                expected[photo] = "Pick" if photo == active else "Reject"
            s.wait_for(lambda: flags() == expected, 3, f"{mode} edits only the selected pair or subset")
            key("ctrl+z")
            s.wait_for(lambda: flags() == before, 3, f"Undo restores all {mode} flags")
            run.durable()
            s.require(flags() == before, f"{mode} flags changed after saving Undo")
            grid()
        record("Pick Burst Winner respects scoped Review and Compare, with one Undo")

        # Hold a full batch, then substitute a different set of the same size.
        c.call("group", {"mode": "off"})
        batch = root / "large-batch"
        batch.mkdir()
        for i in range(1001):
            path = batch / f"large-{i:04}.bmp"
            s.bmp(path, 32, 20, i)
            originals[path] = s.digest(path), path.stat().st_mtime_ns
        c.call("import", {"path": str(batch)})
        s.wait_for(
            lambda: run.state()["total"] == 1013 and not run.state()["indexing"],
            30,
            "batch indexing",
        )
        c.call("filter", {"folder": str(batch)})
        key("ctrl+a")
        s.require(len(run.state()["selection"]) == 1001, "Wrong batch folder")
        key("Home")
        key("ctrl+a")
        move(*cell(0))
        ctrl_click()
        key("x")
        s.require(run.state()["pending_bulk"] == 1000, "Missing batch confirmation")
        move(*cell(1))
        ctrl_click()
        move(*cell(0))
        ctrl_click()
        s.require(len(run.state()["selection"]) == 1000, "Wrong replacement size")
        key("Return")
        s.require(
            run.state()["pending_bulk"] is None
            and run.state()["notice"].startswith("Selection changed"),
            "A changed selection passed the old confirmation",
        )
        key("ctrl+a")
        key("s")
        key("shift+p")
        s.require(run.state()["pending_bulk"] == 1001, "Survey bypassed confirmation")
        key("Escape")
        s.require(run.state()["pending_bulk"] is None, "Escape did not cancel")
        key("shift+p")
        key("Return")

        def batch_flags():
            return [
                photo["flag"]
                for offset in (0, 1000)
                for photo in c.call(
                    "library_list",
                    {"scope": "filtered", "limit": 1000, "offset": offset},
                )["photos"]
            ]

        after = batch_flags()
        s.require(
            after.count("Pick") == 1 and after.count("Reject") == 1000,
            "Survey did not apply exactly one confirmed batch",
        )
        key("ctrl+z")
        s.require(batch_flags() == ["None"] * 1001, "A cancelled edit changed flags")
        record(
            "Large decisions check exact membership, allow cancellation and undo together"
        )
        run.durable()
        c.call("quit")
        run.finish()
        for path, expected in originals.items():
            s.require(
                (s.digest(path), path.stat().st_mtime_ns) == expected,
                f"Original changed: {path.name}",
            )
        record("All original photo bytes and modification times remain unchanged")
    except Exception:
        if run and hasattr(run, "client"):
            report["pointer"] = xd("getmouselocation", "--shell")
            report["window_geometry"] = xd("getwindowgeometry", "--shell", window)
            (root / "failure-state.json").write_text(
                json.dumps(run.state(), indent=2) + "\n"
            )
            if shutil.which("magick"):
                subprocess.run(
                    ["magick", "import", "-window", window, str(root / "failure.png")],
                    env=env,
                    timeout=10,
                    check=False,
                )
        raise
    finally:
        if run and hasattr(run, "process"):
            run.abort()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/shadowroom")
    parser.add_argument("--output")
    args = parser.parse_args()
    root = (
        pathlib.Path(args.output).resolve()
        if args.output
        else pathlib.Path(tempfile.mkdtemp(prefix="shadowroom-review-context-"))
    )
    if args.output:
        root.mkdir(parents=True, exist_ok=False)
    report = {"result": "RUNNING", "checks": [], "session": str(root)}
    began = time.monotonic()
    try:
        exercise(args, root, report)
        report["result"] = "PASS"
    except Exception as error:  # noqa: BLE001
        report.update(result="FAIL", failure=str(error))
        (root / "failure.txt").write_text(traceback.format_exc())
        print("FAIL " + str(error), flush=True)
    report["elapsed_seconds"] = time.monotonic() - began
    path = root / "report.json"
    path.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({"result": report["result"], "report": str(path)}), flush=True)
    return 0 if report["result"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
