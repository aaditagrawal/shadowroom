#!/usr/bin/env python3
"""Exercise Import video posters and a recording-only player stub on private X11."""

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


def exercise(binary, root, player_failure):
    tool = s.xdotool_path(None)
    s.require(tool and os.environ.get("DISPLAY"), "Private X11 and xdotool required")
    card, library, tools = (root / name for name in ("Camera Card", "library", "bin"))
    config = root / "config/shadowroom"
    for folder in (
        card,
        library,
        tools,
        config,
        root / "runtime",
        root / "home",
        root / "tmp",
    ):
        folder.mkdir(mode=0o700, parents=True)

    # No desktop launcher or player on PATH. Capture argv as a count followed
    # by NUL-separated arguments, so path splitting and repeated calls fail.
    launched = root / "launches.bin"
    stub = tools / "xdg-open"
    stub.write_text(
        '#!/bin/sh\nprintf \'%s\\0\' "$#" "$@" >> "$SHADOWROOM_TEST_LAUNCHES"\n'
        + ("exit 4\n" if player_failure else "")
    )
    stub.chmod(0o700)
    (tools / "ffmpeg").symlink_to("/usr/bin/ffmpeg")
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.update(
        PATH=str(tools),
        HOME=str(root / "home"),
        TMPDIR=str(root / "tmp"),
        XDG_RUNTIME_DIR=str(root / "runtime"),
        DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent",
        GPUI_X11_SCALE_FACTOR="1",
        SHADOWROOM_TEST_LAUNCHES=str(launched),
    )
    for key in ("config", "cache", "data", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "ingest_library_root": str(library),
                "ingest_folder_template": "",
                "ingest_file_template": "{original}",
                "ingest_include_videos": True,
            }
        )
    )
    direct = card / "C0003.MP4"
    camera = card / "C0004 camera clip.MOV"
    invalid = card / "C0005.MP4"
    shared = card / "C0006 same stem.MP4"
    still = shared.with_suffix(".JPG")
    thm = camera.with_suffix(".THM")
    broken_thm = shared.with_suffix(".MP4.THM")
    green, magenta, cyan, red = "14ef48", "f028cd", "11deed", "f42515"
    for path, colour in [(direct, green), (camera, "ee9400"), (shared, cyan)]:
        subprocess.run(
            [
                "/usr/bin/ffmpeg",
                "-v",
                "error",
                "-nostdin",
                "-filter_threads",
                "1",
                "-f",
                "lavfi",
                "-i",
                f"color=c=0x{colour}:s=640x360:r=6:d=1",
                "-an",
                "-c:v",
                "mpeg4",
                "-threads",
                "1",
                "-q:v",
                "3",
                str(path),
            ],
            env=env,
            check=True,
            timeout=10,
        )
    # The camera thumbnail is magenta, but the movie itself is orange.
    # The red photograph shares the cyan movie's stem and modification time.
    for path, colour in [(thm, magenta), (still, red)]:
        subprocess.run(
            ["/usr/bin/magick", "-size", "320x180", f"xc:#{colour}", f"jpg:{path}"],
            env=env,
            check=True,
            timeout=8,
        )
    # A real MP4 header with no playable frames reaches the decoder.
    invalid.write_bytes(direct.read_bytes()[:64])
    # An extension-specific sidecar belongs to the movie, not its namesake
    # still. A broken THM must fall back to the real frame.
    broken_thm.write_bytes(b"Damaged thumbnail")
    for path in card.iterdir():
        os.utime(path, (1780806645, 1780806645))

    def originals():
        return {p.name: (s.digest(p), p.stat().st_mtime_ns) for p in card.iterdir()}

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
        s.require(xd("getwindowfocus") == window, "Private window lost focus")
        xd("key", "--clearmodifiers", "--delay", 50, *keys)

    def click(x):
        xd("mousemove", "--window", window, x, 111, "click", 1)

    def page():
        return run.state()["layout"].get("import")

    def preview(path, **expected):
        def matches():
            p = page()["preview"]
            return (
                p
                and p["filename"] == path.name
                and all(p[k] == v for k, v in expected.items())
            )

        s.wait_for(matches, 10, f"{path.name} {expected}")

    def displayed(label, *colours, absent=False):
        # Check the actual painted frame. Neither a queued decode nor a cached
        # JPEG from another item counts as seeing the requested poster.
        capture = root / f"{label}.png"

        def matches():
            subprocess.run(
                ["/usr/bin/magick", "import", "-window", window, str(capture)],
                check=True,
                env=env,
                timeout=8,
            )
            pixels = subprocess.check_output(
                [
                    "/usr/bin/magick",
                    str(capture),
                    "-resize",
                    "160x110!",
                    "-depth",
                    "8",
                    "rgb:-",
                ],
                env=env,
                timeout=8,
            )
            for colour in colours:
                r, g, b = bytes.fromhex(colour)
                count = sum(
                    abs(x - r) < 32 and abs(y - g) < 32 and abs(z - b) < 32
                    for x, y, z in zip(pixels[::3], pixels[1::3], pixels[2::3])
                )
                if (count >= 75) == absent:
                    return False
            return True

        s.wait_for(matches, 6, f"painted {label} colours {colours}")

    run = ext.Run.__new__(ext.Run)
    try:
        ext.Run.__init__(run, binary, env, root, 1)
        window = xd("search", "--onlyvisible", "--pid", run.process.pid).splitlines()[0]
        s.require(xd("getwindowpid", window) == str(run.process.pid), "Wrong window")
        xd("windowfocus", "--sync", window)
        xd("windowsize", "--sync", window, 1280, 880)
        s.require(run.state()["total"] == 0, "Private catalog required")
        run.client.call("ingest_scan", {"path": str(card)})
        s.wait_for(
            lambda: (p := page()) and p["shown"] == 5 and p["time_days"],
            15,
            "four clips and one separate photo",
        )
        items = {Path(i["path"]): i for i in run.client.call("ingest_status")["items"]}
        s.require(
            set(items) == {direct, camera, invalid, shared, still}
            and [Path(f["path"]) for f in items[camera]["sidecars"]] == [thm]
            and [Path(f["path"]) for f in items[shared]["sidecars"]] == [broken_thm]
            and not items[still]["sidecars"]
            and not items[direct]["sidecars"],
            "Video and photo grouping changed",
        )
        checked = {i["id"] for i in items.values()}
        s.require(set(page()["selected_ids"]) == checked, "Expected five checked items")
        click(307)  # New
        s.wait_for(lambda: page()["new_only"], 5, "New filter")
        click(544)  # Videos
        s.wait_for(
            lambda: page()["media"] == "videos" and page()["shown"] == 4,
            5,
            "Videos filter",
        )
        s.wait_for(
            lambda: run.client.call("cache_stats")["import_tiles_ready"] >= 3,
            12,
            "video grid thumbnails",
        )
        displayed("video-grid", green, magenta, cyan)
        key("Home", "Return")
        preview(direct, video=True, source="video", ready=True, player=True)
        displayed("video-poster", green)
        key("Right")
        preview(
            camera, video=True, source="thm", ready=True, player=True, properties=True
        )
        displayed("camera-poster", magenta)
        s.require(not launched.exists(), "Preview launched an external application")
        print("PASS video grid and loupe show the decoded frame and camera THM")

        if player_failure:
            # Open in Player sits immediately to the left of Properties.
            xd("mousemove", "--window", window, 1090, 67, "click", 1)
        else:
            key("p")
        expected = b"1\0" + os.fsencode(camera) + b"\0"
        s.wait_for(
            lambda: launched.exists() and launched.stat().st_size, 5, "player stub"
        )
        s.require(
            launched.read_bytes() == expected, "Expected just the original movie path"
        )
        if player_failure:
            s.wait_for(
                lambda: (
                    (message := run.state()["error"])
                    and camera.name in message
                    and "player" in message.lower()
                ),
                5,
                "visible player launch error",
            )
            key("Escape")
            s.wait_for(lambda: not run.state()["error"], 5, "dismiss player error")
            preview(camera, ready=True, properties=True)
            print(
                "PASS Open in Player reports the launch failure and keeps the preview"
            )
        s.require(set(page()["selected_ids"]) == checked, "Player changed checks")
        key("space")
        checked.remove(items[camera]["id"])
        s.wait_for(lambda: set(page()["selected_ids"]) == checked, 5, "clip check")
        print("PASS the player receives just the original movie path with spaces")

        # Skip over the undecodable item without waiting for its result.
        key("Right", "Right")
        preview(shared, video=True, source="video", ready=True, player=True)
        displayed("same-stem-movie", cyan)
        key("Left")
        preview(invalid, video=True, player=True, ready=False, available=False)
        s.wait_for(lambda: page()["preview"]["error"], 10, "invalid movie fallback")
        displayed("unavailable", green, magenta, cyan, red, absent=True)
        reads = run.client.call("cache_stats")["source_reads"]
        xd("mousemove", "--window", window, 1220, 829, "click", 1)  # Retry
        s.wait_for(
            lambda: (
                run.client.call("cache_stats")["source_reads"] > reads
                and page()["preview"]["error"]
            ),
            10,
            "Retry reads the damaged clip again and shows the fallback",
        )
        preview(invalid, video=True, player=True, ready=False, available=False)
        s.require(launched.read_bytes() == expected, "Retry opened a player")
        print("PASS Retry attempts a fresh decode without opening a player")
        key("Left")
        preview(camera, ready=True)
        key("Escape")
        s.wait_for(lambda: not page()["preview"], 5, "back to the grid")
        click(481)  # Photos
        s.wait_for(
            lambda: page()["media"] == "photos" and page()["shown"] == 1,
            5,
            "Photos filter",
        )
        key("Home", "Return")
        preview(still, video=False, source="photo", ready=True, player=False)
        displayed("same-stem-photo", red)
        key("Escape")
        s.wait_for(lambda: not page()["preview"], 5, "photo grid")
        click(544)
        s.wait_for(lambda: page()["media"] == "videos", 5, "return to Videos")
        key("Home", "Return")
        preview(direct, ready=True)
        s.require(
            page()["new_only"] and set(page()["selected_ids"]) == checked,
            "Navigation changed the filter or checks",
        )
        s.require(run.state()["total"] == 0, "Preview added catalog entries")
        key("ctrl+q")
        run.finish()
        s.require(launched.read_bytes() == expected, "Additional external launch")
        s.require(
            originals() == before and not list(library.iterdir()),
            "Source or library changed",
        )
        print(
            "PASS invalid fallback, same-stem media, checks, filters, Ctrl+Q and original files"
        )
    finally:
        if hasattr(run, "process"):
            run.abort()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary", type=Path, default=Path("target/release/shadowroom")
    )
    parser.add_argument("--output", type=Path)
    parser.add_argument(
        "--player-failure",
        action="store_true",
        help="Click Open in Player and simulate a missing player instead of testing P",
    )
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-import-video-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
    exercise(args.binary.resolve(), root, args.player_failure)


if __name__ == "__main__":
    main()
