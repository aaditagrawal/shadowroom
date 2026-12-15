#!/usr/bin/env python3
"""Exercise the shared Catalog and Import thumbnail size on isolated X11."""

import argparse
import importlib.util
import json
import os
import shutil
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
    for name in (
        "home",
        "tmp",
        "runtime",
        "config/shadowroom",
        "catalog",
        "card",
        "library",
    ):
        (root / name).mkdir(mode=0o700, parents=True)
    catalog, card, library = (root / name for name in ("catalog", "card", "library"))
    (root / "config/shadowroom/settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "view_mode": "grid",
                "grouping_mode": "off",
                "ingest_library_root": str(library),
            }
        )
    )
    count = 80
    for i in range(count):
        source = catalog / f"catalog-{i:02}.bmp"
        s.bmp(source, 128, 84, i)
        shutil.copyfile(source, card / f"card-{i:02}.bmp")

    def originals():
        return {
            p: (s.digest(p), p.stat().st_mtime_ns)
            for folder in (catalog, card)
            for p in folder.iterdir()
        }

    before = originals()
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], text=True, env=tenv, timeout=8
        ).strip()

    runs = []

    def launch():
        app = ext.Run.__new__(ext.Run)
        runs.append(app)
        ext.Run.__init__(app, binary, env, root, len(runs))
        window = xd("search", "--onlyvisible", "--pid", app.process.pid).splitlines()[0]
        s.require(xd("getwindowpid", window) == str(app.process.pid), "Wrong window")
        xd("windowfocus", "--sync", window)
        xd("windowsize", "--sync", window, 1600, 1000)
        return app, window

    def key(*keys):
        s.require(xd("getwindowfocus") == window, "Private window lost focus")
        xd("key", "--clearmodifiers", "--delay", 50, *keys)

    def move(x, y):
        xd("mousemove", "--window", window, round(x), round(y))

    def wheel(button, control=False):
        move(800, 420)
        if control:
            xd("keydown", "Control_L")
        try:
            xd("click", button)
        finally:
            if control:
                xd("keyup", "Control_L")

    def layout():
        return run.state()["layout"]

    def step(value):
        return s.wait_for(
            lambda: box if (box := layout())["grid_size_step"] == value else None,
            5,
            f"thumbnail size {value}",
        )

    def slider():
        return s.wait_for(
            lambda: layout().get("thumbnail_slider"), 5, "visible size track"
        )

    def point(track, value):
        left, top, width, height = track
        return left + 6 + (width - 12) * value / 16, top + height / 2

    def click_step(value):
        move(*point(slider(), value))
        xd("click", 1)
        step(value)

    def grid(importing, initial):
        name = "Import" if importing else "Catalog"

        def offset():
            state = run.state()
            if importing:
                return state["layout"]["import"]["scroll_offset"]
            return state["catalog_scroll"]["offset"]

        def metrics(box):
            if importing:
                return box["import"]["columns"], box["import"]["row_height"]
            return box["grid_columns"], box["grid_row_height"]

        # Wheel events over the photo well scroll unless Ctrl is down.
        step(initial)
        previous = offset()
        wheel(5)
        s.wait_for(lambda: offset() < previous, 5, f"ordinary {name} scroll")
        s.require(layout()["grid_size_step"] == initial, "Wheel changed size")
        wheel(4, control=True)
        step(initial + 1)
        wheel(5, control=True)
        step(initial)

        click_step(5)
        for direction, value in ((-1, 4), (1, 5)):
            left, top, width, height = slider()
            edge = left if direction < 0 else left + width
            move(edge + 10 * direction, top + height / 2)
            xd("click", 1)
            step(value)
        for chord, value in (
            ("ctrl+equal", 6),
            ("ctrl+shift+equal", 7),
            ("ctrl+minus", 6),
        ):
            key(chord)
            step(value)

        # Read the in-progress drag at each detent, before mouseup. A release
        # treated as another click cannot pass for a working drag.
        click_step(0)
        key("ctrl+minus")
        track = slider()
        first_columns, first_height = metrics(step(0))
        columns, height = first_columns, first_height
        move(*point(track, 0))
        xd("mousedown", 1)
        try:
            for value in range(1, 17):
                move(*point(track, value))
                next_columns, next_height = metrics(step(value))
                s.require(
                    0 < next_columns <= columns and next_height > height,
                    f"{name} step {value} changed {(columns, height)} to {(next_columns, next_height)}",
                )
                columns, height = next_columns, next_height
            for value in (8, 0, 16):
                move(*point(track, value))
                step(value)
        finally:
            xd("mouseup", 1)
        key("ctrl+equal")
        step(16)
        s.require(columns < first_columns, f"{name} columns did not adapt")
        print(
            f"PASS {name} wheel, shortcuts, buttons and drag through 17 sizes ({first_columns} to {columns} columns)"
        )

    def open_card():
        run.client.call("ingest_scan", {"path": str(card)})
        s.wait_for(
            lambda: (
                (p := layout().get("import"))
                and p["shown"] == count
                and p["time_days"]
                and p["visible_rows"]
            ),
            20,
            "Import grid",
        )

    def checked_and_highlighted():
        p = layout()["import"]
        return set(p["selected_ids"]), set(p["highlighted_ids"]), p["focused_id"]

    def catalog_selection():
        state = run.state()
        return set(state["selection"]), state["selected_id"]

    try:
        run, window = launch()
        s.require(run.state()["total"] == 0, "Private catalog required")
        run.client.call("import", {"path": str(catalog)})
        s.wait_for(
            lambda: (state := run.state())["total"] == count and not state["indexing"],
            20,
            "private Catalog",
        )
        run.client.call("view", {"mode": "grid"})
        chosen = [
            p["id"] for p in run.client.call("library_list", {"limit": 3})["photos"]
        ]
        run.client.call("select", {"ids": chosen})
        selected = (set(chosen), chosen[0])
        # Indexing can finish before GPUI paints the first row and registers
        # the grid's wheel handler, especially in a nested compositor.
        s.wait_for(lambda: run.state()["catalog_scroll"]["visible_rows"], 5, "Catalog grid")
        grid(False, 8)
        click_step(11)
        s.require(catalog_selection() == selected, "Catalog zoom changed selection")

        open_card()
        key("Home", "shift+Right", "shift+Right", "space")
        s.wait_for(
            lambda: len(layout()["import"]["selected_ids"]) == count - 3,
            5,
            "three omitted photos",
        )
        selection = checked_and_highlighted()
        s.require(len(selection[1]) == 3, "Expected a highlighted range")
        grid(True, 11)
        click_step(7)
        s.require(
            checked_and_highlighted() == selection,
            "Import zoom changed checks or focus",
        )
        key("g")
        s.wait_for(lambda: "import" not in layout(), 5, "Catalog tab")
        step(7)
        s.require(
            catalog_selection() == selected, "Import modified the Catalog selection"
        )
        click_step(10)
        key("m")
        s.wait_for(lambda: layout().get("import"), 5, "return to Import")
        step(10)
        s.require(
            checked_and_highlighted() == selection,
            "Switching tabs lost Import selection",
        )
        print(
            "PASS shared sizing preserves Catalog selection and Import checks, focus and range"
        )

        key("j")
        s.wait_for(lambda: layout()["import"]["active_field"] == 3, 5, "job field")
        xd("type", "--clearmodifiers", "--delay", 35, "Album")
        key("ctrl+equal")
        wheel(4, control=True)
        field = layout()["import"]
        s.require(
            field["active_field"] == 3
            and field["active_text"] == "Album"
            and layout()["grid_size_step"] == 10,
            "The Job field passed a zoom gesture through to the grid",
        )
        key("Escape", "Return")
        s.wait_for(
            lambda: (p := layout()["import"]["preview"]) and p["ready"],
            12,
            "photo preview",
        )
        wheel(4, control=True)
        s.wait_for(
            lambda: layout()["import"]["preview"]["zoom"] is not None, 5, "image zoom"
        )
        key("ctrl+equal")
        s.require(
            layout()["grid_size_step"] == 10, "Zooming the preview resized thumbnails"
        )
        key("Escape")
        s.wait_for(lambda: layout()["import"]["preview"] is None, 5, "Import grid")
        s.require(
            checked_and_highlighted()[0] == selection[0], "Preview changed checks"
        )
        print("PASS text input and preview zoom keep the shared thumbnail size")

        click_step(13)
        key("ctrl+q")
        run.finish()
        run, window = launch()
        s.wait_for(
            lambda: run.state()["total"] == count, 15, "private Catalog after restart"
        )
        step(13)
        open_card()
        step(13)
        key("ctrl+q")
        run.finish()
        s.require(
            originals() == before and not list(library.iterdir()),
            "Source or library changed",
        )
        print(
            "PASS Ctrl+Q persists the exact size in both views without touching originals"
        )
    finally:
        for app in runs:
            if hasattr(app, "process"):
                app.abort()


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
        else Path(tempfile.mkdtemp(prefix="shadowroom-thumbnail-size-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
    exercise(args.binary.resolve(), root)


if __name__ == "__main__":
    main()
