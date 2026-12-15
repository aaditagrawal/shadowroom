#!/usr/bin/env python3
"""Exercise folder-scoped duplicate cleanup, Undo and private Linux Trash on X11."""

import argparse
import importlib.util
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from urllib.parse import unquote

SPEC = importlib.util.spec_from_file_location(
    "extended", Path(__file__).with_name("native-extended.py")
)
ext = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ext)
s = ext.smoke


def exercise(binary, root, large, quit_during_move=False):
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
    for name in ("home", "tmp", "runtime", "data", "config/shadowroom"):
        (root / name).mkdir(mode=0o700, parents=True)
    (root / "config/shadowroom/settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "auto_advance": False,
                "show_getting_started": False,
                "grouping_mode": "off",
                "view_mode": "grid",
                "trash_mode": "in_app",
            }
        )
    )
    source = root / "photos"
    album, sibling, guard = (source / n for n in ("Shoot", "Shoot-backup", "Guard"))
    roll = album / "Roll 2"
    for folder in (roll, sibling, guard):
        folder.mkdir(parents=True)

    safety = [("early-z", "early-a"), ("guard-copy", "guard-pick")]
    paths = {}
    protected = set()

    def fixtures(folder, names, phase):
        for name in names:
            paths[name] = folder / f"{name}.bmp"
            s.bmp(paths[name], 256, 160, phase)

    # The expected keeper is last in each tuple, including ties by path.
    if large:
        groups = [(f"pair-{i:04}-b", f"pair-{i:04}-a") for i in range(1131)]
        # The smoke gradient repeats after 256 phases. Encode the complete
        # pair number in the first 24-bit pixel of a tiny valid BMP instead.
        template = root / "template.bmp"
        s.bmp(template, 16, 16, 0)
        pixels = bytearray(template.read_bytes())
        start = int.from_bytes(pixels[10:14], "little")
        for i, names in enumerate(groups):
            pixels[start : start + 3] = i.to_bytes(3, "little")
            for name in names:
                paths[name] = album / f"{name}.bmp"
                paths[name].write_bytes(pixels)
    else:
        groups = [
            ("a-copy", "a-five", "a-edited", "a-pick"),
            ("b-one", "b-four"),
            ("c-reject", "c-neutral"),
            ("d-second", "d-first"),
        ]
        for phase, names in enumerate(groups):
            fixtures(album if phase < 2 else roll, names, phase)
        fixtures(album, ["unique"], 4)
        # A prefix-matching sibling holds real byte-for-byte matches.
        fixtures(sibling, ["outside-one", "outside-two"], 0)
        for phase, names in enumerate(safety, start=5):
            fixtures(guard, names, phase)
        # Matching image bytes do not make another editor's work expendable.
        protected.add("a-edited")
        paths["a-edited"].with_suffix(".xmp").write_text(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/">'
            '<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">'
            '<rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" '
            'crs:Exposure2012="+0.75"/></rdf:RDF></x:xmpmeta>'
        )
    extras = {name for group in groups for name in group[:-1]} - protected

    def snapshot(pattern="*.bmp"):
        return {
            p: (s.digest(p), p.stat().st_mtime_ns)
            for p in source.rglob(pattern)
            if p.is_file()
        }

    before = snapshot()
    foreign_edits = snapshot("*.xmp")
    if large:
        s.require(
            len(before) == 2262
            and len({digest for digest, _ in before.values()}) == 1131,
            "Fixture must contain 1,131 distinct pairs",
        )
    trash = root / "data/Trash"
    tool = s.xdotool_path(None)
    s.require(tool and env.get("DISPLAY"), "Private X11 and xdotool required")
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], env=tenv, text=True, timeout=10
        ).strip()

    def key(*keys):
        xd("key", "--clearmodifiers", "--delay", 50, *keys)

    def photos():
        result = {}
        offset = 0
        while offset is not None:
            page = c.call(
                "library_list", {"scope": "all", "offset": offset, "limit": 500}
            )
            result.update((Path(p["path"]).stem, p) for p in page["photos"])
            offset = page["next_offset"]
        return result

    def scan(folder, expected, menu=False):
        scope = f"folder-tree:{folder}"
        c.call("filter", {"filter": "all", "folder": scope, "min_rating": 0})
        count = sum(p.is_relative_to(folder) for p in paths.values())
        s.require(run.state()["filtered_count"] == count, "Wrong active folder")
        previous = (run.state()["duplicate_scan"] or {}).get("id")
        if menu:
            for _ in range(4):
                if run.state()["pane"]["focused"] == "library":
                    break
                key("shift+F6")
            key("shift+F10")
            popup = s.wait_for(
                lambda: run.state()["folder_actions"]["menu"], 5, "folder actions"
            )
            s.require(popup["folder"] == str(folder), f"Wrong folder in {popup}")
            index = popup["actions"].index("Scan for Duplicates")
            key("Home", *(["Down"] * index), "Return")
        else:
            if not large:
                c.call("command", {"name": "show_duplicates"})
            c.call("command", {"name": "scan_duplicates_in_view"})
        result = s.wait_for(
            lambda: (
                scan
                if (scan := run.state()["duplicate_scan"])
                and scan["id"] != previous
                and scan["phase"] not in ("queued", "running")
                else None
            ),
            20,
            "new duplicate scan",
        )
        wanted = {frozenset(ids[n] for n in group) for group in expected}
        state = run.state()
        # The automation summary may cap group details. Check the full view
        # here and all group memberships via the actual Trash result below.
        reported = {frozenset(group) for group in result["groups"]}
        s.require(
            result["phase"] == "completed"
            and not result["errors"]
            and result["total"] == count
            and result["total_groups"] == len(wanted)
            and result["total_photos"] == sum(map(len, expected))
            and result["extra_copies"] == sum(map(len, expected)) - len(wanted)
            and result["truncated"] == large
            and (reported <= wanted if large else reported == wanted)
            and state["duplicates_only"]
            and state["filtered_count"] == sum(map(len, expected))
            and state["folder"] == scope,
            f"Expected {sum(map(len, expected))} duplicate photos from {folder}, "
            f"got {state['filtered_count']} in {state['folder']} "
            f"({result['total']} scanned, {len(reported)} groups reported, "
            f"{result['phase']}, errors {result['errors']})",
        )

    def cleanup(mode, expected):
        key("ctrl+k")
        s.wait_for(lambda: run.state()["overlays"]["palette"], 5, "command palette")
        xd("type", "--clearmodifiers", "--delay", 22, "Trash Duplicate Copies")
        key("Return")
        dialog = s.wait_for(
            lambda: run.state()["deletion"]["confirmation"], 15, "bulk confirmation"
        )
        copies = {name for group in expected for name in group[:-1]}
        targets = {paths[name] for name in copies - protected}
        files = len(targets)
        if mode == "system":
            files += sum(path.with_suffix(".xmp").is_file() for path in targets)
        s.require(
            dialog["mode"] == mode
            and not dialog["permanent"]
            and dialog["photo_count"] == len(targets)
            and dialog["file_count"] == files
            and dialog["duplicate_sets"] == len(expected)
            and dialog["duplicate_skipped"] == len(copies & protected)
            and set(dialog["sources"]) == {str(p.parent) for p in targets},
            f"Unexpected confirmation {dialog}",
        )

    def confirm():
        key("Tab", "Return")
        s.wait_for(
            lambda: not run.state()["deletion"]["open"],
            120 if large else 20,
            "single confirmation",
        )
        run.durable()

    def check_trashed(expected):
        catalog = photos()
        actual = {n for n, p in catalog.items() if p["trashed"]}
        s.require(
            set(catalog) == set(paths) and actual == expected,
            f"Expected {len(expected)} in Trash, got {len(actual)}. "
            f"Unexpected or missing copies {sorted(actual ^ expected)[:10]}",
        )
        s.require(snapshot() == before, "In-app Trash changed originals")
        for name, decision in decisions.items():
            s.require(
                (catalog[name]["flag"], catalog[name]["rating"]) == decision,
                f"Cleanup changed the flag or rating for {name}",
            )
        s.require(
            foreign_edits.items() <= snapshot("*.xmp").items(),
            "In-app Trash changed an external edit",
        )

    run = ext.Run.__new__(ext.Run)
    try:
        ext.Run.__init__(run, binary, env, root, 1)
        c = run.client
        s.require(run.state()["total"] == 0, "Private catalog required")
        c.call("import", {"path": str(source)})
        s.wait_for(
            lambda: (
                (state := run.state())["total"] == len(paths) and not state["indexing"]
            ),
            60 if large else 20,
            "generated catalog",
        )
        window = xd("search", "--onlyvisible", "--pid", run.process.pid).splitlines()[0]
        s.require(
            xd("getwindowpid", window) == str(run.process.pid), "Wrong X11 window"
        )
        xd("windowsize", "--sync", window, 1280, 900)
        xd("windowfocus", "--sync", window)
        ids = {n: p["id"] for n, p in photos().items()}
        s.require(set(ids) == set(paths), "Unexpected catalog members")
        decisions = {}
        if not large:
            c.call("flag", {"ids": [ids["a-pick"], ids["guard-pick"]], "flag": "pick"})
            c.call("flag", {"ids": [ids["c-reject"]], "flag": "reject"})
            for rating, names in [
                (5, ["a-five", "c-reject"]),
                (4, ["b-four"]),
                (1, ["b-one"]),
            ]:
                c.call("rate", {"ids": [ids[n] for n in names], "rating": rating})
            run.durable()
            decisions = {
                "a-pick": ("Pick", 0),
                "a-five": ("None", 5),
                "b-one": ("None", 1),
                "b-four": ("None", 4),
                "c-reject": ("Reject", 5),
            }
        scan(album, groups)
        if large:
            print("PASS Duplicates displays all 2,262 photos from 1,131 distinct pairs")
        else:
            print(
                "PASS Duplicates scans the active folder and nested roll, excluding its sibling"
            )
            cleanup("in_app", groups)
            key("Return")
            s.wait_for(lambda: not run.state()["deletion"]["open"], 5, "default cancel")
            check_trashed(set())
            # The roll has two exact sets, but neither a child folder nor
            # the entire library should expose this parent folder's scan.
            for scope in (f"folder-tree:{roll}", None):
                target = {"folder": scope} if scope else {"clear_folder": True}
                c.call("filter", {"duplicates_only": True, **target})
                state = run.state()
                s.require(
                    state["duplicates_only"]
                    and state["folder"] == scope
                    and state["filtered_count"] == 0,
                    f"Previous duplicate scan leaked into {scope or 'the entire library'}",
                )
            scan(album, groups)
            print(
                "PASS Enter cancels cleanup and switching folders hides prior results"
            )
        cleanup("in_app", groups)
        confirm()
        check_trashed(extras)
        key("ctrl+z")
        s.wait_for(lambda: run.state()["trash_count"] == 0, 8, "one bulk Undo")
        run.durable()
        check_trashed(set())
        if large:
            print(
                "PASS exactly 1,131 extras trashed in one action and restored by one Undo"
            )
        else:
            print(
                "PASS one confirmation keeps picks, ratings and non-rejects, one Undo restores all"
            )

        c.call("settings_set", {"settings": {"trash_mode": "system"}})
        scan(album, groups, menu=True)
        # Decisions generate Shadowroom XMP. Only those belonging to the
        # confirmed extras may leave the library with their media.
        reviewed = snapshot("*")
        targets = {p for p in reviewed if p.stem in extras}
        if not large:
            s.require(
                all(
                    paths[n].with_suffix(".xmp") in targets
                    for n in ("a-five", "b-one", "c-reject")
                ),
                "Missing generated rating or flag sidecars",
            )
        cleanup("system", groups)
        s.require(snapshot("*") == reviewed, "Files changed before confirmation")
        started = time.monotonic()
        if quit_during_move:
            # Wait for an actual file move. The dialog can precede the first
            # move by several seconds on a slow filesystem.
            key("Tab", "Return")
            moved = s.wait_for(
                lambda: len(list((trash / "files").glob("*"))),
                30,
                "first file in private OS Trash",
            )
            s.require(moved < len(targets), "Batch already finished before Ctrl+Q")
            s.require(xd("getwindowfocus") == window, "Private window lost focus")
            key("ctrl+q")
            run.process.wait(timeout=120)
            run.finish()
            run = ext.Run(binary, env, root, 2)
            c = run.client
            print(
                f"PASS Ctrl+Q requested after {moved} files, reopened the same catalog"
            )
        else:
            confirm()
            print(
                f"OS Trash confirmation through durable state: {time.monotonic() - started:.3f} s"
            )
        remaining = set(paths) - extras
        s.wait_for(
            lambda: run.state()["total"] == len(remaining), 10, "catalog reconciliation"
        )
        kept = {p: data for p, data in reviewed.items() if p not in targets}
        s.require(
            set(photos()) == remaining and snapshot("*") == kept, "Wrong photos removed"
        )
        removed = {p.name: s.digest(p) for p in (trash / "files").iterdir()}
        s.require(
            removed == {p.name: reviewed[p][0] for p in targets},
            "Unexpected private Trash contents",
        )
        restored_paths = {
            unquote(line.removeprefix("Path="))
            for info in (trash / "info").glob("*.trashinfo")
            for line in info.read_text().splitlines()
            if line.startswith("Path=")
        }
        s.require(
            restored_paths == {str(p) for p in targets}, "Trash restoration paths"
        )
        if large:
            if quit_during_move:
                c.call("quit")
            else:
                key("ctrl+q")
            run.finish()
            print("PASS 1,131 extras moved to OS Trash with exact restoration paths")
            return
        print(
            "PASS Shift+F10 folder scan and OS Trash move only extras and their own XMP, preserving external edits"
        )

        scan(guard, safety)
        cleanup("system", safety)
        keeper = paths["guard-pick"]
        original = keeper.read_bytes()
        stat = keeper.stat()
        altered = bytearray(original)
        altered[30000] ^= 127
        keeper.write_bytes(altered)
        os.utime(keeper, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        confirm()
        error = run.state()["error"] or ""
        s.require(
            "changed" in error.lower() and keeper.read_bytes() == altered,
            f"Expected a visible changed-file failure, got {error!r}",
        )
        s.require(
            paths["guard-copy"].read_bytes() == original and set(photos()) == remaining,
            "Last verified copy was lost",
        )
        s.require(
            {p.name: s.digest(p) for p in (trash / "files").iterdir()} == removed,
            "A stale keeper allowed partial cleanup of the other matched set",
        )
        keeper.write_bytes(original)
        os.utime(keeper, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        key("ctrl+q")
        run.finish()
        s.require(snapshot("*") == kept, "Remaining originals changed")
        print("PASS a changed keeper blocks the whole batch and Ctrl+Q exits cleanly")
    finally:
        if hasattr(run, "process"):
            run.abort()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/release/shadowroom", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument(
        "--large", action="store_true", help="Run both Trash modes with 2,262 photos"
    )
    parser.add_argument(
        "--quit-during-move",
        action="store_true",
        help="Run the large case, quit while files move and verify the catalog after restart",
    )
    args = parser.parse_args()
    root = (
        args.output.resolve()
        if args.output
        else Path(tempfile.mkdtemp(prefix="shadowroom-duplicate-cleanup-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
    exercise(
        args.binary.resolve(),
        root,
        args.large or args.quit_during_move,
        args.quit_during_move,
    )


if __name__ == "__main__":
    main()
