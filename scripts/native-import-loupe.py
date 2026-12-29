#!/usr/bin/env python3
"""Exercise read-only Import previews with XTEST and an isolated Linux profile."""

import argparse
import importlib.util
import json
import os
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/shadowroom")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve() if args.output else Path(tempfile.mkdtemp())
    if args.output:
        root.mkdir(exist_ok=False, parents=True)
    tool = s.xdotool_path(None)
    s.require(tool and os.environ.get("DISPLAY"), "Private X11 and xdotool required")
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    for key in ("config", "cache", "data", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    config = root / "config/shadowroom"
    config.mkdir(parents=True)
    card = root / "Originals"
    library = root / "Library"
    card.mkdir()
    library.mkdir()
    (config / "settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "ingest_library_root": str(library),
                "ingest_folder_template": "",
                "ingest_file_template": "{original}",
                "memory_budget_mb": 512,
                "ingest_include_videos": True,
            }
        )
    )
    # Only the companion has pixels. The RAW's TIFF header supplies a camera
    # and different dimensions, so the panel must read the scanned original.
    model = b"Atlas Camera\0"
    header = b"II*\0" + struct.pack("<IH", 8, 3)
    for tag, value in [(256, 6384), (257, 4256)]:
        header += struct.pack("<HHII", tag, 4, 1, value)
    header += struct.pack("<HHIII", 272, 2, len(model), 50, 0)
    (card / "A.ORF").write_bytes(header + model)
    subprocess.run(
        ["magick", "-size", "3200x2400", "gradient:navy-orange", str(card / "A.JPG")],
        check=True,
    )
    (card / "B.MOV").write_bytes(b"Clip without thumbnail")
    for i in range(30):
        s.bmp(card / f"C{i:02d}.bmp", 96, 72, i)
    (card / "D.JPG").write_bytes(b"Unreadable photograph")
    for path in card.iterdir():
        os.utime(path, (1780806645, 1780806645))

    def originals():
        return {p: (s.digest(p), p.stat().st_mtime_ns) for p in card.iterdir()}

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
        xd("key", "--clearmodifiers", "--delay", 50, *keys)

    def click(x, y, count=1):
        xd("mousemove", "--window", window, x, y)
        xd("click", "--repeat", count, "--delay", 70, 1)

    def capture(name):
        time.sleep(0.2)
        subprocess.run(
            ["magick", "import", "-window", window, str(root / (name + ".png"))],
            check=True,
            env=env,
            timeout=8,
        )

    def right_panel(name):
        capture(name)
        pixels = subprocess.check_output(
            [
                "magick",
                str(root / (name + ".png")),
                "-gravity",
                "East",
                "-crop",
                "280x700+0+0",
                "+repage",
                "-colorspace",
                "Gray",
                "-negate",
                "-resize",
                "250%",
                "png:-",
            ],
            timeout=15,
        )
        return (
            subprocess.check_output(
                ["tesseract", "stdin", "stdout", "--psm", "6"],
                input=pixels,
                timeout=20,
            )
            .decode()
            .lower()
        )

    def page():
        return run.state()["layout"]["import"]

    def preview(**expected):
        def matches():
            current = page()["preview"]
            return current and all(current[k] == v for k, v in expected.items())

        s.wait_for(matches, 60, f"preview {expected}")

    def grid():
        s.wait_for(lambda: page()["preview"] is None, 5, "back to the Import grid")

    run = ext.Run.__new__(ext.Run)
    try:
        ext.Run.__init__(run, Path(args.binary).resolve(), env, root, 1)
        window = s.wait_for(
            lambda: xd(
                "search", "--onlyvisible", "--pid", run.process.pid
            ).splitlines()[0],
            10,
            "own X11 window",
        )
        xd("windowfocus", "--sync", window)
        xd("windowsize", "--sync", window, 1280, 880)
        run.client.call("ingest_scan", {"path": str(card)})
        s.wait_for(
            lambda: page()["shown"] == 33 and page()["time_days"], 10, "mixed scan"
        )
        capture("grid")
        selected = set(page()["selected_ids"])
        click(555, 207, 2)
        preview(filename="A.ORF", ready=True, zoom=None, properties=True)
        info = right_panel("fit")
        s.require("atlas" in info and "6384" in info, f"Missing RAW properties: {info}")
        s.require(card.name.lower() in info, f"Source folder clipped: {info}")
        click(790, 402)
        preview(ready=True, zoom=1)
        capture("detail")
        previous = page()["preview"]["pan"]
        key("ctrl+comma")
        s.wait_for(
            lambda: run.state()["overlays"]["preferences"], 5, "settings over preview"
        )
        key("Escape")
        s.wait_for(
            lambda: not run.state()["overlays"]["preferences"], 5, "dismiss settings"
        )
        preview(filename="A.ORF", ready=True, zoom=1, pan=previous)
        s.require(set(page()["selected_ids"]) == selected, "settings changed checks")
        xd("mousedown", 1)
        xd("mousemove", "--window", window, 890, 490)
        xd("mouseup", 1)
        s.wait_for(
            lambda: page()["preview"]["pan"] != previous, 5, "drag to pan the detail"
        )
        preview(zoom=1)
        key("equal")
        preview(zoom=1.25)
        key("i")
        preview(properties=False, zoom=1.25)
        key("z", "Right")
        preview(filename="B.MOV", available=False, zoom=None, properties=False)
        click(1217, 67)  # Properties
        preview(properties=True)
        info = right_panel("clip")
        s.require(
            "atlas" not in info and "modified" in info, f"Stale properties: {info}"
        )
        print("PASS original properties, panel toggle, navigation and file time")
        key("Escape")
        grid()
        s.require(set(page()["selected_ids"]) == selected, "navigation changed checks")
        click(826, 67)  # Preview, left of Import from Folder and Deep Check.
        preview(filename="B.MOV", available=False)
        click(257, 67)
        grid()
        print("PASS double-click, paired JPEG, 100%, zoom steps and video fallback")
        # Keep New and Photos active together, skipping the interleaved clip.
        click(322, 111)
        s.wait_for(lambda: page()["new_only"], 5, "New")
        click(509, 111)
        s.wait_for(lambda: page()["media"] == "photos", 5, "Photos")
        key("Home", "Return", "Right")
        preview(filename="C00.bmp", position=1, ready=True)
        focused = page()["focused_id"]
        key("space")
        s.wait_for(
            lambda: set(page()["selected_ids"]) == selected - {focused},
            5,
            "toggle only the current check",
        )
        key("End")
        s.wait_for(lambda: page()["preview"]["error"], 12, "unreadable source message")
        capture("unreadable")
        xd("windowsize", "--sync", window, 560, 520)
        preview(properties=False)
        key("i")
        preview(properties=True)
        capture("narrow")
        key("i")
        preview(properties=False)
        xd("windowsize", "--sync", window, 1280, 880)
        s.wait_for(lambda: page()["columns"] == 2, 5, "wide layout")
        key("Left", "Escape")
        grid()
        s.wait_for(
            lambda: page()["scroll_offset"] < 0, 5, "reveal the last previewed row"
        )
        scrolled = page()["scroll_offset"]
        key("Return")
        preview(filename="C29.bmp", ready=True)
        key("Escape")
        grid()
        s.require(
            page()["scroll_offset"] == scrolled, "grid jumped after closing preview"
        )
        s.require(
            set(page()["selected_ids"]) == selected - {focused}, "lost hidden check"
        )
        s.require(run.state()["total"] == 0, "preview indexed a catalog photo")
        key("Return")
        preview(filename="C29.bmp")
        key("ctrl+q")
        run.finish()
        s.require(
            originals() == before and not list(library.rglob("*")), "changed the files"
        )
        print(
            "PASS filtered navigation, checks, errors, grid position, Ctrl+Q and originals"
        )
    except Exception:
        if hasattr(run, "process"):
            run.abort()
        raise


if __name__ == "__main__":
    main()
