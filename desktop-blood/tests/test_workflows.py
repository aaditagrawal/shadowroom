"""Real Shadowroom UI workflows. Invoke through tests/ui-workflows on Linux."""

from __future__ import annotations

import hashlib
import json
import os
import shlex
import shutil
import sqlite3
import struct
import subprocess
import sys
import time
from pathlib import Path

import gi
from PIL import Image, ImageChops, ImageDraw, ImageGrab

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

desktop, engine, work = map(Path, sys.argv[1:])
assert desktop.is_file() and engine.is_file()
source = work / "Test roll"
source.mkdir()
output = (
    Path(os.environ["SHADOWROOM_TEST_SHOTS"])
    if os.getenv("SHADOWROOM_TEST_SHOTS")
    else None
)
if output:
    output.mkdir(exist_ok=True, parents=True)
env = {k: v for k, v in os.environ.items() if not k.startswith("SHADOWROOM_")}
for folder in (
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "SHADOWROOM_CONFIG_DIR",
    "SHADOWROOM_CACHE_DIR",
    "SHADOWROOM_STATE_DIR",
):
    private = work / folder
    private.mkdir(mode=0o700)
    env[folder] = str(private)
env.update(SHADOWROOM_ENGINE=str(engine), G_DEBUG="fatal-criticals")


def run(*args: object, check: bool = True) -> str:
    result = subprocess.run(
        args, env=env, capture_output=True, check=check, text=True, timeout=25
    )
    return result.stdout.strip()


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


# An actual video, changing at every frame. No cameras, removable drives or user files.
clip = source / "01 moving.mp4"
run(
    "/usr/bin/ffmpeg",
    "-nostdin",
    "-loglevel",
    "error",
    "-filter_threads",
    "1",
    "-threads",
    "1",
    "-f",
    "lavfi",
    "-i",
    "testsrc2=size=460x260:rate=25:duration=12",
    "-an",
    "-c:v",
    "mpeg4",
    "-q:v",
    "3",
    "-threads",
    "1",
    clip,
)
for i, color in enumerate(("#0a5279", "#8f1a49", "#00573b"), start=2):
    image = Image.new("RGB", (800, 600), color)
    ImageDraw.Draw(image).ellipse((140, 120, i * 125 + 100, 440), fill="#fde69e")
    meta = Image.Exif()
    meta[271] = "Shadowroom"
    meta[272] = "Alpha" if i < 4 else "Beta"
    meta[306] = f"2026:01:02 00:00:0{i}"
    image.save(source / f"0{i} still.jpg", exif=meta, quality=94)
originals = {f.name: digest(f) for f in source.iterdir()}
a = source / "02 still.jpg"
b = source / "03 still.jpg"
library = work / "Destination"
backup = work / "Second disk"
third = work / "Third disk"
card = work / "Other card"
export = work / "Export"
for directory in (library, backup, export, third, card):
    directory.mkdir()
extra = card / "05 extra.jpg"
Image.new("RGB", (600, 400), "#8eab51").save(extra)
extra_digest = digest(extra)


def children(obj):
    return [c for i in range(obj.get_child_count()) if (c := obj.get_child_at_index(i))]


def wait(predicate, description: str, timeout: float = 24):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if proc.poll() is not None:
            raise AssertionError(
                f"window exited with {proc.returncode} before {description}"
            )
        try:
            found = predicate()
        except GLib.Error as exc:
            # When a modal opens, AT-SPI can invalidate children between enumeration and Get.
            if "does not exist" not in str(exc):
                raise
            found = None
        if found:
            return found
        time.sleep(0.07)
    raise AssertionError(f"timed out waiting for {description}")


def app_window():
    for app in children(Atspi.get_desktop(0)):
        if app.get_process_id() == proc.pid and app.get_child_count():
            return app.get_child_at_index(0)
    return None


def tree():
    window.clear_cache()
    return children(window)


def find(name: str, role: str = ""):
    for item in tree():
        item.clear_cache()
        if item.get_name().startswith(name) and (
            not role or item.get_role_name() == role
        ):
            return item
    return None


def expect(name: str, role: str = ""):
    return wait(lambda: find(name, role), f"{role} {name}")


def activate(name: str, role: str = ""):
    node = expect(name, role)
    assert node.do_action(0), (node.get_name(), node.get_role_name())
    time.sleep(0.1)


def key(*keys: str):
    run("xdotool", "key", "--clearmodifiers", "--delay", "70", *keys)
    time.sleep(0.08)


def fill(value: str):
    entry = expect("", "entry")
    assert Atspi.EditableText.set_text_contents(entry, value)
    wait(lambda: Atspi.Text.get_text(entry, 0, -1) == value, f"entry to show {value}")


def destination(path: Path):
    fill(str(path))
    key("ctrl+Return")


def snap(name: str):
    img = ImageGrab.grab(xdisplay=env["DISPLAY"])
    if output:
        img.save(output / f"{name}.png")
    return img.crop((360, 180, 1010, 545)).convert("RGB")


def command(text: str):
    key("ctrl+k")
    fill(text)
    key("Return")


def prepare_network(helper: Path):
    # The helper gets only this local adapter. It ignores its arguments and can
    # only exec the generated read-only server below. No SSH keys or real peers.
    remote_photos = work / "Network source"
    remote_photos.mkdir()
    Image.new("RGB", (720, 450), "#cf7c25").save(remote_photos / "Studio.jpg")
    folder = work / "adapter"
    folder.mkdir()
    tool = folder / "shadowroom-remote"
    tool.symlink_to(helper.resolve(strict=True))
    command = shlex.join(
        [
            str(tool),
            "serve",
            "--stdio",
            "--no-discover",
            "--root",
            str(remote_photos),
            "--state-dir",
            str(work / "remote-state"),
        ]
    )
    adapter = folder / "ssh"
    adapter.write_text(
        "#!/usr/bin/bash\n"
        "set -eu\n"
        f"echo local >> {shlex.quote(str(work / 'opens'))}\n"
        f"exec {command}\n"
    )
    adapter.chmod(0o700)
    env["SHADOWROOM_REMOTE"] = str(tool)
    env["PATH"] = f"{folder}:{env['PATH']}"
    assert shutil.which("ssh", path=env["PATH"]) == str(adapter)
    (work / "studio.json").write_text(
        json.dumps({"ssh_alias": "studio.invalid", "remote_command": command})
    )


def network_flow():
    host = work / "studio.json"
    root = work / "Network source"
    photo = root / "Studio.jpg"
    original = digest(photo)
    connections = work / "opens"
    assert not connections.exists()
    command("Open Network Configuration")
    fill(str(host))
    key("Return")
    expect("Choose a folder to index")
    snap("network-roots")
    key("Return")
    expect("Studio.jpg")
    expect("Network · ")
    time.sleep(0.6)
    snap("network-catalog")
    key("l")
    expect("Studio.jpg")
    wait(
        lambda: snap("network-photo").getpixel((240, 120))[0] > 150,
        "rendered network preview",
    )
    key("4", "p", "7")
    expect("Picks, 1")
    expect("Yellow, 1")
    key("shift+Delete")
    expect("Network originals are read-only")
    assert photo.exists() and digest(photo) == original
    wait(
        lambda: list(
            (Path(env["SHADOWROOM_CACHE_DIR"]) / "network-v1" / "decisions-v1").glob(
                "*.decision"
            )
        ),
        "local revision-independent decisions",
    )
    time.sleep(0.5)
    command("Disconnect Network Library")
    expect("All photos, 4")
    calls = connections.read_text()
    assert calls
    command("Open Cached Configuration")
    fill(str(host))
    key("Return")
    expect("Choose a cached folder")
    key("Return")
    expect("Studio.jpg")
    expect("Picks, 1")
    expect("Yellow, 1")
    key("l")
    wait(
        lambda: snap("network-offline").getpixel((240, 120))[0] > 150,
        "network preview reopened offline",
    )
    command("Disconnect Network Library")
    expect("All photos, 4")
    assert connections.read_text() == calls
    assert list(root.iterdir()) == [photo] and digest(photo) == original
    print(
        "Host indexing, local decisions, cached offline review and read-only originals passed",
        flush=True,
    )


def recorded(path: Path, stars: int, flag: int, color: str) -> bool:
    return any(
        line == f"{stars}\t{flag}\t{color}\t{path}"
        for line in run(engine, "list", "--labels", source).splitlines()
    )


def prepare_resilience():
    # One injected set failure in an otherwise real engine instance. The label
    # write must succeed and must not silently settle the failed rating.
    marker = work / "fail-set"
    marker.touch()
    shim = work / "engine-inject"
    shim.write_text(
        "#!/usr/bin/bash\n"
        "set -eu\n"
        f"if [[ $1 == set && -e {shlex.quote(str(marker))} ]]; then\n"
        f"    rm -- {shlex.quote(str(marker))}\n"
        "    echo 'simulated rating write failure' >&2\n"
        "    exit 1\n"
        "fi\n"
        f'exec {shlex.quote(str(engine))} "$@"\n'
    )
    shim.chmod(0o700)
    env["SHADOWROOM_ENGINE"] = str(shim)


def check_failure_and_theme():
    key("Home", "Right", "4", "7")
    wait(lambda: recorded(a, 0, 0, "yellow"), "label to survive a rating failure")
    key("ctrl+k")
    fill("Do not lose this decision")
    key("ctrl+q")
    expect("Quit without saving?")
    snap("unsaved")
    key("Escape")
    wait(lambda: recorded(a, 4, 0, "yellow"), "rating and label retry")
    key("p")
    wait(lambda: recorded(a, 4, 1, "yellow"), "the pick before importing a catalog")

    legacy = work / "legacy.sqlite3"
    connection = sqlite3.connect(legacy)
    try:
        connection.execute(
            "CREATE TABLE photos(path TEXT, rating INTEGER, flag TEXT, label TEXT, trashed INTEGER)"
        )
        connection.executemany(
            "INSERT INTO photos VALUES (?,?,?,?,0)",
            [(str(a), 1, "reject", "green"), (str(b), 2, "reject", "purple")],
        )
        connection.commit()
    finally:
        connection.close()
    original = digest(legacy)
    command("Check or Import a Catalog")
    fill(str(legacy))
    key("Return")
    expect("Catalog check")
    snap("catalog-check")
    activate("Import Decisions", "button")
    expect("Import decisions from this catalog?")
    key("Return")
    assert recorded(b, 0, 0, "none")
    command("Check or Import a Catalog")
    fill(str(legacy))
    key("Return")
    expect("Catalog check")
    if "import-catalog-history" in run(engine, "features").splitlines():
        activate("With History", "button")
        expect("Import decisions and history?")
        activate("Import Both", "button")
    else:
        activate("Import Decisions", "button")
        activate("Import Decisions", "button")
    wait(lambda: recorded(b, 2, -1, "purple"), "missing catalog decision imported")
    expect("Rejects, 1")
    assert digest(legacy) == original and recorded(a, 4, 1, "yellow")

    key("Home", "Right", "shift+Right")
    command("Export Decision XMP")
    destination(export)
    expect("Exported 2 decision sidecar")
    assert len(list(export.glob("*.xmp"))) == 2
    assert 'Rating="4"' in (export / "02 still.xmp").read_text()
    key("shift+F2")
    fill("Rain_{seq:3}")
    key("Return")
    expect("Rename 2 photos?")
    expect("Rename", "button")
    snap("rename-batch")
    activate("Rename", "button")
    expect("Rain_001.jpg")
    expect("Rain_002.jpg")
    assert not a.exists() and not b.exists()
    key("ctrl+z")
    activate("Undo Move", "button")
    expect("02 still.jpg")
    expect("03 still.jpg")
    assert recorded(a, 4, 1, "yellow") and recorded(b, 2, -1, "purple")
    assert all(digest(source / name) == value for name, value in originals.items())
    print(
        "Failed-save recovery, catalog merge, XMP export and batch rename undo passed",
        flush=True,
    )

    theme = work / "amber.jsonc"
    theme.write_text(
        '{"name":"Studio","themes":[\n// two local styles\n'
        '{"name":"Studio Amber","appearance":"light","style":'
        '{"background":"#f1d67b","panel.background":"#ffe4a6","text":"#261e0b",}},'
        '{"name":"Studio Night","appearance":"dark","style":{"text":"#eeffcc"}},]}'
    )
    command("Import Zed Theme")
    fill(str(theme))
    key("Return")
    expect("Studio Amber")
    activate("Studio Amber")
    activate("Apply & Close")
    expect("Switch light or dark theme, now Studio Amber")
    snap("imported-theme")
    stored, = (Path(env["SHADOWROOM_CONFIG_DIR"]) / "themes").glob("*.json")
    original_family = stored.read_text()
    theme.unlink()
    # Editors often replace a JSON file by renaming a completed temporary.
    # A partial save cannot drop the current palette. A new name becomes
    # available without a restart, and must not silently become active.
    stored.write_text("{")
    time.sleep(0.5)
    expect("Switch light or dark theme, now Studio Amber")
    replacement = stored.with_suffix(".new")
    replacement.write_text(original_family.replace("Studio Night", "Studio Blue"))
    replacement.replace(stored)
    key("ctrl+comma")
    activate("Theme · Studio Amber", "button")
    expect("Studio Blue")
    # A settings sync can replace the directory itself. Subsequent edits
    # should be observed in the new directory while Preferences stays open.
    stored.parent.rename(stored.parent.with_name("themes.old"))
    stored.parent.mkdir()
    stored.write_text(original_family.replace("Studio Night", "Studio Green"))
    expect("Studio Green")
    stored.write_text(original_family.replace("Studio Night", "Studio Rose"))
    expect("Studio Rose")
    activate("Apply & Close")
    expect("Switch light or dark theme, now Studio Amber")
    print("Theme file and directory replacement preserved the palette and refreshed choices", flush=True)
    run("xdotool", "windowsize", "--sync", wid, "690", "440")
    key("ctrl+comma")
    expect("Themes and Zed import")
    snap("short-preferences")
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0


def prepare_eyes():
    # Deterministic detector answers only. Decisions still go to the real engine.
    shim = work / "engine-faces"
    shim.write_text(
        "#!/usr/bin/bash\n"
        "set -eu\n"
        "if [[ $1 == eyes ]]; then\n"
        f"    printf '%s\\n' \"$@\" >> {shlex.quote(str(work / 'eye-requests'))}\n"
        "    boxes=no\n"
        "    if [[ $2 == --boxes ]]; then boxes=yes; shift; fi\n"
        "    shift 3\n"
        '    for path in "$@"; do\n'
        '        case "$path" in\n'
        '            *"02 still.jpg"|*"04 still.jpg") blink=1 ;;\n'
        '            *"03 still.jpg") blink=0 ;;\n'
        "            *) exit 2 ;;\n"
        "        esac\n"
        "        if [[ $boxes == yes ]]; then\n"
        '            printf \'2500\\t2000\\t3500\\t4000\\t%s\\t91\\t%s\\n\' "$blink" "$path"\n'
        "        else\n"
        '            printf \'%s\\t1\\t91\\t%s\\n\' "$blink" "$path"\n'
        "        fi\n"
        "    done\n"
        "    exit 0\n"
        "fi\n"
        "if [[ $1 == groups ]]; then\n"
        "    if [[ $3 == visual ]]; then\n"
        f"        touch {shlex.quote(str(work / 'slow-group'))}\n"
        "        exec /usr/bin/sleep 60\n"
        "    fi\n"
        f"    printf '1\\t%s\\n' {shlex.quote(str(a))} {shlex.quote(str(b))}\n"
        "    exit 0\n"
        "fi\n"
        f'exec {shlex.quote(str(engine))} "$@"\n'
    )
    shim.chmod(0o700)
    env["SHADOWROOM_ENGINE"] = str(shim)


def check_eye_actions():
    key("Home", "Right")
    activate("High sensitivity", "check box")
    expect("1 possible blink · 1 face")
    activate("Face 1 · blink? 91%", "button")
    expect("Zoom Fit")
    queries = (work / "eye-requests").read_text().splitlines()
    assert "high" in queries and "--boxes" in queries and str(clip) not in queries

    def has_outline():
        screen = ImageGrab.grab(xdisplay=env["DISPLAY"]).crop((240, 110, 1100, 700))
        colors = screen.convert("RGB").getcolors(1_000_000) or []
        return (
            sum(
                n
                for n, (r, g, blue) in colors
                if r > 246 and 200 <= g <= 215 and 96 <= blue <= 120
            )
            > 200
        )

    wait(has_outline, "the detector box over the preview")
    snap("eye-outline")
    key("g")
    command("Auto-Reject Closed Eyes in Selection")
    expect("Reject 1 possible blink?")
    expect(str(a))
    snap("eye-rejection")
    key("Return")
    assert recorded(a, 0, 0, "none")
    command("Auto-Reject Closed Eyes in Selection")
    activate("Reject", "button")
    wait(lambda: recorded(a, 0, -1, "none"), "only the blink with a better alternative")
    assert recorded(b, 0, 0, "none")
    assert recorded(source / "04 still.jpg", 0, 0, "none")
    key("ctrl+z")
    wait(lambda: recorded(a, 0, 0, "none"), "undo confirmed blink rejection")
    command("Group by Visual Similarity")
    wait(lambda: (work / "slow-group").exists(), "slow group check started")
    command("Group by Time Only")
    expect("Time groups, 2")
    (work / "slow-group").unlink()
    command("Group by Visual Similarity")
    wait(lambda: (work / "slow-group").exists(), "second slow check started")
    key("ctrl+q")
    assert proc.wait(timeout=12) == 0
    assert originals == {p.name: digest(p) for p in source.iterdir()}
    print(
        "Eye boxes, confirmed blink rejection, undo, replacing a slow check and quit passed",
        flush=True,
    )


def prepare_draining():
    # Hold real writes at a gate so a fast disk cannot make the quit test vacuous.
    shim = work / "engine-wait"
    shim.write_text(
        "#!/usr/bin/bash\n"
        "set -eu\n"
        f"gate={shlex.quote(str(work))}\n"
        "if [[ $1 == export || ( $1 == import && $2 != --dry-run ) ]]; then\n"
        '    touch "$gate/start-$1"\n'
        '    while [[ ! -e "$gate/release-$1" ]]; do\n'
        '        [[ -d "$gate" && $SECONDS -lt 30 ]] || exit 2\n'
        "        sleep 0.025\n"
        "    done\n"
        "fi\n"
        f'exec {shlex.quote(str(engine))} "$@"\n'
    )
    shim.chmod(0o700)
    env["SHADOWROOM_ENGINE"] = str(shim)


def check_draining(operation: str):
    importing = operation == "import"
    target = library if importing else export
    if importing:
        expect("4 of 4 checked")
        key("ctrl+Return")
        destination(library)
        expect("4 new files")
        activate("Import", "button")
    else:
        key("ctrl+a", "ctrl+e")
        destination(export)
    wait(lambda: (work / f"start-{operation}").exists(), "writer to reach the gate")
    if importing:
        key("ctrl+k")
        fill("Do not exit before the import finishes")
    key("ctrl+q")
    if not importing:
        expect("Finishing saves, imports and exports")
    assert proc.poll() is None and not list(target.rglob("*.jpg"))
    (work / f"release-{operation}").touch()
    assert proc.wait(timeout=40) == 0
    media = [p for p in target.rglob("*") if p.suffix.lower() in {".jpg", ".mp4"}]
    assert sorted(digest(p) for p in media) == sorted(originals.values())
    if not importing:
        manifest = target / "shadowroom-selection-manifest.json"
        records = json.loads(manifest.read_text())
        assert {Path(row["destination"]) for row in records} == set(media)
        for row in records:
            assert row["status"] == "verified" and len(row["blake3"]) == 64
            assert digest(Path(row["source"])) == digest(Path(row["destination"]))
    assert originals == {p.name: digest(p) for p in source.iterdir()}
    print(
        f"Ctrl+Q drained a gated {operation} before exiting, all hashes match",
        flush=True,
    )


def secondary(name: str):
    item = expect(name, "list item")
    rect = item.get_extents(Atspi.CoordType.WINDOW)
    assert rect.width > 20 and rect.height > 20
    run(
        "xdotool",
        "mousemove",
        "--window",
        wid,
        str(rect.x + rect.width // 2),
        str(rect.y + rect.height // 2),
        "click",
        "3",
    )

def context_actions():
    key("Home", "Right", "shift+Right")
    secondary("02 still.jpg")
    expect("2 selected", "dialog")
    expect("Rename photos")
    snap("context-batch")
    key("Escape")
    secondary("04 still.jpg")
    expect("04 still.jpg", "dialog")
    key("p")
    wait(
        lambda: recorded(source / "04 still.jpg", 0, 1, "none"),
        "right-click actions to target the pointed frame",
    )
    assert recorded(a, 0, 0, "none") and recorded(b, 0, 0, "none")
    key("Menu")
    expect("04 still.jpg", "dialog")
    key("Escape", "ctrl+q")
    assert proc.wait(timeout=30) == 0
    assert originals == {p.name: digest(p) for p in source.iterdir()}
    print("Right-click targeting, batch preservation and Menu key passed", flush=True)


def prepare_decisions():
    folder = work / "Three bursts"
    folder.mkdir()
    frames = []
    for i in range(9):
        shot = folder / f"Frame {i + 1:02d}.jpg"
        meta = Image.Exif()
        second = (i // 3) * 10 + i % 3
        meta[306] = f"2026:08:09 17:45:{second:02d}"
        meta.get_ifd(0x8769)[0x9003] = meta[306]
        meta[271], meta[272] = "Shadowroom", "Burst"
        Image.new("RGB", (660, 400), (25 + 20 * i, 75, 155)).save(shot, exif=meta)
        frames.append(shot)
    groups = run(engine, "groups", folder, "time").splitlines()
    assert groups == [f"{i // 3 + 1}\t{p}" for i, p in enumerate(frames)], groups
    run(engine, "set", frames[2], "4", "0")
    run(engine, "set", frames[4], "0", "1")
    run(engine, "set", frames[8], "0", "-1")
    return folder, frames, {photo.name: digest(photo) for photo in frames}


def check_decisions(frames, saved):
    def exported(to, selected):
        destination(to)
        manifest = to / "shadowroom-selection-manifest.json"
        wait(manifest.exists, "verified export manifest")
        assert {p.name: digest(p) for p in to.glob("*.jpg")} == {
            frame.name: saved[frame.name] for frame in selected
        }
        records = json.loads(manifest.read_text())
        assert len(records) == len(selected) and all(row["status"] == "verified" for row in records)
        expect(f"Copied {len(selected)} photo")

    def on_frame(photo):
        node = find(photo.name, "list item")
        return node and node.get_state_set().contains(Atspi.StateType.SELECTED)

    expect("All photos, 9")
    expect("Frame 09.jpg", "list item")
    key("End", "shift+Left")
    secondary(frames[8].name)
    expect("2 selected", "dialog")
    expect("Export Selection")
    activate("Export Photo")
    expect("Export 1 photo to")
    exported(export, frames[8:])
    key("Menu")
    activate("Export Selection")
    expect("Export 2 photos to")
    exported(backup, frames[7:])
    key("Return", "Left", "ctrl+e")
    expect("Export 2 photos to")
    exported(third, frames[7:])
    assert recorded(frames[8], 0, -1, "none")
    print("Single, multiple and selected Review exports preserved rejects and original bytes", flush=True)

    key("g", "Home")
    command("Group by Time Only")
    expect("Time groups, 9")
    expect("Unresolved bursts, 2")
    key("Home", "Right", "Return", "shift+a")
    expect("Automatic advance on")
    run("xdotool", "keydown", "Shift_L", "keydown", "p", "sleep", "1.4",
        "keyup", "p", "keyup", "Shift_L")
    expect("Unresolved bursts, 1")
    wait(lambda: on_frame(frames[6]), "next undecided burst after a held shortcut")
    wait(lambda: recorded(frames[1], 0, 1, "none"), "winner saved")
    assert recorded(frames[0], 0, -1, "none")
    assert recorded(frames[2], 4, 0, "none")
    assert recorded(frames[4], 0, 1, "none")
    assert recorded(frames[6], 0, 0, "none")
    snap("next-burst")
    activate("Undo burst decision", "button")
    expect("Unresolved bursts, 2")
    wait(lambda: on_frame(frames[1]), "undo returns to the winning frame")
    wait(lambda: recorded(frames[0], 0, 0, "none") and recorded(frames[1], 0, 0, "none"),
         "the whole burst decision to be undone")
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    assert saved == {p.name: digest(p) for p in source.iterdir()}
    print("Holding Shift+P decided one burst, protected ratings, skipped a pick and undid in one step", flush=True)


def import_history_actions():
    features = run(engine, "features").splitlines()
    assert "mark-imported" in features and "deep-check" in features

    def planned():
        return run(engine, "import", "--dry-run", source, library, "--only", a)

    key("m")
    expect("4 of 4 checked")
    activate("None", "button")
    key("Home", "Right", "space")
    expect("1 of 4 checked")
    activate("Import 02 still.jpg", "check box")
    expect("0 of 4 checked")
    activate("Import 02 still.jpg", "check box")
    expect("1 of 4 checked")
    key("shift+F10")
    expect("Check or uncheck selected")
    assert find("Delete permanently") is None
    key("Escape")
    command("Mark Checked as Imported")
    expect("Mark 1 as imported?")
    key("Return")
    expect("1 of 4 checked")
    assert planned().startswith("NEW\t")
    command("Mark Checked as Imported")
    activate("Mark Imported", "button")
    expect("Marked 1 as imported")
    expect("0 of 4 checked")
    assert planned().startswith("SEEN\t")
    assert not list(library.iterdir())
    key("Home", "Right", "space")
    command("Clear Manual Import Marks")
    activate("Clear Marks", "button")
    expect("Cleared manual import marks for 1")
    expect("1 of 4 checked")
    assert planned().startswith("NEW\t")

    # This renamed copy has no receipt. Only a content search can match it.
    collected = library / "Archive" / "existing.jpg"
    collected.parent.mkdir()
    shutil.copyfile(a, collected)
    activate("Naming and destinations")
    activate("Backup destination")
    fill(str(backup))
    key("Return")
    expect("Unsaved changes")
    activate("Apply & Close")
    key("d")
    expect("Search the library for matching content")
    destination(library)
    expect("1 exact · 2 to review · 0 skipped library paths")
    expect("Exact · 02 still.jpg")
    assert not list(backup.iterdir()) and planned().startswith("NEW\t")
    key("u")
    expect("Undo", "button")
    key("ctrl+z", "Escape")
    expect("1 of 4 checked")
    activate("New 3", "button")
    expect("1 of 4 checked · 1 hidden")
    assert find("Import 1 To", "button") is None
    activate("New 3", "button")
    expect("Import 1 To", "button")
    key("ctrl+Return")
    destination(library)
    expect("0 new files · 1 already imported")
    expect("0 new, 1 backup files")
    snap("import-repair")
    activate("Import", "button")
    expect("0 copied and verified, 1 backup files")
    assert list(library.rglob("*.jpg")) == [collected]
    assert [digest(p) for p in backup.rglob("*.jpg")] == [originals[a.name]]
    assert planned().startswith("SEEN\t")
    assert originals == {p.name: digest(p) for p in source.iterdir()}
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    print(
        "Manual mark/unmark, renamed duplicate detection and backup-only repair passed",
        flush=True,
    )


def folder_actions():
    """Move only the generated roll and verify catalog decisions at each path."""
    parent = work / "Moved"
    parent.mkdir()
    temporary = work / "Edited roll"

    def operation(label, value, button):
        command(label)
        fill(str(value))
        key("Return")
        activate(button, "button")

    def verify(roll):
        current = roll / a.name
        wait(lambda: current.exists(), f"new location {current}")
        wait(
            lambda: (
                f"5\t0\tnone\t{current}"
                in run(engine, "list", "--labels", roll).splitlines()
            ),
            "rating at new location",
        )
        assert digest(current) == originals[a.name]

    def undo():
        key("ctrl+z")
        expect("Undo the last move or rename?")
        activate("Undo Move", "button")
        expect("Restored ")
        expect("All photos, 4")
        verify(source)
        assert originals == {p.name: digest(p) for p in source.iterdir()}

    key("Home", "Right", "5")
    wait(lambda: recorded(a, 5, 0, "none"), "rating before folder changes")
    operation("Rename Folder", temporary.name, "Rename Folder")
    expect("Edited roll, 4")
    verify(temporary)
    assert not source.exists()
    snap("renamed-folder")
    undo()
    operation("Move Folder", parent, "Move Folder")
    expect("Changed 1 path")
    verify(parent / source.name)
    assert not source.exists()
    undo()
    key("Home", "Right")
    operation("Move Photos", parent, "Move")
    expect("All photos, 3")
    verify(parent)
    assert not a.exists()
    undo()
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    assert not list(parent.iterdir()) and not temporary.exists()
    print(
        "Folder rename, relocation, single photo move and guarded undo passed",
        flush=True,
    )


def disposable_file_actions():
    """All effects stay under the generated profile, including the XDG Trash."""
    roll = work / "Disposable"
    roll.mkdir()
    first = roll / "First.jpg"
    second = roll / "Second.jpg"
    for photo, original in ((first, a), (second, b)):
        shutil.copyfile(original, photo)
        photo.with_suffix(".xmp").write_text(f"<fixture>{photo.name}</fixture>")
    before = {f.name: digest(f) for f in roll.iterdir()}
    data = Path(env["XDG_DATA_HOME"])
    assert roll.parent == data.parent == work
    assert data.stat().st_dev == roll.stat().st_dev
    trash = data / "Trash"

    key("ctrl+o")
    destination(roll)
    expect("All photos, 2")
    expect("First.jpg")
    key("Home", "shift+F2")
    fill(second.name)
    key("Return")
    activate("Rename", "button")
    expect("Could not finish rename")
    expect("First.jpg")
    assert before == {f.name: digest(f) for f in roll.iterdir()}

    key("Home", "Delete")
    expect("Move 1 to system Trash?")
    expect("Sidecar · ")
    expect("Move to Trash", "button")
    snap("trash-system")
    key("Return")
    expect("All photos, 2")
    assert not trash.exists()
    key("Delete")
    activate("Move to Trash", "button")
    expect("All photos, 1")
    for file in (first, first.with_suffix(".xmp")):
        assert not file.exists()
        assert digest(trash / "files" / file.name) == before[file.name]
        note = trash / "info" / (file.name + ".trashinfo")
        assert f"Path={file}" in note.read_text()
    assert second.exists() and digest(second) == before[second.name]

    key("Home", "shift+Delete")
    expect("Delete 1 permanently?")
    expect("Sidecar · ")
    expect("Delete Permanently", "button")
    snap("permanent")
    key("Return")
    expect("All photos, 1")
    assert second.exists() and second.with_suffix(".xmp").exists()
    key("shift+Delete")
    activate("Delete Permanently", "button")
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    assert not list(roll.iterdir())
    assert {p.name for p in (trash / "files").iterdir()} == {"First.jpg", "First.xmp"}
    assert originals == {p.name: digest(p) for p in source.iterdir()}
    print(
        "Rename conflict, private XDG Trash, sidecars and confirmed permanent deletion passed",
        flush=True,
    )


def source_properties():
    """Exercise the shipping desktop through its actual X11 and AT-SPI surfaces."""
    run("xdotool", "windowsize", "--sync", wid, "1280", "860")
    slider = expect("Thumbnail size", "slider")
    assert slider.set_current_value(260)
    wait(lambda: slider.get_current_value() == 260, "Catalog thumbnail size")
    key("Escape", "m")
    slider = expect("Thumbnail size", "slider")
    assert slider.get_current_value() == 260
    assert slider.set_current_value(205)
    wait(lambda: slider.get_current_value() == 205, "Import thumbnail size")
    key("Escape", "Home", "Right", "Return")
    expect("Original file, 02 still.jpg")
    expect("Camera, Alpha")
    expect("Dimensions, 800 × 600")
    expect(f"Folder, {source}")
    expect("4 of 4 checked")
    snap("source-info")
    key("i", "Right")
    expect("Previewing 03 still.jpg")
    assert find("Original file,") is None
    key("i", "Right")
    expect("Original file, 04 still.jpg")
    expect("Camera, Beta")
    key("z", "ctrl+comma")
    expect("Import preferences", "dialog")
    key("Escape")
    expect("Fit, Z")
    expect("4 of 4 checked")
    key("Left", "Home")
    expect("Original file, 01 moving.mp4")
    expect("Dimensions, 460 × 260")
    expect("Duration, 0:12")
    assert find("Camera, Beta") is None and find("Fit, Z") is None
    transport = expect("Play, Space", "button")

    def playback_label():
        transport.clear_cache()
        return transport.get_name()

    key("space")
    wait(lambda: playback_label() == "Pause, Space", "Import playback")
    key("i")
    wait(lambda: not find("Original file,"), "closing Properties during playback")
    assert playback_label() == "Pause, Space", "closing Properties stopped playback"
    key("space", "i")
    wait(lambda: playback_label() == "Play, Space", "paused Import playback")
    expect("4 of 4 checked")
    key("shift+Right")
    wait(lambda: expect("Seek video", "slider").get_current_value() > 4800, "seek")
    key("Escape")
    expect("01 moving.mp4", "list item")

    run("xdotool", "windowsize", "--sync", wid, "560", "520")
    key("Home", "Right", "Return")
    expect("Previewing 02 still.jpg")
    assert find("Original file,") is None
    key("i")
    expect("Original file, 02 still.jpg")
    snap("source-narrow")
    key("j")
    entry = expect("", "entry")
    key("i")
    wait(lambda: Atspi.Text.get_text(entry, 0, -1) == "i", "typing into Job code")
    key("Escape")
    expect("Original file, 02 still.jpg")
    key("Return")
    expect("02 still.jpg", "list item")

    # Only the JPEG has pixels. The RAW header deliberately describes a different
    # image, and the nondecodable AVCHD clip must remain selectable for import.
    roll = work / ("A long removable volume name " * 3) / "CAMERA"
    roll.mkdir(parents=True)
    model = b"Atlas Camera\0"
    header = b"II*\0" + struct.pack("<IH", 8, 3)
    for tag, value in [(256, 6384), (257, 4256)]:
        header += struct.pack("<HHII", tag, 4, 1, value)
    header += struct.pack("<HHIII", 272, 2, len(model), 50, 0)
    (roll / "A.ORF").write_bytes(header + model)
    Image.new("RGB", (1000, 700), "#27678e").save(roll / "A.jpg")
    (roll / "A.xmp").write_bytes(b"<xmp/>")
    (roll / "B.MTS").write_bytes(b"Undecodable clip")
    for i in range(30):
        Image.new("RGB", (96, 72), (i * 7, 130, 190)).save(roll / f"C{i:02}.bmp")
    for path in roll.iterdir():
        os.utime(path, (1780806645, 1780806645))

    def files():
        return {p: (digest(p), p.stat().st_mtime_ns) for p in roll.iterdir()}

    before = files()
    run("xdotool", "windowsize", "--sync", wid, "1280", "860")
    key("ctrl+i")
    destination(roll)
    expect("32 of 32 checked")
    item = expect("A.ORF", "list item").get_extents(Atspi.CoordType.WINDOW)
    run(
        "xdotool", "mousemove", "--window", wid,
        str(item.x + item.width // 2), str(item.y + item.height // 2),
        "click", "--repeat", "2", "--delay", "85", "1",
    )
    expect("Original file, A.ORF")
    expect("Camera, Atlas Camera")
    expect("Dimensions, 6384 × 4256")
    expect("Size, 63 B")
    expect("Paired with, A.jpg")
    expect("Companion size, ")
    expect("Sidecars, 1")
    expect("Total size, ")
    expect("Modified, ")
    folder = expect(f"Folder, {roll}").get_extents(Atspi.CoordType.WINDOW)
    assert folder.x > 900 and folder.width > 190
    snap("source-pair")
    key("Right")
    expect("Original file, B.MTS")
    expect("Video metadata unavailable")
    expect("Video preview unavailable. You can still import this clip.")
    assert find("Camera, Atlas Camera") is None and find("Paired with,") is None
    expect("Import B.MTS", "check box")
    snap("source-unplayable")
    key("Return")
    expect("32 of 32 checked")

    # Scroll without changing either the cursor or the source checks.
    bar = expect("Import grid scroll position", "slider")
    rect = bar.get_extents(Atspi.CoordType.WINDOW)
    x = str(rect.x + rect.width // 2)
    run(
        "xdotool", "mousemove", "--window", wid, x, str(rect.y + 8),
        "mousedown", "1", "mousemove", "--window", wid, x, str(rect.y + rect.height - 2),
        "mouseup", "1",
    )
    expect("C29.bmp", "list item")
    assert bar.get_current_value() == bar.get_maximum_value()
    assert bar.set_current_value(0)
    expect("A.ORF", "list item")
    expect("32 of 32 checked")

    activate("Import A.ORF", "check box")
    mixed = expect("Day ", "check box")
    wait(
        lambda: mixed.get_state_set().contains(Atspi.StateType.INDETERMINATE),
        "partially checked day",
    )
    expect("31 of 32 checked")
    snap("source-mixed-day")
    activate("Day ", "check box")
    expect("32 of 32 checked")
    activate("Videos", "button")
    expect("32 of 32 checked · 31 hidden")
    activate("None shown", "button")
    expect("31 of 32 checked · 31 hidden")
    assert find("Import 1 To", "button") is None
    activate("All shown", "button")
    activate("All media", "button")
    expect("32 of 32 checked")
    activate("Videos", "button")
    expect("Import 1 To", "button")
    key("ctrl+Return")
    destination(library)
    expect("1 new file")
    activate("Import", "button")
    expect("Imported and verified 1")
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    copied = [p for p in library.rglob("*") if p.is_file()]
    assert len(copied) == 1 and digest(copied[0]) == digest(roll / "B.MTS")
    assert before == files()
    print("Source properties, mixed checks, scrollbar and no-decoder import passed", flush=True)


def make_avchd_card():
    root = work / "AVCHD only card"
    stream = root / "AVCHD" / "BDMV" / "STREAM"
    stream.mkdir(parents=True)
    (root / "Documents").mkdir()
    shutil.copyfile(a, root / "Documents" / "personal.jpg")
    shutil.copyfile(clip, root / "unrelated.mp4")
    run(
        "/usr/bin/ffmpeg", "-nostdin", "-loglevel", "error", "-filter_threads", "1",
        "-threads", "1", "-i", clip, "-t", "2", "-an", "-c:v", "mpeg2video",
        "-threads", "1", "-f", "mpegts", stream / "00041.MTS",
    )
    return root


def check_avchd_card(root: Path):
    stream = root / "AVCHD" / "BDMV" / "STREAM"
    target = work / "Card import"
    target.mkdir()
    expect("1 of 1 checked")
    expect("Day ", "check box")
    assert not find("unrelated.mp4") and not find("personal.jpg")
    activate("Videos", "button")
    key("Home", "Return")
    expect("Original file, 00041.MTS")
    expect(f"Folder, {stream}")
    expect("Play, Space")
    expect("Dimensions, 460 × 260")
    snap("source-avchd")
    key("ctrl+Return")
    destination(target)
    expect("1 new file")
    activate("Import", "button")
    expect("Imported and verified 1")
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    copied = [p for p in target.rglob("*") if p.is_file()]
    assert len(copied) == 1 and digest(copied[0]) == digest(stream / "00041.MTS")
    assert digest(root / "unrelated.mp4") == originals[clip.name]
    assert digest(root / "Documents" / "personal.jpg") == originals[a.name]
    print("AVCHD-only card preview and verified import excluded unrelated siblings", flush=True)


def guided_import():
    """Test the first session, source refresh and read-only report on the real desktop."""
    expect("Getting started", "heading")
    expect("Import from Card", "button")
    expect("Enter, Review only your selection")
    snap("welcome")
    key("F1")
    expect("Keyboard shortcuts", "dialog")
    key("Escape")
    activate("Open Folder", "button")
    destination(source)
    expect("All photos, 4")
    key("m")
    expect("4 of 4 checked")
    activate("Source actions", "button")
    expect("Refresh sources")
    expect("Check photos only")
    key("Escape")

    # Opening preferences twice protects edits even before leaving a field.
    activate("Naming and destinations")
    activate("Name template")
    fill("café_{original}")
    key("ctrl+comma")
    expect("Discard unsaved changes?", "dialog")
    snap("discard-draft")
    key("Return")
    field = expect("", "entry")
    assert Atspi.Text.get_text(field, 0, -1) == "café_{original}"
    key("ctrl+comma")
    activate("Discard changes")
    expect("4 of 4 checked")
    command("Folder and Timeline Dates")
    expect("Folder and timeline dates, Capture date")
    key("Return")
    expect("Folder and timeline dates, Shoot day")
    key("Escape")
    expect("Discard unsaved changes?", "dialog")
    activate("Discard changes")
    expect("4 of 4 checked")

    # Move a verified copy behind the app's back. Deep Check should find the
    # new location and let the user retrieve the missing path without writing.
    run(engine, "import", source, library, "--only", a)
    old = library / a.name
    moved = library / "Filed" / "renamed.jpg"
    moved.parent.mkdir()
    old.rename(moved)
    receipts = run(engine, "history")
    activate("None", "button")
    key("Home", "Right", "space")
    expect("1 of 4 checked")
    key("d")
    expect("Search the library for matching content")
    destination(library)
    expect("1 exact · 2 to review · 1 skipped library path")
    key("v")
    skipped = expect("Skipped library paths · 1", "dialog")
    assert skipped.get_extents(Atspi.CoordType.WINDOW).height < 300
    expect("Skipped · Recorded copy")
    expect(str(old), "label")
    snap("skipped-paths")
    key("ctrl+c", "Escape")
    expect("1 exact · 2 to review · 1 skipped library path")
    key("Escape", "ctrl+f")
    entry = expect("", "entry")
    key("ctrl+v")
    wait(lambda: Atspi.Text.get_text(entry, 0, -1) == str(old), "copied skipped path")
    key("Escape")
    expect("1 of 4 checked")
    assert run(engine, "history") == receipts and digest(moved) == originals[a.name]
    print("First launch, draft recovery and copying a missing path without changing history passed", flush=True)

    # A rescan of two roots keeps old decisions, leaves arrivals unchecked
    # and returns the loupe to the same full path, even with a name collision.
    activate("Add source", "button")
    destination(card)
    expect("2 of 5 checked")
    key("Home", "Right", "Return")
    expect("Previewing 02 still.jpg")
    arrival = card / a.name
    shutil.copyfile(b, arrival)
    expect("Source changed", "button")
    expect("2 of 5 checked")
    key("ctrl+r")
    expect("2 of 6 checked")
    wait(lambda: find("Source changed", "button") is None, "rescan to clear the change notice")
    expect("Previewing 02 still.jpg")
    expect(f"Folder, {source}")
    snap("refresh-preview")
    key("Escape", "ctrl+f")
    fill("02 still")
    expect("02 still.jpg, Photo in ")
    selections = [item for item in tree() if item.get_name().startswith("02 still.jpg, Photo")]
    assert len(selections) == 2 and len({item.get_name() for item in selections}) == 2
    key("Escape")
    expect("2 of 6 checked")
    assert digest(arrival) == originals[b.name] and digest(extra) == extra_digest
    assert originals == {p.name: digest(p) for p in source.iterdir()}
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    print("Two-source refresh preserved checks and the active original, with new items unchecked", flush=True)


def attach():
    visible = wait(
        lambda: run(
            "xdotool", "search", "--onlyvisible", "--name", "Shadowroom", check=False
        ),
        "visible window",
        40,
    ).splitlines()[-1]
    run("xdotool", "windowfocus", "--sync", visible)
    return visible, wait(app_window, "AT-SPI application")


scenario = os.getenv("SHADOWROOM_TEST_CASE")
if scenario == "decisions":
    source, frames, saved = prepare_decisions()
if scenario == "resilience":
    prepare_resilience()
if scenario == "drain":
    prepare_draining()
if scenario == "eyes":
    prepare_eyes()
remote_helper = os.getenv("SHADOWROOM_TEST_REMOTE")
if remote_helper:
    prepare_network(Path(remote_helper))

Atspi.init()
log = work / "app.log"
with log.open("wb") as stream:
    launch = [desktop] if scenario == "guided" else [desktop, source]
    proc = subprocess.Popen(launch, env=env, stdout=stream, stderr=stream)
try:
    wid, window = attach()
    if scenario == "decisions":
        check_decisions(frames, saved)
        sys.exit(0)
    if scenario == "guided":
        guided_import()
        sys.exit(0)
    expect("01 moving.mp4")
    expect("All photos, 4")
    if scenario == "properties":
        source_properties()
        root = make_avchd_card()
        with log.open("ab") as stream:
            proc = subprocess.Popen(
                [desktop, "--card", root], env=env, stdout=stream, stderr=stream
            )
        wid, window = attach()
        check_avchd_card(root)
        sys.exit(0)
    if scenario == "eyes":
        check_eye_actions()
        sys.exit(0)
    if scenario == "drain":
        check_draining("export")
        with log.open("ab") as stream:
            proc = subprocess.Popen(
                [desktop, "--import", source], env=env, stdout=stream, stderr=stream
            )
        wid, window = attach()
        check_draining("import")
        sys.exit(0)
    if scenario == "input":
        context_actions()
        sys.exit(0)
    if scenario == "history":
        import_history_actions()
        sys.exit(0)
    if scenario == "folders":
        folder_actions()
        sys.exit(0)
    if scenario == "files":
        disposable_file_actions()
        sys.exit(0)
    if scenario == "resilience":
        check_failure_and_theme()
        with log.open("ab") as stream:
            proc = subprocess.Popen(
                [desktop, "--import", source], env=env, stdout=stream, stderr=stream
            )
        wid, window = attach()
        expect("4 of 4 checked")
        expect("Switch light or dark theme, now Studio Amber")
        key("Home", "Return")
        transport = expect("Play, Space", "button")
        key("v")

        def running_video():
            transport.clear_cache()
            return transport.get_name() == "Pause, Space"

        wait(running_video, "video playing before the quit shortcut")
        key("ctrl+k")
        fill("A text field during playback")
        key("ctrl+q")
        assert proc.wait(timeout=30) == 0
        print(
            "Theme restart, --import launch and Ctrl+Q during video in a text field passed",
            flush=True,
        )
        sys.exit(0)
    if remote_helper:
        network_flow()
        if os.getenv("SHADOWROOM_TEST_CASE") == "network":
            key("ctrl+q")
            assert proc.wait(timeout=30) == 0
            sys.exit(0)
    time.sleep(0.6)
    snap("catalog")
    side = expect("Library panel width", "slider")
    details = expect("Inspector width", "slider")
    assert side.set_current_value(258)
    wait(lambda: side.get_current_value() == 258, "wider library")
    assert details.set_current_value(345)
    wait(lambda: details.get_current_value() == 345, "wider inspector")
    snap("panels")
    run("xdotool", "windowsize", "--sync", wid, "1250", "480")
    time.sleep(0.3)
    run(
        "xdotool",
        "mousemove",
        "--window",
        wid,
        "110",
        "300",
        "click",
        "--repeat",
        "7",
        "5",
    )
    expect("Grouping…")
    snap("scrolled")
    run("xdotool", "windowsize", "--sync", wid, "1440", "900")
    command("Reset Panel Widths")
    side = expect("Library panel width", "slider")
    wait(lambda: side.get_current_value() == 224, "default panel widths")
    print(
        "Resizable AT-SPI sliders and small-window library scrolling passed", flush=True
    )
    key("l")
    play = expect("Play, Space")
    timeline = expect("Seek video", "slider")
    key("space")

    def transport_name():
        play.clear_cache()
        return play.get_name()

    wait(lambda: transport_name().startswith("Pause"), "playing transport")
    wait(lambda: timeline.get_current_value() > 250, "decoded frames")
    before = snap("playing")
    time.sleep(0.7)
    after = snap("playing2")
    assert ImageChops.difference(before, after).getbbox(), "video canvas did not change"
    key("space")
    wait(lambda: transport_name().startswith("Play"), "paused transport")
    paused_before_seek = snap("pre-seek")
    assert timeline.set_current_value(6300)
    wait(lambda: timeline.get_current_value() >= 6250, "paused seek")

    # A seek updates the slider before the decoder has produced its single frame.
    # Wait for that frame, even when the machine is busy compiling other packages.
    def seek_arrived():
        current = snap("paused")
        if ImageChops.difference(paused_before_seek, current).getbbox():
            return current
        return None

    paused = wait(seek_arrived, "paused frame rendered at seek position")
    time.sleep(0.6)
    assert timeline.get_current_value() == 6300
    assert not ImageChops.difference(paused, snap("paused2")).getbbox(), (
        "pause did not hold"
    )
    key("Escape", "Right")
    expect("02 still.jpg")
    wait(lambda: find("Seek video") is None, "video controls to disappear")
    time.sleep(0.8)
    still = snap("still")
    assert ImageChops.difference(still, paused).getbbox()
    assert still.getpixel((20, 20))[2] > 90, "still image did not render"
    key("4", "p")
    wait(
        lambda: any(
            row.startswith("4\t1\t") and row.endswith(a.name)
            for row in run(engine, "list", source).splitlines()
        ),
        "saved Pick",
    )
    print(
        "Video frames, pause, seek, JPEG handoff and decision save passed", flush=True
    )

    key("g")
    activate("Camera…")
    expect("Alpha, 2")
    snap("cameras")
    activate("Alpha, 2")
    wait(lambda: find("01 moving.mp4") is None, "camera filtering")
    expect("02 still.jpg")
    expect("03 still.jpg")
    activate("Picks, 1")
    wait(lambda: find("03 still.jpg") is None, "camera plus flag")
    activate("All photos, 4")
    expect("01 moving.mp4")
    activate("Grouping…")
    activate("Time only")
    expect("Unsaved changes")
    activate("Apply & Close")
    wait(lambda: find("Time groups,") or find("No bursts"), "time grouping")
    command("Eye Detection Settings")
    expect("Low · clearest")
    snap("eye-controls")
    activate("Low · clearest")
    activate("Apply & Close")
    expect("No closed eyes")
    print(
        "Camera and decision filters, grouping and real eye detection passed",
        flush=True,
    )

    key("Home", "Right", "shift+Right", "c")
    expect("Linked, Shift+C")
    key("alt+2", "shift+c", "Tab", "alt+4")
    expect("Unlinked, Shift+C")
    expect("Zoom 400%")
    expect("Zoom navigator")
    snap("compare-unlinked")
    key("Tab")
    expect("Zoom 200%")
    key("shift+b")
    expect("Zoom 400%")
    key("shift+c", "Tab")
    expect("Linked, Shift+C")
    expect("Zoom 400%")
    key("g")
    expect("All photos, 4")
    print("Linked zoom, independent Compare panes and swap passed", flush=True)

    key("Home", "Right")
    key("shift+F10")
    expect("Rename photos")
    snap("menu")
    key("Escape")
    command("Toggle Trash Destination")
    key("Delete")
    expect("Move 1 to in-app Trash?")
    expect("Move to Trash", "button")
    snap("trash-confirm")
    key("Return")
    expect("All photos, 4")
    assert a.exists()
    key("Delete")
    expect("Move to Trash", "button")
    key("Tab", "Return")
    expect("Trash, 1")
    assert a.exists() and digest(a) == originals[a.name]
    key("ctrl+z")
    expect("Trash, 0")
    expect("All photos, 4")
    key("Home", "Right", "shift+Delete")
    expect("Delete 1 permanently?")
    key("Return")
    assert a.exists()
    print("Cancel-first deletion and in-app Trash with Ctrl+Z passed", flush=True)

    key("shift+F2")
    fill("Renamed.jpg")
    key("Return")
    expect("Rename 1 photo?")
    snap("rename")
    activate("Rename", "button")
    renamed = source / "Renamed.jpg"
    wait(lambda: renamed.exists() and not a.exists(), "rename")
    expect("Renamed.jpg")
    assert digest(renamed) == originals[a.name]
    assert any(
        row.startswith("4\t1\t") and row.endswith(renamed.name)
        for row in run(engine, "list", source).splitlines()
    )
    print("Confirmed rename retained bytes and decisions", flush=True)
    if "undo-move-expect" in run(engine, "features").splitlines():
        key("ctrl+z")
        expect("Undo the last move or rename?")
        snap("undo")
        activate("Undo Move", "button")
        wait(lambda: a.exists() and not renamed.exists(), "guarded undo")
        expect("02 still.jpg")
        assert digest(a) == originals[a.name]
        assert any(
            row.startswith("4\t1\t") and row.endswith(a.name)
            for row in run(engine, "list", source).splitlines()
        )
        print("Guarded rename undo restored location and decisions", flush=True)

    key("m")
    expect("4 of 4 checked")
    key("Home", "shift+Right", "space")
    expect("2 of 4 checked")
    activate("Add source", "button")
    destination(card)
    expect("3 of 5 checked")
    snap("import-grid")
    activate("Naming and destinations")
    activate("Backup destination")
    fill(str(backup))
    key("Return")
    expect("Unsaved changes")
    activate("Add backup destination")
    fill(str(third))
    key("Return")
    activate("Apply & Close")
    key("ctrl+Return")
    destination(library)
    expect("3 new files")
    snap("import-plan")
    activate("Import", "button")
    wait(
        lambda: all(
            len(list(path.rglob("*.jpg"))) == 3 for path in (library, backup, third)
        ),
        "three checked files and their backups",
    )
    expect("Imported and verified 3")
    assert not list(library.rglob("*.mp4"))
    hashes = {digest(p) for p in library.rglob("*.jpg")}
    assert extra_digest in hashes and digest(extra) == extra_digest
    assert (
        hashes
        == {digest(p) for p in backup.rglob("*.jpg")}
        == {digest(p) for p in third.rglob("*.jpg")}
    )
    snap("imported")
    print(
        "Multi-source checked import, dry-run and two verified backups passed",
        flush=True,
    )

    key("ctrl+a", "ctrl+e")
    destination(export)
    key("ctrl+q")
    assert proc.wait(timeout=30) == 0
    assert {digest(p) for p in export.glob("*.jpg")} == {
        digest(p) for p in library.rglob("*.jpg")
    }
    assert digest(clip) == originals[clip.name] and digest(b) == originals[b.name]
    print("Quit drained the export and original media hashes match", flush=True)
except Exception:
    if proc.poll() is None:
        try:
            snap("error")
            print(
                [(node.get_role_name(), node.get_name()) for node in tree()],
                file=sys.stderr,
            )
        except (GLib.Error, OSError, RuntimeError) as exc:
            print("Diagnostic capture failed", exc, file=sys.stderr)
    print(log.read_text(errors="replace")[-2400:], file=sys.stderr)
    raise
finally:
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    Atspi.exit()
