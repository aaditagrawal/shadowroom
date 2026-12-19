#!/usr/bin/env python3
"""Check Import's New filter after Catalog → Trash and optional Deep Check."""

import argparse
import importlib.util
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "extended", Path(__file__).with_name("native-extended.py")
)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Could not load native-extended.py")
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
        else Path(tempfile.mkdtemp(prefix="shadowroom-import-new-"))
    )
    if args.output:
        root.mkdir(mode=0o700, parents=True)
    tool = s.xdotool_path(None)
    s.require(tool and os.environ.get("DISPLAY"), "Private X11 and xdotool required")
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.update(
        HOME=str(root / "home"),
        XDG_RUNTIME_DIR=str(root / "runtime"),
        DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent",
        GPUI_X11_SCALE_FACTOR="1",
        SHADOWROOM_FILE_CHOOSER="builtin",
    )
    for key in ("config", "cache", "data", "state"):
        env[f"XDG_{key.upper()}_HOME"] = str(root / key)
    for name in ("home", "runtime", "data", "config/shadowroom"):
        (root / name).mkdir(mode=0o700, parents=True)
    card, library, backup = (root / name for name in ("card", "library", "backup"))
    for folder in (card, library, backup):
        folder.mkdir()
    (root / "config/shadowroom/settings.json").write_text(
        json.dumps(
            {
                "auto_discover_drives": False,
                "show_getting_started": False,
                "grouping_mode": "off",
                "ingest_library_root": str(library),
                "ingest_backup_roots": [str(backup)],
                "ingest_folder_template": "{job}",
                "ingest_file_template": "{original}",
                "ingest_notify": False,
            }
        )
    )
    pairs = 76
    jpeg = subprocess.check_output(
        ["magick", "-size", "120x90", "gradient:navy-orange", "jpg:-"], env=env
    )
    for number in range(pairs):
        stem = f"P{number:04d}"
        (card / f"{stem}.ORF").write_bytes(f"RAW fixture {number}".encode())
        (card / f"{stem}.JPG").write_bytes(jpeg)
    for path in card.iterdir():
        os.utime(path, (1780806645, 1780806645))

    def originals(folder=card):
        return {p.name: (s.digest(p), p.stat().st_mtime_ns) for p in folder.iterdir()}

    before = originals()
    tenv = env.copy()
    libraries = tool.parent.parent / "lib64"
    if libraries.is_dir():
        tenv["LD_LIBRARY_PATH"] = str(libraries) + ":" + tenv.get("LD_LIBRARY_PATH", "")

    def xd(*args):
        return subprocess.check_output(
            [str(tool), *map(str, args)], text=True, env=tenv, timeout=10
        ).strip()

    def key(*keys):
        xd("key", "--clearmodifiers", "--delay", 55, *keys)
        time.sleep(0.12)

    def click(x, y, button=1):
        xd("mousemove", "--window", window, x, y)
        xd("click", button)

    def capture(name):
        time.sleep(0.2)
        subprocess.run(
            ["magick", "import", "-window", window, str(root / (name + ".png"))],
            check=True,
            timeout=10,
            env=env,
        )

    def page():
        return run.state()["layout"].get("import")

    def status():
        return run.client.call("ingest_status", {"limit": pairs})

    def shoot(code):
        previous = status()["progress"]["job_id"]
        key("j")
        s.wait_for(lambda: page()["active_field"] == 3, 5, "job field")
        s.require(page()["active_text"] == "", "The last job code carried over")
        xd("type", "--clearmodifiers", "--delay", 25, code)
        key("Return")
        s.wait_for(
            lambda: (
                (p := status()["plan"])
                and p["ready"]
                and p["options"]["job_code"] == code
                and p["files"] == 2 * pairs
                and p["photos"] == pairs
            ),
            15,
            f"checked {code} plan",
        )
        key("ctrl+Return")
        s.wait_for(
            lambda: (
                (p := status()["progress"])
                and p["job_id"] != previous
                and p["phase"] == "completed"
                and p["completed"] == pairs
            ),
            35,
            f"verified {code} import",
        )
        for destination in (library, backup):
            for name, (digest, _) in before.items():
                s.require(
                    s.digest(destination / code / name) == digest, f"bad {code}/{name}"
                )

    def deep_new():
        # Only P0000 matches quick history. Both it and the renamed pair
        # match the corrected import byte for byte. Keep an uncertain pair
        # and a genuinely new same-size RAW in New.
        other = root / "second-card"
        other.mkdir()
        stems = ("P0000", "renamed", "changed-jpeg", "distinct")
        for index, stem in enumerate(stems):
            for ext in ("ORF", "JPG"):
                source = card / f"P{index:04d}.{ext}"
                data = source.read_bytes()
                if stem == "changed-jpeg" and ext == "JPG":
                    data += b"camera edit"
                if stem == "distinct" and ext == "ORF":
                    data = data[:-1] + b"X"
                target = other / f"{stem}.{ext}"
                target.write_bytes(data)
                stamp = source.stat().st_mtime_ns
                os.utime(target, ns=(stamp, stamp))
        snapshot = originals(other)

        def verify(new_only, new_count, planned):
            current = page()
            shown = new_count if new_only else len(stems)
            s.require(
                current["new_only"] == new_only
                and current["new_count"] == new_count
                and current["shown"] == shown,
                f"Expected New {new_count} with {shown} shown, got {current}",
            )
            s.require(set(current["selected_ids"]) == checked, "Filter changed checks")
            sessions = current["time_groups"]
            s.require(
                sum(g["total"] for g in sessions) == shown
                and sum(g["selected"] for g in sessions) == len(planned),
                f"Stale timeline counts: {sessions}",
            )
            s.wait_for(
                lambda: (
                    (p := status()["plan"])
                    and p["ready"]
                    and p["photos"] == len(planned)
                    and p["files"] == len(planned) * 2
                    and set(p["options"]["selected_ids"]) == planned
                ),
                10,
                f"plan for groups {planned}",
            )

        for active in (True, False):
            run.client.call("ingest_scan", {"path": str(other)})
            info = s.wait_for(
                lambda: (
                    (p := status())["source"] == str(other)
                    and not p["scanning"]
                    and p["total"] == len(stems)
                    and p
                ),
                10,
                "quick scan of second card",
            )
            items = {Path(i["filename"]).stem: i for i in info["items"]}
            quick = {name for name, i in items.items() if i["seen"] is not None}
            s.require(quick == {"P0000"}, f"Unexpected quick matches {quick}")
            s.require(page()["deep_check"]["bytes_read"] == 0, "Stale deep report")
            ids = {name: items[name]["id"] for name in stems}
            checked = set(ids.values()) - {ids["P0000"]}
            remaining = {ids["distinct"], ids["changed-jpeg"]}
            click(262, 111)  # All
            s.wait_for(lambda: not page()["new_only"], 5, "All before Deep Check")
            verify(False, 3, checked)
            if active:
                # Explicitly check the quick match too. New must hide both
                # checked matches and restore the exact selection under All.
                key("ctrl+a")
                checked.add(ids["P0000"])
                click(322, 111)
                s.wait_for(lambda: page()["new_only"], 5, "New before Deep Check")
                verify(True, 3, checked - {ids["P0000"]})
            key("d")
            report = s.wait_for(
                lambda: (
                    (r := page()["deep_check"]) and (r["complete"] or r["error"]) and r
                ),
                15,
                "Deep Check of second card",
            )
            s.require(
                report["open"]
                and report["checked"] == 4
                and report["matched"] == 2
                and report["uncertain"] == 1
                and report["bytes_read"] > 0,
                report,
            )
            key("Escape")
            s.wait_for(lambda: not page()["deep_check"]["open"], 5, "Deep Check grid")
            verify(active, 2, remaining if active else checked)
            if not active:
                click(322, 111)
                s.wait_for(lambda: page()["new_only"], 5, "New after Deep Check")
                verify(True, 2, remaining)
            capture("deep-new-active" if active else "deep-new")
            click(262, 111)
            s.wait_for(lambda: not page()["new_only"], 5, "All after Deep Check")
            verify(False, 2, checked)
        s.require(originals(other) == snapshot, "Deep Check changed the second card")
        print(
            "PASS Deep Check updates New, deduplicates quick hits and preserves checks"
        )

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
        run.client.call("ingest_scan", {"path": str(card)})
        s.wait_for(
            lambda: (p := page()) and p["shown"] == pairs and p["time_days"],
            20,
            "single source scan",
        )
        initial_ids = set(page()["selected_ids"])
        shoot("wrong")
        s.wait_for(lambda: not page()["selected_ids"], 8, "unchecked committed groups")
        click(537, 21)  # Catalog
        # The catalog can finish indexing while Import is still on screen.
        # Wait for the first Catalog layout before targeting its folder row.
        s.wait_for(
            lambda: (
                not (state := run.state())["layout"].get("import")
                and state["total"] == pairs
                and not state["indexing"]
                and state["catalog_scroll"]["visible_rows"]
            ),
            20,
            "imported folder in Catalog",
        )
        opened = run.state()
        s.require(
            opened["import_scope_count"] == opened["filtered_count"] == pairs,
            "Catalog must initially show exactly the imported photo groups",
        )
        click(80, 124, 3)  # Context menu of the only imported folder.
        menu = s.wait_for(
            lambda: run.state()["folder_actions"]["menu"], 5, "folder menu"
        )
        s.require(menu["folder"] == str(library / "wrong"), f"Unexpected folder {menu}")
        action = menu["actions"].index("Move Photos to Trash…")
        key("Home", *(["Down"] * action), "Return")
        dialog = s.wait_for(
            lambda: run.state()["deletion"]["confirmation"], 12, "deletion confirmation"
        )
        s.require(
            (dialog["mode"], dialog["photo_count"], dialog["file_count"])
            == ("system", pairs, 2 * pairs),
            repr(dialog),
        )
        key("End", "Page_Up", "Home", "Page_Down")
        s.require(
            run.state()["deletion"]["confirmation"] == dialog,
            "Paging through the path list changed the confirmed files",
        )
        capture("trash")
        key("Tab", "Return")
        s.wait_for(
            lambda: not run.state()["deletion"]["open"] and run.state()["total"] == 0,
            20,
            "system Trash",
        )
        for name, (digest, _) in before.items():
            s.require(
                s.digest(root / "data/Trash/files" / name) == digest,
                f"missing {name} in Trash",
            )
            s.require(
                s.digest(backup / "wrong" / name) == digest, f"lost backup {name}"
            )
        print(
            "PASS Catalog menu moved 76 RAW+JPEG pairs to the isolated system Trash",
            flush=True,
        )
        click(438, 21)  # Import
        s.wait_for(page, 8, "return to the open Import session")
        click(322, 111)  # New
        s.wait_for(
            lambda: (
                (p := page())
                and p["new_only"]
                and p["shown"] == pairs
                and set(p["selected_ids"]) == initial_ids
            ),
            10,
            "New shows and checks deleted pairs",
        )
        info = status()
        s.require(
            info["outcome"] is None, "Stale success still offers the deleted shoot"
        )
        s.require(
            info["source"] == str(card)
            and not info["scanning"]
            and all(i["seen"] is None and i["selected"] for i in info["items"]),
            "stale imported group",
        )
        session = page()["time_groups"][0]
        s.require(
            (session["total"], session["selected"]) == (pairs, pairs), repr(session)
        )
        capture("new")
        shoot("correct")
        s.wait_for(lambda: page()["shown"] == 0, 6, "New empty after corrected copy")
        s.require(originals() == before, "originals changed")
        s.require(
            status()["history"]["total_imported_groups"] == 2 * pairs, "history lost"
        )
        s.wait_for(
            lambda: (state := run.state())["total"] == pairs and not state["indexing"],
            20,
            "corrected shoot in Catalog",
        )
        deep_new()
        key("ctrl+q")
        run.finish()
        print(
            "PASS New refreshed the same session and verified the corrected shoot with history intact"
        )
    except Exception:
        if (
            hasattr(run, "process")
            and run.process.poll() is None
            and "window" in locals()
        ):
            capture("failure")
        raise
    finally:
        if hasattr(run, "process"):
            run.abort()


if __name__ == "__main__":
    main()
