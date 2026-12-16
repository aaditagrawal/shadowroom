#!/usr/bin/env python3
"""Measure key press to first changed window pixels on private rootful Xwayland.

Use a directory of twelve distinct, high-resolution landscape JPEGs. This
records timings for the app window only, including X11 readback. Physical
display scan-out and the time to a fully refined image are separate costs.
"""

import argparse
import ctypes as ct
import hashlib
import importlib.util
import json
import shutil
import time
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "responsiveness", Path(__file__).with_name("native-responsiveness.py")
)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load the frame trace driver")
driver = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(driver)
require = driver.require

# Inside the photo in Review, and across the first row's selection borders
# in Catalog. The driver fixes scale to 1 and the window to 1440 by 900.
PHOTO = (628, 331, 164, 112)
BORDERS = (226, 154, 910, 12)


class XImage(ct.Structure):
    """Xlib XImage fields through bits_per_pixel."""

    _fields_ = [
        ("width", ct.c_int),
        ("height", ct.c_int),
        ("xoffset", ct.c_int),
        ("format", ct.c_int),
        ("data", ct.c_void_p),
        ("byte_order", ct.c_int),
        ("bitmap_unit", ct.c_int),
        ("bitmap_bit_order", ct.c_int),
        ("bitmap_pad", ct.c_int),
        ("depth", ct.c_int),
        ("bytes_per_line", ct.c_int),
        ("bits_per_pixel", ct.c_int),
    ]


def reader(app):
    xlib = app.x.x
    xlib.XGetImage.restype = ct.POINTER(XImage)
    xlib.XGetImage.argtypes = [
        ct.c_void_p,
        ct.c_ulong,
        ct.c_int,
        ct.c_int,
        ct.c_uint,
        ct.c_uint,
        ct.c_ulong,
        ct.c_int,
    ]
    xlib.XDestroyImage.argtypes = [ct.POINTER(XImage)]
    xlib.XDestroyImage.restype = ct.c_int

    def sample(rect):
        _, _, width, height = rect
        image = xlib.XGetImage(app.x.d, app.window, *rect, 0xFFFFFFFF, 2)  # ZPixmap
        require(image, "XGetImage failed on the private window")
        try:
            info = image.contents
            require(
                info.data
                and info.width == width
                and info.height == height
                and info.bits_per_pixel == 32
                and info.bytes_per_line == width * 4,
                "Expected tightly packed 32-bit pixels",
            )
            return ct.string_at(info.data, height * width * 4)
        finally:
            xlib.XDestroyImage(image)

    return sample


def tap_gap_ms(scenario, index, vary):
    # Vary the phase relative to a display refresh. Both the even and odd
    # offsets average zero so Fit and Full keep their usual mean spacing.
    offsets = (-39, 11, 25, -17, -6, 34, 16, -28, -23, 4, 27, -4)
    base = 410 if scenario == "zoom" else 290
    return base + (offsets[index % len(offsets)] if vary else 0)


def measure(app, sample, scenario, key, index):
    zoom = scenario == "zoom"
    rect = BORDERS if scenario == "grid" else PHOTO
    app.x.focus(app.window)
    state = app.state()
    before = sample(rect)
    symbol = app.keysym(key)
    sent = unchanged = app.x.key(symbol, True)
    release_at = sent + 12_000_000
    released = False
    try:
        while True:
            if not released and time.monotonic_ns() >= release_at:
                app.x.key(symbol, False)
                released = True
            pixels = sample(rect)
            observed = time.monotonic_ns()
            if pixels != before:
                break
            require(observed - sent < 1_500_000_000, f"No change for {scenario} {key}")
            unchanged = observed
            time.sleep(0.0016)
    finally:
        if not released:
            time.sleep(max(0, (release_at - time.monotonic_ns()) / 1e9))
            app.x.key(symbol, False)
    gap_ms = tap_gap_ms(scenario, index, app.args.vary_gaps)
    time.sleep(max(0.13, gap_ms / 1000 - (time.monotonic_ns() - sent) / 1e9))
    after = app.state()
    if zoom:
        require(state["zoom"] != after["zoom"], "Zoom did not change")
    else:
        expected = state["selected_index"] + (1 if key == "right" else -1)
        require(after["selected_index"] == expected, "Unexpected selection")
    return {
        "scenario": scenario,
        "key": key,
        "sent": sent,
        "gap_ms": gap_ms,
        "nochange_ms": round((unchanged - sent) / 1e6, 3),
        "changed_ms": round((observed - sent) / 1e6, 3),
    }


def exercise(app):
    sample = reader(app)
    app.mcp.call("view", {"mode": "loupe"})
    app.mcp.call("zoom", {"mode": "fit"})
    app.mcp.call("select", {"index": 2})
    app.settle(2)
    # Warm Full and return to Fit before the timed toggles.
    for _ in range(2):
        app.tap("z", gap=0.45)
        app.settle(1.5)
    require(app.state()["zoom"] == "fit", "Warmup did not return to Fit")
    rows = [measure(app, sample, "zoom", "z", i) for i in range(24)]
    require(app.state()["zoom"] == "fit", "Zoom did not return to Fit")
    app.settle()
    for _ in range(2):
        for key in ["right"] * 9 + ["left"] * 9:
            rows.append(measure(app, sample, "loupe", key, len(rows)))
    app.mcp.call("view", {"mode": "grid"})
    app.mcp.call("select", {"index": 0})
    app.settle(2)
    for _ in range(3):
        for key in ["right"] * 4 + ["left"] * 4:
            rows.append(measure(app, sample, "grid", key, len(rows)))
    return rows


def check_paints(trace, rows):
    # A draw for event dispatch can be presented later. Check that a paint
    # followed the injected key before accepting a pixel difference.
    events, handled, visible, dispatch = driver.load_trace(trace)
    frames = sorted(visible + dispatch, key=lambda f: f["render_start"])
    for row in rows:
        sent = row["sent"]
        end = sent + (row["changed_ms"] + 0.001) * 1e6
        event = next(
            (e for e in events if sent <= e["t"] <= end and e["kind"] == "key"), None
        )
        if event is None or event["detail"] != row["key"]:
            raise AssertionError("Missing or unexpected key")
        frame = next((f for f in frames if f["render_start"] >= event["t"]), None)
        if frame is None or frame["painted"] > end:
            raise AssertionError("Pixels changed before a corresponding paint")
        row["dispatch"] = not frame.get("presented", True)
        row["paint_ms"] = round((frame["painted"] - sent) / 1e6, 3)
        row["delivery_ms"] = round((event["t"] - sent) / 1e6, 3)
        row["render_ms"] = round((frame["painted"] - frame["render_start"]) / 1e6, 3)
        # A pre-dispatch draw may precede delivery. End the handler interval
        # at the deferred completion stamp, before the first subsequent draw.
        done = next(
            (t for t in handled if event["t"] <= t <= frame["render_start"]), None
        )
        if done is not None:
            row["handler_ms"] = round((done - event["t"]) / 1e6, 3)
            row["wait_for_draw_ms"] = round((frame["render_start"] - done) / 1e6, 3)
        if "cpu_ns" in frame:
            row["draw_cpu_ms"] = round(frame["cpu_ns"] / 1e6, 3)


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--photos", type=Path, required=True)
    parser.add_argument(
        "--vary-gaps",
        action="store_true",
        help="vary intervals in a repeatable sequence with the same mean",
    )
    parser.add_argument(
        "--output", type=Path, required=True, help="new directory for timings and trace"
    )
    parser.set_defaults(copies=1, reduce_motion=1, memory_mb=512, settle=0.56)
    args = parser.parse_args()
    photos = [
        p
        for p in args.photos.iterdir()
        if p.is_file() and p.suffix.lower() in driver.PHOTO_SUFFIXES
    ]
    if len(photos) != 12 or any(
        p.suffix.lower() not in (".jpg", ".jpeg") for p in photos
    ):
        parser.error("Supply a directory of exactly twelve JPEGs")
    originals = {p: sha256(p) for p in photos}
    if len(set(originals.values())) != len(photos):
        parser.error("Use distinct photos so each key press changes the visible image")
    app = driver.Driver(args)
    app.out.chmod(0o700)
    try:
        app.prepare()
        require(app.photo_count == 12, "Photo count changed during setup")
        app.start_x()
        app.launch()
        rows = exercise(app)
    finally:
        try:
            app.quit()
        finally:
            app.stop_x()
            session = app.out / "session"
            if session.exists():
                shutil.rmtree(session)
    require(app.app.returncode == 0, "Shadowroom exited with an error")
    require(app.originals_intact(), "Source photo metadata changed")
    require(
        all(sha256(p) == digest for p, digest in originals.items()),
        "Source bytes changed",
    )
    check_paints(app.out / "trace.jsonl", rows)
    results = {}
    for label in ("grid", "loupe", "zoom"):
        values = [r["changed_ms"] for r in rows if r["scenario"] == label]
        results[label] = driver.summary(values)
        print(label, "ms", results[label])
    report = {
        "binary_sha256": sha256(app.binary),
        "vary_gaps": args.vary_gaps,
        "window_px": driver.WINDOW,
        "refresh_hz": app.refresh_hz,
        "verified": True,
        "samples": rows,
        "summary_ms": results,
    }
    (app.out / "result.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
