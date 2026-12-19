#!/usr/bin/env python3
"""Time actual Import tiles on a private 1920x1200 X11 display.

The window shows six columns. The first and last pages use opposite colours
so an old texture cannot pass for a loaded tile after Home or End. Measures
first usable pixels separately from full thumbnail quality and queue drain.
"""

import argparse
import ctypes as ct
import importlib.util
import json
import os
import shutil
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
smoke = ext.smoke
COUNT = 3337
COLOURS = ("#12dade-#26f584", "#ee21bf-#f91667")


def exif(thumb):
    # Little-endian TIFF. Orientation in IFD0, optional JPEG in IFD1.
    tiff = bytearray(b"II*\0\x08\0\0\0")
    tiff += struct.pack("<HHHIII", 1, 0x112, 3, 1, 1, 26 if thumb else 0)
    if thumb:
        tiff += struct.pack("<H", 4)
        for tag, kind, value in (
            (0x103, 3, 6),
            (0x112, 3, 1),
            (0x201, 4, 80),
            (0x202, 4, len(thumb)),
        ):
            tiff += struct.pack("<HHII", tag, kind, 1, value)
        tiff += bytes(4) + thumb
    data = b"Exif\0\0" + tiff
    return b"\xff\xe1" + struct.pack(">H", len(data) + 2) + data


def fixture(root, variant):
    raw = root / "placeholder.ORF"
    with raw.open("xb") as out:
        out.write(b"II*\0" + struct.pack("<IH", 8, 3))
        for tag, value in ((256, 5184), (257, 3888), (274, 1)):
            out.write(struct.pack("<HHII", tag, 4, 1, value))
        out.write(bytes(4))
        out.truncate(24 * 1024 * 1024)
    seeds = []
    for i, colour in enumerate(COLOURS):
        source = "gradient:" + colour
        jpeg = subprocess.check_output(
            [
                "magick",
                "-limit",
                "thread",
                "3",
                "-size",
                "5184x3888",
                source,
                "-seed",
                str(42 + i),
                "-attenuate",
                "6",
                "+noise",
                "Uniform",
                "-sampling-factor",
                "4:2:0",
                "-quality",
                "90",
                "jpg:-",
            ]
        )
        if variant != "untagged":
            thumb = b""
            if variant == "embedded":
                thumb = subprocess.check_output(
                    ["magick", "-size", "160x120", source, "-quality", "85", "jpg:-"]
                )
            jpeg = jpeg[:2] + exif(thumb) + jpeg[2:]
        path = root / f"seed-{i}.JPG"
        path.write_bytes(jpeg)
        seeds.append(path)
    for path in (*seeds, raw):
        os.utime(path, (1780806645, 1780806645))
    card = root / "source"
    card.mkdir()
    for i in range(COUNT):
        base = card / f"PA{i:06d}"
        os.link(raw, base.with_suffix(".ORF"))
        os.link(seeds[int(i >= COUNT // 2)], base.with_suffix(".JPG"))
    return card, (*seeds, raw)


def original_state(card, seeds):
    # Hash each distinct inode only once. Check all links are still present.
    return (
        [smoke.digest(p) for p in seeds],
        {
            p.name: (st.st_ino, st.st_size, st.st_mtime_ns)
            for p in card.iterdir()
            for st in (p.stat(),)
        },
    )


class Window:
    def __init__(self, process, env):
        tool = smoke.xdotool_path(None)
        local = dict(env)
        if (lib := tool.parent.parent / "lib64").is_dir():
            local["LD_LIBRARY_PATH"] = os.pathsep.join(
                filter(None, (str(lib), env.get("LD_LIBRARY_PATH")))
            )

        def command(*args):
            return subprocess.check_output(
                [str(tool), *map(str, args)], env=local, timeout=8, text=True
            ).strip()

        def owned():
            try:
                return command(
                    "search", "--onlyvisible", "--pid", process.pid
                ).splitlines()[0]
            except (subprocess.CalledProcessError, IndexError):
                return None

        self.command = command
        self.id = int(smoke.wait_for(owned, 10, "owned window"))
        smoke.require(
            int(command("getwindowpid", self.id)) == process.pid, "Wrong native window"
        )
        command("windowfocus", "--sync", self.id)
        command("windowsize", "--sync", self.id, 1910, 1152)
        command("windowmove", "--sync", self.id, 0, 0)
        command("mousemove", "--window", self.id, 32, 56)
        lib = ct.CDLL("libX11.so.6")

        def function(name, result, *args):
            fn = getattr(lib, name)
            fn.restype, fn.argtypes = result, args
            return fn

        ptr, integer, uint, ulong = ct.c_void_p, ct.c_int, ct.c_uint, ct.c_ulong
        self.display = function("XOpenDisplay", ptr, ct.c_char_p)(None)
        smoke.require(self.display, "XOpenDisplay failed")
        self.frame = function(
            "XGetImage", ptr, ptr, ulong, integer, integer, uint, uint, ulong, integer
        )
        self.pixel = function("XGetPixel", ulong, ptr, integer, integer)
        self.drop = function("XDestroyImage", integer, ptr)
        self.close = function("XCloseDisplay", integer, ptr)
        time.sleep(0.3)

    def visible(self, end):
        # Probe the five fully visible rows. End has one tile in the last row.
        total = 0
        for row in range(5):
            line = self.frame(
                self.display, self.id, 430, 182 + row * 184, 1140, 1, 0xFFFFFF, 2
            )
            smoke.require(line, "XGetImage failed")
            try:
                for column in range(1 if end and row == 4 else 6):
                    value = self.pixel(line, 94 + round(column * 192.3), 0)
                    red, green = (value >> 16) & 255, (value >> 8) & 255
                    total += red - green > 85 if end else green - red > 85
            finally:
                self.drop(line)
        return total

    def key(self, *keys, delay=1):
        smoke.require(
            int(self.command("getwindowfocus")) == self.id, "Private window lost focus"
        )
        start = time.perf_counter()
        self.command("key", "--delay", delay, *keys)
        return start


def phase(run, window, card, name):
    end = name == "end"
    total = 25 if end else 30
    report = {"tiles": total, "changes": []}
    start = time.perf_counter()

    def elapsed():
        return round((time.perf_counter() - start) * 1000, 3)

    if name == "scan":
        run.client.call("ingest_scan", {"path": str(card)})
    else:
        window.key(name.title())
    last, next_poll = -1, 0
    while elapsed() < 30000:
        count = window.visible(end)
        now = elapsed()
        if last != count:
            report["changes"].append((now, count))
            last = count
        for target, field in (
            (1, "first_ms"),
            ((total + 1) // 2, "half_ms"),
            (total, "all_ms"),
        ):
            if count >= target:
                report.setdefault(field, now)
        if name == "scan" and "plan_ms" not in report and now >= next_poll:
            status = run.client.call("ingest_status", {"limit": 1})
            if status["total"]:
                report.setdefault("first_batch_ms", elapsed())
            if status["total"] == COUNT and not status["scanning"]:
                report.setdefault("scan_ms", elapsed())
            if plan := status.get("plan"):
                smoke.require(
                    plan["photos"] == COUNT and plan["ready"], str(plan.get("error"))
                )
                report["plan_ms"] = elapsed()
            next_poll = elapsed() + 22
        if count == total and (name != "scan" or "plan_ms" in report):
            break
        time.sleep(0.008)
    else:
        raise AssertionError(f"{name}: incomplete viewport or plan {report}")

    def drained():
        stats = run.client.call("cache_stats")
        if not stats["memory_budget_bytes"] or stats["active"] or stats["queued"]:
            return None
        if "import_tiles" in stats and (
            not stats["import_tiles"]
            or stats["import_tiles_refined"] != stats["import_tiles"]
        ):
            return None
        return stats

    stats = smoke.wait_for(drained, 20, "full Import thumbnails")
    report["settled_ms"] = elapsed()
    smoke.require(not stats["errors"], "Import decode failed")
    report["cache"] = {k: v for k, v in stats.items() if isinstance(v, int)}
    layout = run.state()["layout"]["import"]
    smoke.require(
        layout["columns"] == 6 and layout["shown"] == COUNT, "Unexpected grid size"
    )
    smoke.require(window.visible(end) == total, "Stale tiles after refinement")
    print(name, {k: v for k, v in report.items() if k.endswith("_ms")}, flush=True)
    time.sleep(0.15)
    return report


def measure_grid(run, window, card):
    return {name: phase(run, window, card, name) for name in ("scan", "end", "home")}


def measure(
    root,
    binary,
    card,
    probe=measure_grid,
    *,
    folder_template="",
    file_template="{job}-{original}",
):
    root.mkdir(mode=0o700)
    for name in ("home", "runtime", "library", "config/shadowroom"):
        (root / name).mkdir(mode=0o700, parents=True)
    settings = {
        "auto_discover_drives": False,
        "auto_advance": False,
        "show_getting_started": False,
        "grouping_mode": "off",
        "ingest_library_root": str(root / "library"),
        "ingest_folder_template": folder_template,
        "ingest_file_template": file_template,
        "memory_budget_mb": 512,
        "cache_budget_mb": 256,
    }
    (root / "config/shadowroom/settings.json").write_text(json.dumps(settings))
    env = dict(
        os.environ,
        HOME=str(root / "home"),
        XDG_RUNTIME_DIR=str(root / "runtime"),
        DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent",
        GPUI_X11_SCALE_FACTOR="1",
        SHADOWROOM_REDUCE_MOTION="1",
        SHADOWROOM_FILE_CHOOSER="builtin",
    )
    env.pop("WAYLAND_DISPLAY", None)
    for key in ("config", "cache", "data", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    run = ext.Run.__new__(ext.Run)
    window = None
    try:
        ext.Run.__init__(run, binary, env, root, 1)
        window = Window(run.process, env)
        trial = probe(run, window, card)
        window.key("ctrl+q")
        run.finish()
        smoke.require(not any((root / "library").iterdir()), "Unexpected copy")
        return trial
    finally:
        if window:
            window.close(window.display)
        if hasattr(run, "process"):
            run.abort()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default="target/release/shadowroom")
    parser.add_argument("--compare-with", type=Path)
    parser.add_argument("--repeat", type=int, default=1)
    parser.add_argument(
        "--variant", choices=["embedded", "header", "untagged"], default="embedded"
    )
    parser.add_argument("--context", default="")
    args = parser.parse_args()
    smoke.require(
        os.environ.get("DISPLAY")
        and smoke.xdotool_path(None)
        and shutil.which("magick"),
        "Private X11, xdotool, and ImageMagick required",
    )
    smoke.require(args.repeat >= 1, "At least one trial required")
    binaries = {"candidate": args.binary.resolve()}
    if args.compare_with:
        binaries["baseline"] = args.compare_with.resolve()
    root = args.output.resolve()
    root.mkdir(mode=0o700, parents=True)
    report = {
        "binary_sha256": {key: smoke.digest(path) for key, path in binaries.items()},
        "context": args.context,
        "variant": args.variant,
        "pairs": COUNT,
        "trials": [],
    }
    with tempfile.TemporaryDirectory(dir=root) as scratch:
        card, seeds = fixture(Path(scratch), args.variant)
        before = original_state(card, seeds)
        report["seed_sha256"] = before[0]
        for index in range(args.repeat):
            for key in list(binaries)[:: 1 if index % 2 else -1]:
                print(index + 1, key, flush=True)
                trial = measure(root / f"{key}-{index + 1}", binaries[key], card)
                smoke.require(
                    before == original_state(card, seeds), "Original files changed"
                )
                report["trials"].append(dict(build=key, trial=index + 1, **trial))
                (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(
        "PASS original contents and timestamps, all visible tiles, no copy, normal exit"
    )


if __name__ == "__main__":
    main()
