#!/usr/bin/env python3
"""Time Group Bursts clicks to the actual group badge on a private X11 display.

Use a fresh output directory and a dedicated 1920 × 1200 display for XTEST.
The 256 synthetic photos form one burst. Warm the hashes before timing and
alternate shorter and longer pauses than the background coalescing window.
"""

import argparse
import ctypes as ct
import hashlib
import importlib.util
import time
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "rename_bench", Path(__file__).with_name("native-rename-benchmark.py")
)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
require, wait_for = fixture.require, fixture.wait_for


def measure(app, samples):
    x = app.x
    x.focus(app.window)
    x.x.XGetInputFocus.argtypes = [ct.c_void_p, ct.POINTER(ct.c_ulong), ct.POINTER(ct.c_int)]
    sample = fixture.window.reader(app)

    def badge():
        # The first thumbnail's full "1/256" badge, away from the toolbar.
        return sample((389, 253, 58, 18))

    def warm():
        state = app.state()
        analysis = state["similarity_analysis"]
        return state["group_count"] == 1 and analysis["visited"] == 256 and not analysis["pending"]

    off = badge()
    app.client.call("group", {"mode": "burst"})
    wait_for(warm, 60, "warm hashes", 0.1)
    time.sleep(0.8)
    on = badge()
    require(off != on, "Missing visible burst badge")
    require(app.state()["similarity_analysis"]["errors"] == 0, "Failed preview analysis")
    app.client.call("group", {"mode": "off"})
    wait_for(lambda: badge() == off, 4, "removed badge", 0.001)
    time.sleep(0.5)
    results = {
        "badge_sha256": hashlib.sha256(on).hexdigest(),
        "off_sha256": hashlib.sha256(off).hexdigest(),
        "paused_on_ms": [],
        "quick_on_ms": [],
        "off_ms": [],
    }
    for i in range(samples + 1):
        for turn_on, target in [(True, on), (False, off)]:
            x.motion(939, 65)
            time.sleep((0.118, 0.146, 0.161, 0.137)[i % 4])
            focus = ct.c_ulong()
            x.x.XGetInputFocus(x.d, ct.byref(focus), ct.byref(ct.c_int()))
            require(focus.value == app.window and app.process.poll() is None, "Lost private window")
            require(badge() != target, "Stale group badge before click")
            clicked = x.button(1, True)
            x.button(1, False)
            wait_for(lambda target=target: badge() == target, 4, "correct group badge pixels", 0.001)
            elapsed = round((time.monotonic_ns() - clicked) / 1e6, 3)
            state = app.state()
            require(state["group_count"] == int(turn_on), "Incorrect group count")
            require(state["grouping"] == ("burst" if turn_on else "off"), "Incorrect grouping mode")
            if i:
                key = ("paused_on_ms" if i % 2 else "quick_on_ms") if turn_on else "off_ms"
                results[key].append(elapsed)
            x.motion(930, 841)
            if not turn_on and i % 2 == 0:
                time.sleep(0.60)
            else:
                time.sleep((0.132, 0.154, 0.168, 0.145)[i % 4])
    x.key("Control_L", True)
    x.key("q", True)
    x.key("q", False)
    x.key("Control_L", False)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--private-display", required=True, help="Dedicated X11 display for XTEST")
    parser.add_argument("--samples", type=int, default=10)
    parser.set_defaults(selection=256, total=256, occupied=0)
    args = parser.parse_args()
    require(args.samples >= 2, "Need both quick and paused samples")
    fixture.run_private(args, lambda app, _: measure(app, args.samples))


if __name__ == "__main__":
    main()
