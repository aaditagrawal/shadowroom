#!/usr/bin/env python3
"""Measure Review, zoom, Compare and Survey on a dedicated 1920 × 1200 X11 display.

Run each build in a new output directory. Pass --seeds with eight 5184 × 3888
synthetic landscape JPEGs to repeat a trial, or install ImageMagick to make
them. The app sees 40 independent copies in a fresh catalog. Source file pages
are warm. Never use a personal display. XTEST sends real keys and drags.

The first changed sample can be a fallback. The last changed sample is the
arrival of the final observed crop, including refinement. Neither timestamp
measures physical scan-out. The trace also records paint and drawing CPU.
"""

import argparse
import ctypes as ct
import importlib.util
import json
import os
import shutil
import struct
import subprocess
import time
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "fixture", Path(__file__).with_name("native-rename-benchmark.py")
)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
window = fixture.window
require, wait_for = fixture.require, fixture.wait_for
digest = fixture.bench.smoke.digest
now = time.monotonic_ns
COUNT = 40
REGIONS = {
    "loupe": [window.PHOTO],
    "grid": [window.BORDERS],
    "compare": [(377, 318, 130, 100), (859, 318, 130, 100)],
    "survey": [(250, 215, 857, 14), (250, 457, 857, 14)],
}


def generate(directory):
    """Make eight textured photographs with EXIF dimensions and fine detail."""
    directory.mkdir()
    tiff = b"II*\0" + struct.pack("<IH", 8, 3)
    for tag, value in [(256, 5184), (257, 3888), (274, 1)]:
        tiff += struct.pack("<HHII", tag, 4, 1, value)
    exif = b"Exif\0\0" + tiff + bytes(4)
    for i in range(8):
        jpeg = subprocess.check_output(
            [
                "magick",
                "-limit",
                "thread",
                "1",
                "-seed",
                str(4300 + i),
                "-size",
                "1296x972",
                "plasma:fractal",
                "-resize",
                "5184x3888!",
                "-attenuate",
                "0.12",
                "+noise",
                "Gaussian",
                "-colorspace",
                "sRGB",
                "-stroke",
                "#f8e8d0",
                "-strokewidth",
                "4",
                "-draw",
                f"line {300 + i * 11},300 4800,{3500 - i * 17}",
                "-strip",
                "-quality",
                "90",
                "jpg:-",
            ],
            timeout=120,
        )
        app1 = b"\xff\xe1" + struct.pack(">H", len(exif) + 2) + exif
        (directory / f"frame-{i:02}.jpg").write_bytes(jpeg[:2] + app1 + jpeg[2:])


def fixtures(root, seeds):
    if seeds is None:
        seeds = root / "seeds"
        generate(seeds)
    paths = sorted(p for p in seeds.iterdir() if p.suffix.lower() in {".jpg", ".jpeg"})
    require(
        len(paths) == 8 and len({digest(p) for p in paths}) == 8,
        "Need eight distinct JPEG seeds",
    )
    source = root / "photos"
    source.mkdir()
    for i in range(COUNT):
        path = source / f"frame-{i:04}.jpg"
        shutil.copyfile(paths[i % 8], path)
        stamp = 1_700_000_000 + 2 * i
        os.utime(path, (stamp, stamp))
    return source


def snapshot(source):
    return {p.name: (digest(p), p.stat().st_mtime_ns) for p in sorted(source.iterdir())}


def focused(app):
    x = app.x
    require(
        app.process.poll() is None
        and x.cardinal(app.window, "_NET_WM_PID") == app.process.pid,
        "Private window changed owners",
    )
    focus = ct.c_ulong()
    x.x.XGetInputFocus(x.d, ct.byref(focus), ct.byref(ct.c_int()))
    require(focus.value == app.window, "Private window lost keyboard focus")


def measure(app, ids, samples, root):
    x, call, read = app.x, app.client.call, window.reader(app)
    events = []
    full_samples = {}

    def cache():
        # The pipeline returns an empty snapshot when its try_lock is busy.
        stats = wait_for(
            lambda: (s := call("cache_stats"))["memory_budget_bytes"] and s,
            3,
            "preview statistics",
            0.01,
        )
        require(
            stats["peak_estimated_bytes"] <= stats["memory_budget_bytes"] == 512 << 20,
            "Preview budget exceeded",
        )
        require(not stats["errors"], f"Preview failures {stats['recent_errors']}")
        return stats

    def settle():
        wait_for(
            lambda: (s := cache())["queued"] == s["active"] == 0,
            20,
            "idle previews",
        )
        time.sleep(0.28)

    def state():
        s = app.state()
        require(not s["error"], f"Workspace error {s['error']}")
        return {
            k: s[k]
            for k in (
                "selected_id",
                "view",
                "reference_id",
                "zoom",
                "pan",
                "selection",
                "review_subset",
                "filtered_count",
            )
        }

    def act(
        label,
        key,
        view="loupe",
        *,
        idx=None,
        ref=None,
        zoom="fit",
        style="tap",
        direction=1,
        region=None,
        gap=0.27,
    ):
        focused(app)
        start = state()
        stats = cache()
        rects = REGIONS[region or view]

        def crop():
            return tuple(read(rect) for rect in rects)

        pan = style == "pan"
        if pan:
            left, top = (680, 325) if direction == 1 else (860, 439)
            x.motion(left, top)
            time.sleep(0.08)
            x.button(1, True)
            time.sleep(0.046)
        symbol = {
            "enter": "Return",
            "end": "End",
            "home": "Home",
            "left": "Left",
            "right": "Right",
            "shift-b": "b",
        }.get(key, key)
        duration = {"tap": 0.012, "hold": 1.07, "repeat": 0.364, "pan": 0.212}[style]
        check = (
            duration
            + gap
            + [0, 0.023, -0.018, 0.031, -0.009, 0.012, -0.022][len(events) % 7]
        )
        previous = before = crop()
        if key == "shift-b":
            x.key("Shift_L", True)

        def send(n):
            if pan:
                return x.motion(
                    left + 15 * n * direction, top + round(9.5 * n * direction)
                )
            return x.key(symbol, True)

        def release():
            if pan:
                return x.button(1, False)
            up = x.key(symbol, False)
            if key == "shift-b":
                x.key("Shift_L", False)
            return up

        sent = send(1)
        pressed, count = True, 1
        changes = []
        try:
            while True:
                elapsed = (now() - sent) / 1e9
                if style == "repeat":
                    if pressed and elapsed >= (count - 1) * 0.044 + 0.010:
                        released = release()
                        pressed = False
                    if not pressed and count < 9 and elapsed >= count * 0.044:
                        count += 1
                        send(count)
                        pressed = True
                elif pan and count < 12 and elapsed >= count * 0.016:
                    count += 1
                    send(count)
                elif pressed and elapsed >= duration:
                    released = release()
                    pressed = False
                pixels = crop()
                stamp = now()
                if pixels != previous:
                    changes.append(stamp)
                    previous = pixels
                require(elapsed < duration + 15, f"{label} failed to settle")
                if (
                    not pressed
                    and elapsed >= check
                    and changes
                    and stamp - changes[-1] > 115_000_000
                ):
                    after = cache()
                    if not after["active"] and not after["queued"]:
                        time.sleep(0.058)
                        if crop() == previous:
                            break
                    check = elapsed + 0.1
                time.sleep(0.0032)
        finally:
            if pressed:
                release()
        end = state()
        require(end["view"] == view, f"{label} opened the wrong view")
        if idx is not None:
            require(end["selected_id"] == ids[idx], f"{label} selected the wrong photo")
        reference = None if ref is None else ids[ref]
        require(end["reference_id"] == reference, f"{label} changed the reference")
        require(end["zoom"] == zoom, f"{label} zoom mismatch")
        if zoom == "full":
            texture = call("photo_get", {"id": end["selected_id"]})["display_texture"]
            require(
                texture
                and texture["kind"] == "Full"
                and (texture["width"], texture["height"]) == (5184, 3888),
                f"{label} did not display a full-resolution image",
            )
            # Keep one raw 164 × 112 XImage per zoomed position for comparing
            # decoder output. Repeating zoom or returning must match it exactly.
            position = (end["selected_id"], tuple(end["pan"][0]))
            if position not in full_samples:
                full_samples[position] = previous
                (root / f"{len(full_samples)}-{label}.ximage").write_bytes(previous[0])
            require(
                previous == full_samples[position], f"{label} rendered different pixels"
            )
        if pan:
            require(start["pan"] != end["pan"], "Photo did not move")
        if style in ("hold", "repeat"):
            require(
                direction
                * (ids.index(end["selected_id"]) - ids.index(start["selected_id"]))
                > 0,
                f"{label} did not move",
            )
        else:
            require(previous != before, f"{label} returned to the old image")
        events.append(
            {
                "label": label,
                "key": key,
                "style": style,
                "sent": sent,
                "released": released,
                "end": now(),
                "changes": changes,
                "before": start,
                "after": end,
                "reads": after["source_reads"] - stats["source_reads"],
                "decoded": after["decoded"] - stats["decoded"],
                "peak_estimated_bytes": after["peak_estimated_bytes"],
            }
        )
        print(
            f"{label} {(changes[0] - sent) / 1e6:.1f} → {(changes[-1] - sent) / 1e6:.1f} ms",
            flush=True,
        )
        return end

    x.motion(680, 325)
    settle()
    act("open_first", "enter", idx=0, gap=0.62)
    act("catalog_first", "g", "grid", idx=0)
    for _ in range(samples):
        act("open_warm", "enter", idx=0)
        act("review_next", "right", idx=1)
        act("review_prev", "left", idx=0)
        act("catalog_warm", "g", "grid", idx=0)
    act("review_reopen", "enter", idx=0)
    act("review_far", "end", idx=-1, gap=0.8)
    act("review_back", "home", idx=0, gap=0.6)
    call("select", {"id": ids[2]})
    settle()
    act("full_first", "z", idx=2, zoom="full", gap=1.25)
    act("fit_first", "z", idx=2, zoom="fit", gap=0.35)
    for _ in range(samples):
        act("full_warm", "z", idx=2, zoom="full", gap=0.44)
        act("fit_warm", "z", idx=2, zoom="fit", gap=0.35)
    act("full_before_pan", "z", idx=2, zoom="full", gap=0.48)
    for _ in range(samples):
        for direction in (1, -1):
            act("pan", "drag", idx=2, zoom="full", style="pan", direction=direction)
    act("full_next", "right", idx=3, zoom="full", gap=1.15)
    act("full_prev", "left", idx=2, zoom="full", gap=1.15)
    act("fit_return", "z", idx=2, zoom="fit", gap=0.36)
    call("select", {"id": ids[3]})
    x.motion(680, 325)
    settle()
    act("compare_first", "c", "compare", idx=4, ref=3, gap=0.7)
    for _ in range(samples):
        act("compare_next", "right", "compare", idx=5, ref=3)
        act("compare_prev", "left", "compare", idx=4, ref=3)
    act("compare_back", "g", "grid", idx=4)
    pair = [ids[29], ids[26]]
    call("select", {"ids": pair})
    settle()
    s = act("compare_pair", "c", "compare", idx=26, ref=29, gap=0.8)
    require(set(s["review_subset"]) == set(pair), "Compare selection mismatch")
    act("compare_swap", "shift-b", "compare", idx=29, ref=26, gap=0.48)
    s = act("pair_back", "g", "grid", idx=29, gap=0.48)
    require(
        set(s["selection"]) == set(pair) and s["filtered_count"] == COUNT,
        "Catalog lost the selected pair",
    )
    call("select", {"ids": ids[16:24]})
    settle()
    for i in range(samples):
        s = act(
            "survey_warm" if i else "survey_first",
            "s",
            "survey",
            idx=16,
            gap=0.39 if i else 0.85,
        )
        require(
            set(s["review_subset"]) == set(ids[16:24]) and s["filtered_count"] == 8,
            "Survey selection mismatch",
        )
        s = act("survey_back", "g", "grid", idx=16, region="survey", gap=0.42)
        require(
            set(s["selection"]) == set(ids[16:24]) and s["filtered_count"] == COUNT,
            "Catalog selection mismatch",
        )
    call("select", {"id": ids[2]})
    call("view", {"mode": "loupe"})
    settle()
    for style in ("repeat", "hold"):
        for direction, key, suffix in ((1, "right", "next"), (-1, "left", "prev")):
            if style == "hold":
                call("select", {"id": ids[3 if direction == 1 else -4]})
                settle()
            act(
                f"review_{style}_{suffix}",
                key,
                style=style,
                direction=direction,
                gap=0.59,
            )
    return events


def analyse(events, ids, trace):
    inputs, _, normal, dispatch = window.driver.load_trace(trace)
    frames = sorted(normal + dispatch, key=lambda f: f["render_start"])
    for event in events:
        label = event["label"]
        start, end = event["sent"], event["end"]
        after = event["after"]
        kind = "drag" if event["style"] == "pan" else "key"
        accepted = [v for v in inputs if v["kind"] == kind and start <= v["t"] <= end]
        require(accepted, f"{label} has no matching input")
        if kind == "key":
            require(
                all(v["detail"] == event["key"] for v in accepted),
                f"{label} received extra input",
            )
            if event["style"] == "tap":
                require(len(accepted) == 1, f"{label} repeated")
            else:
                if event["style"] == "repeat":
                    require(len(accepted) == 9, f"{label} dropped a key press")
                else:
                    require(
                        len(accepted) > 1,
                        "Private X11 display must have key repeat enabled",
                    )
                step = 1 if event["key"] == "right" else -1
                idx = ids.index(event["before"]["selected_id"]) + step * len(accepted)
                require(
                    after["selected_id"] == ids[min(COUNT - 1, max(0, idx))],
                    f"{label} lost navigation",
                )
        draws = [f for f in frames if accepted[0]["t"] <= f["render_start"] <= end]
        require(
            draws and draws[0]["view"] == after["view"],
            f"{label} has no matching frame",
        )
        first, last = event["changes"][0], event["changes"][-1]
        require(draws[0]["painted"] <= first, f"{label} changed before paint")
        if after["view"] in ("loupe", "compare", "survey"):
            allowed = {"full"} if after["zoom"] == "full" else {"fit", "full"}
            require(draws[-1]["photo"] in allowed, f"{label} stopped at a fallback")
        costs = [f["cpu_ns"] for f in draws]
        event.update(
            n=len(accepted),
            draws=len(draws),
            initial_tier=draws[0]["photo"],
            final_tier=draws[-1]["photo"],
            first_ms=(first - start) / 1e6,
            settled_ms=(last - start) / 1e6,
            last_to_settled_ms=(last - accepted[-1]["t"]) / 1e6,
            draw_cpu_ms=costs[0] / 1e6,
            max_cpu_ms=max(costs) / 1e6,
            sum_cpu_ms=sum(costs) / 1e6,
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--private-display", required=True, help="Dedicated X11 display for XTEST"
    )
    parser.add_argument(
        "--seeds",
        type=Path,
        help="Reuse a directory of eight synthetic 5184 × 3888 JPEGs",
    )
    parser.add_argument(
        "--samples", type=int, default=3, help="Number of warm action pairs"
    )
    args = parser.parse_args()
    binary, root = args.binary.resolve(), args.output.resolve()
    require(
        args.samples > 0 and binary.is_file() and os.access(binary, os.X_OK),
        "Need a runnable app and positive sample count",
    )
    require(args.private_display.strip(), "Name a dedicated X11 display")
    x = window.driver.X(args.private_display)
    require(
        not any(x.cardinal(w, "_NET_WM_PID") for w in x.children(x.root)),
        "Private display already has app windows",
    )
    x.x.XGetInputFocus.argtypes = [
        ct.c_void_p,
        ct.POINTER(ct.c_ulong),
        ct.POINTER(ct.c_int),
    ]
    env = fixture.private_environment(root, args.private_display)
    trace = root / "trace.jsonl"
    env.update(SHADOWROOM_FRAME_TRACE=str(trace), SHADOWROOM_REDUCE_MOTION="1")
    settings = {
        "auto_discover_drives": False,
        "auto_advance": True,
        "show_getting_started": False,
        "grouping_mode": "off",
        "view_mode": "grid",
        "memory_budget_mb": 512,
    }
    (root / "config/shadowroom/settings.json").write_text(json.dumps(settings))
    source = fixtures(root, args.seeds)
    originals = snapshot(source)
    app = fixture.bench.BenchmarkRun.__new__(fixture.bench.BenchmarkRun)
    try:
        app.__init__(binary, env, root)
        app.x = x
        app.window = wait_for(
            lambda: x.find_window(app.process.pid), 15, "owned window"
        )
        x.place(app.window, (1440, 900))
        require(x.geometry(app.window) == (1440, 900), "Expected a 1440 × 900 window")
        app.client.call("import", {"path": str(source)})
        wait_for(
            lambda: (s := app.state())["total"] == COUNT and not s["indexing"],
            60,
            "catalog",
        )
        photos = app.client.call("library_list", {"scope": "all", "limit": COUNT})[
            "photos"
        ]
        ids = [p["id"] for p in photos]
        require(len(set(ids)) == COUNT, "Photo count mismatch")
        for photo in photos:
            require(
                (photo["width"], photo["height"]) == (5184, 3888),
                "Unexpected JPEG dimensions",
            )
        app.client.call("select", {"id": ids[0]})
        events = measure(app, ids, args.samples, root)
        app.durable()
        focused(app)
        x.key("Control_L", True)
        x.key("q", True)
        x.key("q", False)
        x.key("Control_L", False)
        app.finish()
    except BaseException:
        if hasattr(app, "process"):
            app.abort()
        raise
    require(snapshot(source) == originals, "Original files changed")
    (root / "inputs.json").write_text(json.dumps(events, indent=2) + "\n")
    analyse(events, ids, trace)
    report = {
        "binary_sha256": digest(binary),
        "settings": settings,
        "originals": originals,
        "samples": args.samples,
        "events": events,
    }
    (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(
        f"Verified {len(events)} interactions and {len(originals)} originals in {root}"
    )


if __name__ == "__main__":
    main()
