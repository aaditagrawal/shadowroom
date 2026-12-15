#!/usr/bin/env python3
"""Check Import → New after reorganizing paired files inside a private library."""

import argparse
import importlib.util
import json
import os
import subprocess
import tempfile
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "extended", Path(__file__).with_name("native-extended.py")
)
ext = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ext)
s = ext.smoke


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/shadowroom", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-import-moved-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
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
        SHADOWROOM_FILE_CHOOSER="builtin",
    )
    for key in ("config", "cache", "data", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    for name in (
        "home",
        "tmp",
        "runtime",
        "data",
        "config/shadowroom",
        "card",
        "library",
    ):
        (root / name).mkdir(mode=0o700, parents=True)
    card, library = root / "card", root / "library"
    (root / "config/shadowroom/settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "grouping_mode": "off",
                "ingest_library_root": str(library),
                "ingest_folder_template": "2026/2026-06-07{_job}",
                # The move preserves the imported names, which need not be the
                # names on the source card.
                "ingest_file_template": "Capture-{original}",
                "ingest_notify": False,
            }
        )
    )
    moved = {"P0001", "P0002"}
    deleted, impostors = "P0003", {"P0004.ORF", "P0005.JPG"}
    expected_new = {deleted} | {Path(name).stem for name in impostors}
    stems = moved | expected_new
    jpeg = subprocess.check_output(
        ["magick", "-size", "120x90", "gradient:navy-orange", "jpg:-"], env=env
    )
    for stem in sorted(stems):
        (card / f"{stem}.ORF").write_bytes(f"RAW fixture {stem}".encode())
        # A JPEG comment gives each companion distinct bytes that we can
        # change later without affecting its size or decodability.
        (card / f"{stem}.JPG").write_bytes(
            jpeg[:2] + b"\xff\xfe\x00\x07" + stem.encode() + jpeg[2:]
        )
    for path in card.iterdir():
        os.utime(path, (1780806645, 1780806645))

    def snapshot(folder):
        return {p.name: (s.digest(p), p.stat().st_mtime_ns) for p in folder.iterdir()}

    before = snapshot(card)
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], text=True, env=tenv, timeout=10
        ).strip()

    def page():
        return run.state()["layout"]["import"]

    def status():
        return run.client.call("ingest_status")

    def scan():
        run.client.call("ingest_scan", {"path": str(card)})
        state = s.wait_for(
            lambda: (
                info
                if not (info := status())["scanning"] and info["total"] == len(stems)
                else None
            ),
            20,
            "complete source scan",
        )
        items = {Path(i["path"]).stem: i for i in state["items"]}
        s.require(
            set(items) == stems and all(i["companion"] for i in items.values()),
            "Unexpected scan groups",
        )
        return items

    def shoot(code=""):
        previous = status()["progress"]["job_id"]
        s.wait_for(
            lambda: (
                (p := status()["plan"])
                and p["ready"]
                and p["options"]["job_code"] == code
                and p["files"] == len(before)
                and p["photos"] == len(stems)
            ),
            15,
            f"reviewed plan with job code {code!r}",
        )
        xd("key", "--clearmodifiers", "ctrl+Return")
        result = s.wait_for(
            lambda: (
                p
                if (p := status()["progress"])["job_id"] != previous
                and p["phase"] in ("completed", "failed", "cancelled")
                else None
            ),
            30,
            "verified import",
        )
        s.require(
            result["phase"] == "completed" and result["completed"] == len(stems),
            f"Import failed {result}",
        )
        folder = library / "2026" / ("2026-06-07" + ("_" + code if code else ""))
        for name, (digest, _) in before.items():
            copy = folder / f"Capture-{name}"
            s.require(s.digest(copy) == digest, f"Incorrect copy {copy}")
        return folder

    run = ext.Run.__new__(ext.Run)
    try:
        ext.Run.__init__(run, args.binary.resolve(), env, root, 1)
        window = s.wait_for(
            lambda: xd(
                "search", "--onlyvisible", "--pid", run.process.pid
            ).splitlines()[0],
            12,
            "owned X11 window",
        )
        s.require(xd("getwindowpid", window) == str(run.process.pid), "Wrong window")
        xd("windowfocus", "--sync", window)
        xd("windowsize", "--sync", window, 1280, 880)
        s.require(run.state()["total"] == 0, "Expected an empty private library")
        first = scan()
        s.require(
            all(i["selected"] and not i["seen"] for i in first.values()), "Not fresh"
        )
        original = shoot()
        s.wait_for(
            lambda: (
                (state := run.state())["total"] == len(stems) and not state["indexing"]
            ),
            15,
            "catalog publication",
        )
        s.require(
            all(i["seen"] and not i["selected"] for i in scan().values()),
            "Unmoved groups missing from history",
        )
        print("PASS imported five pairs with a blank job code and recognized all five")

        target = original.with_name(original.name + "_Wedding") / "Day 1" / "Reception"
        target.mkdir(parents=True)
        for name in before:
            path = original / f"Capture-{name}"
            stem = Path(name).stem
            if stem == deleted:
                path.unlink()
                continue
            path = path.rename(target / path.name)
            if name in impostors:
                stat = path.stat()
                path.write_bytes(path.read_bytes().replace(stem.encode(), b"FAKE!", 1))
                os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
                s.require(
                    path.stat().st_size == stat.st_size
                    and path.stat().st_mtime_ns == stat.st_mtime_ns
                    and s.digest(path) != before[name][0],
                    f"Invalid impostor {name}",
                )
        reorganized = snapshot(target)
        found = scan()
        xd("mousemove", "--window", window, 322, 111, "click", 1)  # New
        s.wait_for(lambda: page()["new_only"], 5, "New filter")
        new = {k for k, i in found.items() if i["seen"] is None}
        checked = {k for k, i in found.items() if i["selected"]}
        visible = page()
        shown = visible["shown"]
        new_ok = (
            new == checked == expected_new
            and shown == len(expected_new)
            and set(visible["selected_ids"]) == {found[k]["id"] for k in expected_new}
        )
        report = (
            f"After move expected New {sorted(expected_new)}, got {sorted(new)}, "
            f"checked {sorted(checked)}, shown {shown}"
        )
        print("PASS" if new_ok else "FAIL", report, flush=True)
        # Check the explicit copy independently, even on the affected release.
        xd("mousemove", "--window", window, 262, 111, "click", 1)  # All
        s.wait_for(lambda: not page()["new_only"], 5, "All filter")
        xd("key", "--clearmodifiers", "--delay", 80, "ctrl+a", "j")
        s.wait_for(lambda: page()["active_field"] == 3, 5, "job field")
        xd("type", "--clearmodifiers", "--delay", 25, "Corrected")
        xd("key", "Return")
        shoot("Corrected")
        s.require(snapshot(target) == reorganized, "Moved files changed")
        s.require(snapshot(card) == before, "Source changed")
        xd("key", "--clearmodifiers", "ctrl+q")
        run.finish()
        print(
            "PASS All and a new job code copied every pair without changing originals"
        )
        s.require(new_ok, report)
    finally:
        if hasattr(run, "process"):
            run.abort()


if __name__ == "__main__":
    main()
