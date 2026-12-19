#!/usr/bin/env python3
"""Time Folder picker and command palette Enter to matching rows on private X11.

Use a fresh output directory, a dedicated 1920 × 1200 XTEST display at 1×,
and a filesystem supporting hard links. Never pass a personal display.
The generated files are warm in the OS cache. The first pass records target
pixels. Timings include X11 readback and exclude physical display scan-out.
"""

import argparse
import ctypes as ct
import hashlib
import importlib.util
import os
import time
from functools import partial
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "fixture", Path(__file__).with_name("native-rename-benchmark.py")
)
if spec is None or spec.loader is None:
    raise ImportError("Cannot load the native benchmark fixture")
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
require, wait_for = fixture.require, fixture.wait_for


def run(app, args):
    root = args.output.resolve()
    gallery = root / "home/gallery"
    dense = gallery / "roll-256"
    gallery.mkdir()
    for i in range(512):
        (gallery / f"roll-{i:03}").mkdir()
    for i in range(32):
        (dense / f"DCIM-{i:02}").mkdir()
    for i in range(16000):
        os.link(root / "seed-0.bmp", dense / f"image-{i:06}.bmp")
    (root / "config/user-dirs.dirs").write_text('XDG_PICTURES_DIR="$HOME/gallery"\n')
    x = app.x
    x.focus(app.window)
    x.x.XGetInputFocus.argtypes = [
        ct.c_void_p,
        ct.POINTER(ct.c_ulong),
        ct.POINTER(ct.c_int),
    ]
    sample = fixture.window.reader(app)

    def key(symbol, ctrl=False):
        focus = ct.c_ulong()
        x.x.XGetInputFocus(x.d, ct.byref(focus), ct.byref(ct.c_int()))
        require(
            focus.value == app.window and app.process.poll() is None,
            "Lost private window",
        )
        if ctrl:
            x.key("Control_L", True)
        sent = x.key(symbol, True)
        x.key(symbol, False)
        if ctrl:
            x.key("Control_L", False)
        return sent

    def picker(path, count):
        state = app.state()["folder_picker"]
        return (
            state
            and not state["loading"]
            and not state["error"]
            and state["directory"] == str(path)
            and len(state["entries"]) == count
        )

    def selected():
        state = app.state()
        return (
            not state["overlays"]["palette"]
            and state["filtered_count"] == 500
            and (state["folder"] or "").endswith("/other-0042")
        )

    timings = {"picker_ms": [], "catalog_ms": []}
    targets = {}
    for i in range(args.samples + 1):
        for name, text, rect in [
            ("picker", "roll-256", (566, 290, 88, 58)),
            ("catalog", "other-0042", (234, 53, 304, 26)),
        ]:
            if name == "picker":
                key("o", ctrl=True)
                wait_for(lambda: picker(gallery, 512), 5, "initial picker")
                key("l", ctrl=True)
                key("a", ctrl=True)
                done = partial(picker, dense, 32)
            else:
                key("k", ctrl=True)
                wait_for(lambda: app.state()["overlays"]["palette"], 5, "command palette")
                done = selected
            for char in text:
                key("minus" if char == "-" else char)
                time.sleep(0.014)
            time.sleep(0.2)
            if i:
                require(sample(rect) != targets[name], "Result already visible")
            sent = key("Return")
            if i:
                wait_for(
                    lambda rect=rect, target=targets[name]: sample(rect) == target,
                    5,
                    "matching pixels",
                    0.002,
                )
                timings[name + "_ms"].append(round((time.monotonic_ns() - sent) / 1e6, 3))
            wait_for(done, 5, "correct folder")
            time.sleep(0.2)
            if not i:
                targets[name] = sample(rect)
            require(sample(rect) == targets[name], "Result changed after measurement")
            if name == "picker":
                key("Escape")
            else:
                app.client.call(
                    "filter",
                    {
                        "filter": "all",
                        "folder": f"folder-tree:{root / 'originals/Shoot'}",
                        "min_rating": 0,
                    },
                )
                wait_for(lambda: app.state()["filtered_count"] == 2024, 5, "original scope")
            time.sleep(0.18)
    key("q", ctrl=True)
    hashes = {name + "_sha256": hashlib.sha256(buf).hexdigest() for name, buf in targets.items()}
    return {**hashes, **timings}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--private-display", required=True, help="Dedicated X11 display for XTEST")
    parser.add_argument("--samples", type=int, default=5)
    parser.set_defaults(selection=1000, total=32000, occupied=1024)
    args = parser.parse_args()
    os.environ["SHADOWROOM_FILE_CHOOSER"] = "builtin"
    fixture.run_private(args, lambda app, _: run(app, args))


if __name__ == "__main__":
    main()
