#!/usr/bin/env python3
"""Time Import keyboard and pointer actions on a dedicated 1920 × 1200 X11 display.

Use a new --output directory. Pass --compare-with OLD --repeat 2 for ABBA.
The loupe, history and filters scenarios read target pixels. --scenario checks
times exact approved IDs, including polling. All include xdotool startup. Profile and
app caches are fresh per launch, OS file pages warm. Never use a personal
display. No import is started. Filters uses 50,000 groups and discards one
calibration cycle per launch before timing five cycles.
"""

import argparse
import ctypes as ct
import importlib.util
import itertools
import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
from functools import partial
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "grid", Path(__file__).with_name("native-import-benchmark.py")
)
grid = importlib.util.module_from_spec(spec)
spec.loader.exec_module(grid)
require = grid.smoke.require
now = time.perf_counter


def ms(start):
    return round((now() - start) * 1000, 2)


def fixtures(root, count, size):
    source = root / "originals"
    source.mkdir()

    def jpeg(dimensions, pattern):
        command = ["magick", "-limit", "thread", "1", "-size", dimensions, pattern]
        return subprocess.check_output(
            [*command, "-sampling-factor", "4:2:0", "-quality", "90", "jpg:-"]
        )

    if size:
        # Alternating colors identify adjacent frames. One-pixel stripes resolve
        # at 100% so the initial zoom transform cannot pass as full detail.
        seeds = []
        tile = root / "pattern.ppm"
        for color in (b"\x00\xee\x26", b"\xf0\x00\x9a"):
            stripes = (bytes(3) + b"\xff" * 3) * 8
            tile.write_bytes(b"P6\n48 1\n255\n" + color * 20 + bytes(36) + stripes)
            seeds.append(jpeg(size, "tile:" + str(tile)))
    else:
        seeds = [jpeg("320x180", "gradient:#00d69f-#1486b7")]
    folders = 1 if size else (2 if count == 120 else 120)
    for i in range(count):
        folder = source if size else source / f"DCIM_{i * folders // count:04}"
        folder.mkdir(exist_ok=True)
        path = folder / f"P{i:05}.JPG"
        jpg = seeds[i % len(seeds)]
        path.write_bytes(jpg[:2] + b"\xff\xfe\x00\x0a" + f"{i:08}".encode() + jpg[2:])
        os.utime(path, (1780806645 + i, 1780806645 + i))
    return source


def plan(run, count, job=None):
    start = now()
    while ms(start) < 20000:
        p = run.client.call("ingest_status", {"limit": 1})["plan"]
        if (
            p
            and p["ready"]
            and p["photos"] == count
            and (job is None or p["options"]["job_code"] == job)
        ):
            return p["options"]["selected_ids"]
        time.sleep(0.005)
    raise AssertionError(f"Missing plan for {count} photos")


def checks(run, w, source):
    count = sum(1 for _ in source.rglob("*.JPG"))
    start = now()
    run.client.call("ingest_scan", {"path": str(source)})
    ids = plan(run, count)
    events = {"scan_to_plan_ms": ms(start)}
    require(len(set(ids)) == count, "Incomplete scan")
    w.key("Home")
    time.sleep(0.45)

    def measure(name, keys, expected, job=None):
        start = w.key(*keys, delay=18 if len(keys) > 1 else 1)
        actual = plan(run, len(expected), job)
        events[name] = ms(start)
        require(actual == expected, f"Incorrect approval after {name}")
        time.sleep(0.16)
        require(
            plan(run, len(expected), job) == expected, "Stale plan replaced approval"
        )

    measure("uncheck_ms", ["space"], ids[1:])
    measure("check_all_ms", ["ctrl+a"], ids)
    w.key("j")
    grid.smoke.wait_for(lambda: run.state()["layout"]["import"]["active_field"] == 3)
    w.key("ctrl+a", "a", "b", "c")
    measure("confirm_job_ms", ["Return"], ids, "abc")
    measure("five_checks_ms", ["space"] * 5, ids[1:])
    measure("five_different_checks_ms", ["Right", "space"] * 5, ids[6:])
    return events


def mixed_card(source):
    # Every twentieth group is a clip with a camera thumbnail. Keep each
    # 100-item session together, with a 90-minute break between sessions.
    for i, path in enumerate(sorted(source.rglob("*.JPG"))):
        stamp = 1780790400 + i * 18 + (i // 100) * 5400
        os.utime(path, (stamp, stamp))
        if i % 20 == 0:
            path.rename(path.with_suffix(".THM"))
            clip = path.with_suffix(".MOV")
            clip.write_bytes(f"Video fixture {i}".encode())
            os.utime(clip, (stamp, stamp))


def filters(run, w, source):
    """Click to updated count in the first session. Check the full plan separately."""
    w.command("windowsize", "--sync", w.id, 1280, 880)
    run.client.call("ingest_scan", {"path": str(source)})

    def verify(media, photos, videos):
        def ready():
            p = run.client.call("ingest_status", {"limit": 1})["plan"]
            return p and p["ready"] and (p["photos"], p["videos"]) == (photos, videos)

        grid.smoke.wait_for(ready, 60, f"{media} plan")
        page = run.state()["layout"]["import"]
        require(page["media"] == media and page["shown"] == photos + videos, media)
        require(len(page["selected_ids"]) == 50_000, "Filter lost hidden checks")
        require(page["time_groups"][0]["total"] == (photos + videos) // 500, media)
        time.sleep(0.25)

    def first_count():
        # The session count changes between 100, 5 and 95. Compare the
        # native glyphs from this launch, independent of the font or theme.
        img = w.frame(w.display, w.id, 368, 220, 30, 9, 0xFFFFFF, 2)
        require(img, "Window readback failed")
        try:
            return tuple(w.pixel(img, x, y) for y in (1, 4, 7) for x in range(30))
        finally:
            w.drop(img)

    verify("all", 47_500, 2_500)
    expected = {"all": first_count()}
    actions = [
        ("videos", 615, 0, 2_500),
        ("photos", 538, 47_500, 0),
        ("all", 470, 47_500, 2_500),
    ]
    samples = {media: [] for media, *_ in actions}
    for cycle in range(6):
        for media, x, photos, videos in actions:
            require(int(w.command("getwindowfocus")) == w.id, "Window lost focus")
            w.command("mousemove", "--window", w.id, x, 111)
            time.sleep(0.1)
            if cycle:
                require(first_count() != expected[media], "Stale session count")
            start = now()
            w.command("mousedown", 1, "mouseup", 1)
            if cycle:
                while first_count() != expected[media]:
                    require(ms(start) < 5000, f"No visible {media} count")
                    time.sleep(0.001)
                samples[media].append(ms(start))
            verify(media, photos, videos)
            if not cycle:
                expected[media] = first_count()
        require(len(set(expected.values())) == 3, "Indistinguishable session counts")
    return samples


def history(run, w, source, *, root):
    run.client.call("ingest_scan", {"path": str(source)})
    plan(run, 1)
    failures = [f"/Card/DCIM/124CANON/IMG_{i:05}.JPG" for i in range(2500)]
    errors = [f"{p}: copy failed: destination full" for p in failures]
    failed = json.dumps(
        {"completed": 0, "photos": 0, "failed": len(errors), "failed_sources": failures}
    )
    success = json.dumps({"completed": 7, "photos": 7})
    options = json.dumps({"library_root": str(root / "library")})
    with sqlite3.connect(root / "data/shadowroom/catalog.sqlite3") as db:
        db.executemany(
            """INSERT INTO ingest_jobs
            (id,started,finished,source,options,counts,bytes,errors,verification)
            VALUES (?,?,?,?,?,?,?,?,?)""",
            [
                (
                    f"id-{n:04}",
                    1700000000000 - 3600000 * n,
                    1700000300000 - 3600000 * n,
                    f"/mnt/SHOOT-{n:04}",
                    options,
                    failed if n == 1 else success,
                    4000000,
                    json.dumps(errors) if n == 1 else "[]",
                    "failed" if n == 1 else "completed",
                )
                for n in range(1, 101)
            ],
        )

    def painted(expanded):
        region = (298, 186, 174, 138) if expanded else (1811, 109, 1, 900)
        frame = w.frame(w.display, w.id, *region, 0xFFFFFF, 2)
        require(frame, "History readback failed")

        def red_minus_green(x, y):
            pixel = w.pixel(frame, x, y)
            return ((pixel >> 16) & 255) - ((pixel >> 8) & 255)

        try:
            if expanded:
                # Four distinct bands of error text in the expanded job.
                return all(
                    any(
                        red_minus_green(x, y) > 44
                        for y in range(top, top + 24, 2)
                        for x in range(0, 174, 3)
                    )
                    for top in (8, 46, 90, 114)
                )
            # The first row failed. The next 19 have green status text.
            return all(
                any(red_minus_green(0, row * 45 + y) < -45 for y in range(5))
                for row in range(1, 20)
            )
        finally:
            w.drop(frame)

    cpu = ct.c_int()
    require(
        ct.CDLL(None).clock_getcpuclockid(run.process.pid, ct.byref(cpu)) == 0,
        "CPU clock",
    )
    events = {}
    for name, x, y in (("open", 1856, 66), ("expand", 315, 114)):
        w.command("mousemove", "--window", w.id, x, y)
        time.sleep(0.3)
        require(int(w.command("getwindowfocus")) == w.id, "Private window lost focus")
        expanded = name == "expand"
        require(not painted(expanded), "History probe already matched")
        before = time.clock_gettime_ns(cpu.value)
        start = now()
        w.command("mousedown", 1, "mouseup", 1)
        while not painted(expanded):
            require(now() - start < 30, "History pixels did not appear")
            time.sleep(0.004)
        events[name + "_ms"] = ms(start)
        events[name + "_cpu_ms"] = (time.clock_gettime_ns(cpu.value) - before) / 1e6
    page = run.state()["layout"]["import"]
    require(page["history"] and page["selected_ids"] == [0], "History changed approval")
    job = run.client.call("ingest_status")["history"]["jobs"][0]
    require(
        job["errors"] == errors and job["counts"]["failed_sources"] == failures,
        "Missing failures or incorrect retry paths",
    )
    return events


def pixels(w):
    line = w.frame(w.display, w.id, 920, 630, 240, 1, 0xFFFFFF, 2)
    require(line, "Window readback failed")
    try:
        rgb = [w.pixel(line, x, 0) for x in range(240)]
    finally:
        w.drop(line)
    rg = sum(((v >> 16) & 255) - ((v >> 8) & 255) for v in rgb)
    light = [max((v >> 16) & 255, (v >> 8) & 255, v & 255) for v in rgb]
    edges = sum(abs(a - b) > 96 for a, b in itertools.pairwise(light))
    return round(rg / 240), edges


def loupe(run, w, source):
    def settled():
        def idle():
            s = run.client.call("cache_stats")
            return (
                s["memory_budget_bytes"] and not s["active"] and not s["queued"] and s
            )

        stats = grid.smoke.wait_for(idle, 20, "preview drain")
        require(not stats["errors"], "Preview decode error")
        require(
            stats["peak_estimated_bytes"] <= stats["memory_budget_bytes"],
            "Memory limit",
        )
        return stats

    def page():
        return run.state()["layout"]["import"]["preview"]

    events = {}
    run.client.call("ingest_scan", {"path": str(source)})
    ids = plan(run, 22)
    settled()
    time.sleep(0.3)
    cpu = ct.c_int()
    require(
        ct.CDLL(None).clock_getcpuclockid(run.process.pid, ct.byref(cpu)) == 0,
        "CPU clock",
    )

    def observe(name, key, position, zoom=False, before=None):
        before = before or settled()
        initial = pixels(w)
        start = w.key(key)
        samples = []
        poll = 40
        ready = None
        while ms(start) < 15000:
            sig = pixels(w)
            t = ms(start)
            if not samples or sig != samples[-1][1]:
                samples.append((t, sig))
            if ready is None and t >= poll:
                state = page()
                if (
                    state
                    and state["ready"]
                    and state["position"] == position
                    and bool(state["zoom"]) == zoom
                ):
                    ready = t
                poll = t + 50
            if ready is not None and t >= ready + 125:
                break
            time.sleep(0.002)
        else:
            raise AssertionError(f"No final preview for {name}")
        sign = 1 if position % 2 else -1
        final, (rg, edges) = samples[-1]
        require(rg * sign > 50 and (edges > 60) == zoom, f"Wrong detail for {name}")
        first = next(t for t, sig in samples if sig != initial and sig[0] * sign > 50)
        after = settled()
        events[name] = {
            "first_ms": first,
            "final_ms": final,
            "samples": samples,
            "source_reads": after["source_reads"] - before["source_reads"],
        }
        return after

    observe("untouched", "Return", 0)
    w.key("Escape")
    grid.smoke.wait_for(lambda: page() is None)
    time.sleep(0.25)
    before = settled()
    start = time.clock_gettime_ns(cpu.value)
    w.key(*(["Right"] * 7), delay=18)
    time.sleep(0.8)
    after = run.client.call("cache_stats")
    require(after["memory_budget_bytes"], "Missing idle statistics")
    events["before_enter"] = {
        k: after[k] - before[k]
        for k in ("source_reads", "decoded", "texture_cpu_bytes")
    }
    events["before_enter"]["cpu_ms"] = (time.clock_gettime_ns(cpu.value) - start) / 1e6
    require(
        events["before_enter"]["source_reads"] <= 1, "Speculation during navigation"
    )
    # Do not wait for speculative work to finish before sending Enter.
    settled_photo = observe("after_pause", "Return", 7, before=after)
    events["arrows_through_settled_photo"] = {
        "cpu_ms": (time.clock_gettime_ns(cpu.value) - start) / 1e6,
        "source_reads": settled_photo["source_reads"] - before["source_reads"],
    }
    observe("inspect", "z", 7, True)
    observe("return_to_fit", "z", 7)
    observe("next", "Right", 8)
    require(
        set(run.state()["layout"]["import"]["selected_ids"]) == set(ids),
        "Changed checks",
    )
    return events


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=Path("target/release/shadowroom")
    )
    parser.add_argument("--compare-with", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--repeat", type=int, default=1)
    parser.add_argument(
        "--scenario", choices=["loupe", "checks", "filters", "history"], required=True
    )
    parser.add_argument(
        "--dimensions", choices=["5184x3888", "6000x4000"], default="5184x3888"
    )
    parser.add_argument("--photos", type=int, choices=[120, 12000], default=12000)
    parser.add_argument("--folder-template", default="")
    args = parser.parse_args()
    require(
        os.getenv("DISPLAY")
        and grid.smoke.xdotool_path(None)
        and shutil.which("magick"),
        "Private X11, xdotool and ImageMagick required",
    )
    require(args.repeat >= 1, "At least one trial required")
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True)
    bins = {"candidate": args.binary.resolve()}
    if args.compare_with:
        bins["baseline"] = args.compare_with.resolve()
    size = args.dimensions if args.scenario == "loupe" else None
    count = {"loupe": 22, "checks": args.photos, "filters": 50_000, "history": 1}[
        args.scenario
    ]
    report = {
        "scenario": args.scenario,
        "photos": count,
        "size": size,
        "folder_template": args.folder_template,
        "sha256": {k: grid.smoke.digest(p) for k, p in bins.items()},
        "trials": [],
    }
    if args.scenario == "filters":
        report.update(photos=47_500, videos=2_500)
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        source = fixtures(Path(tmp), count, size)
        if args.scenario == "filters":
            os.environ["TZ"] = "UTC"
            mixed_card(source)

        def originals():
            return {
                p.relative_to(source): (grid.smoke.digest(p), p.stat().st_mtime_ns)
                for p in source.rglob("*")
                if p.is_file()
            }

        before = originals()
        for n in range(args.repeat):
            for key in list(bins)[:: 1 if n % 2 else -1]:
                profile = root / f"{key}-{n + 1}"
                probe = {
                    "loupe": loupe,
                    "checks": checks,
                    "filters": filters,
                    "history": partial(history, root=profile),
                }[args.scenario]
                events = grid.measure(
                    profile,
                    bins[key],
                    source,
                    probe,
                    file_template="{original}",
                    folder_template=args.folder_template,
                )
                require(originals() == before, "Originals changed")
                report["trials"].append(
                    {"build": key, "trial": n + 1, "events": events}
                )
                (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
                print(key, n + 1, events, flush=True)


if __name__ == "__main__":
    main()
