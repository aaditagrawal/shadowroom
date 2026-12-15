#!/usr/bin/env python3
"""Reimport a shoot from the same native Import session after Catalog → Trash."""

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

    def originals():
        return {p.name: (s.digest(p), p.stat().st_mtime_ns) for p in card.iterdir()}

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
        s.wait_for(
            lambda: (
                not page()
                and run.state()["total"] == pairs
                and not run.state()["indexing"]
            ),
            20,
            "imported folder in Catalog",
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
