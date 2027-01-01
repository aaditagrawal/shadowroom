"""Exercise the real BloodUI window, OS accessibility tree and quit shortcut."""

import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

root, app, temp = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3])
bin_dir = root / "target/blood-native/bin"
output = (
    Path(os.environ["BLOOD_SMOKE_OUTPUT"]) if os.getenv("BLOOD_SMOKE_OUTPUT") else None
)
if output:
    output.mkdir(parents=True, exist_ok=True)
env = os.environ.copy()
for key in (
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "TMPDIR",
    "SHADOWROOM_STATE_DIR",
    "SHADOWROOM_CONFIG_DIR",
    "SHADOWROOM_CACHE_DIR",
    "PHOTONIC_ENGINE_CACHE",
    "PHOTONIC_PROFILE_DIR",
    "PHOTONIC_AUTOMATION_DIR",
    "SHADOWROOM_AUTOMATION_DIR",
    "SHADOWROOM_IPC_DIR",
    "PHOTONIC_REMOTE_CACHE",
):
    folder = temp / key
    folder.mkdir(mode=0o700)
    env[key] = str(folder)
env.update(G_DEBUG="fatal-criticals", MAGICK_THREAD_LIMIT="1", LP_NUM_THREADS="2")
photos = temp / "Test library"
photos.mkdir()
sources = {}
for index, colors in enumerate(
    ("#0b4a64-#ffb672", "#532b76-#eb8c64", "#612949-#7ce4ac")
):
    photo = photos / f"Test {index + 1}.jpg"
    subprocess.run(
        [
            "magick",
            "-size",
            "900x600",
            "gradient:" + colors,
            "-fill",
            "#fff1ab",
            "-draw",
            f"circle {250 + index * 100},240 {300 + index * 100},240",
            "-quality",
            "94",
            str(photo),
        ],
        check=True,
        env=env,
    )
    sources[photo] = hashlib.sha256(photo.read_bytes()).digest()


def run(*args, check=True):
    return subprocess.run(
        args, check=check, env=env, text=True, capture_output=True, timeout=12
    ).stdout.strip()


def children(a):
    return [
        child for i in range(a.get_child_count()) if (child := a.get_child_at_index(i))
    ]


def wait_for(find, label, timeout=18):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise AssertionError(f"window exited with {proc.returncode} before {label}")
        if result := find():
            return result
        time.sleep(0.06)
    raise AssertionError(f"timed out waiting for {label}")


def active_window():
    for a in children(Atspi.get_desktop(0)):
        if a.get_process_id() == proc.pid and a.get_child_count():
            return a.get_child_at_index(0)
    return None


def controls():
    window.clear_cache()
    return children(window)


def key(seq):
    run("xdotool", "key", "--clearmodifiers", "--delay", "55", seq)


def info():
    return [
        (
            c.get_role_name(),
            c.get_name(),
            c.get_n_actions(),
            c.get_state_set().contains(Atspi.StateType.FOCUSED),
        )
        for c in controls()
    ]


def capture(phase):
    if output:
        run("import", "-window", wid, str(output / f"{app}-{phase}.png"))
        with (output / f"{app}-{phase}.txt").open("w") as out:
            for item in info():
                print(*item, sep="\t", file=out)


Atspi.init()
# A software-rendered frame can be delayed while several native builds are running.
Atspi.set_timeout(8000, 15000)
log = temp / "desktop.log"
with log.open("wb") as f:
    proc = subprocess.Popen(
        [root / "scripts/blood-native/run", photos], stdout=f, stderr=f, env=env
    )
try:
    wid = wait_for(
        lambda: run(
            "xdotool", "search", "--onlyvisible", "--name", app, check=False
        ).splitlines(),
        "visible X11 window",
        35,
    )[-1]
    run("xdotool", "windowfocus", "--sync", wid)
    window = wait_for(active_window, "AT-SPI application")
    wait_for(lambda: len(controls()) > 4, "accessible controls")
    wait_for(
        lambda: any("Test 1" in c.get_name() for c in controls()), "the first photo"
    )
    # Wait for the asynchronous decoder, then check for an actual redraw.
    time.sleep(1.1)

    def click_open():
        opener = next(
            c
            for c in controls()
            if c.get_name().startswith(
                ("Open folder, Ctrl+O", "Open photographs, Ctrl+O")
            )
        )
        bounds = opener.get_extents(Atspi.CoordType.WINDOW)
        assert bounds.width > 0 and bounds.height > 0
        x = str(bounds.x + bounds.width // 2)
        y = str(bounds.y + bounds.height // 2)
        run("xdotool", "mousemove", "--window", wid, x, y, "click", "1")
        wait_for(
            lambda: any(c.get_role_name() == "entry" for c in controls()),
            "pointer opening the file dialog at the accessible coordinates",
            5,
        )
        key("Escape")
        wait_for(
            lambda: (
                any(c.get_name().startswith("Open ") for c in controls())
                and all(c.get_role_name() != "entry" for c in controls())
            ),
            "dialog dismissed",
            5,
        )
        print(f"Pointer at accessible center ({x}, {y}) and Escape passed", flush=True)

    click_open()
    tree = info()
    print(
        f"{app} • {window.get_name()} • {len(tree)} controls • "
        f"{sum(x[2] > 0 for x in tree)} actionable",
        flush=True,
    )
    assert sum(x[2] > 0 for x in tree) >= 3
    capture("main")
    if app == "shadowroom":
        photo = next(
            c
            for c in controls()
            if c.get_role_name() == "list item"
            and c.get_name().startswith("Test 1.jpg")
        )
        bounds = photo.get_extents(Atspi.CoordType.WINDOW)
        assert bounds.width > 0 and bounds.height > 0

        def menu_visible():
            return any(
                c.get_name().startswith("Pin for comparison") for c in controls()
            )

        def close_actions():
            key("Escape")
            wait_for(
                lambda: (
                    not menu_visible()
                    and any(c.get_name().startswith("Test 1.jpg") for c in controls())
                ),
                "return to the catalog",
            )

        run(
            "xdotool",
            "mousemove",
            "--window",
            wid,
            str(bounds.x + bounds.width // 2),
            str(bounds.y + bounds.height // 2),
            "click",
            "3",
        )
        wait_for(menu_visible, "right-click photo menu")
        close_actions()
        key("Menu")
        wait_for(menu_visible, "keyboard photo menu")
        close_actions()
        print("Secondary click and Menu at the accessible photo passed", flush=True)
    match_name = "Exposure" if app == "photonic" else "Decisions"
    slider = next(
        c
        for c in controls()
        if c.get_role_name() == "slider" and c.get_name().startswith(match_name)
    )
    target = 1.3 if app == "photonic" else 2.0
    assert slider.get_minimum_value() <= target <= slider.get_maximum_value()
    assert slider.set_current_value(target)
    wait_for(
        lambda: abs(slider.get_current_value() - target) < 1e-6, "numeric value change"
    )
    print("Set via AT-SPI", match_name, slider.get_current_value(), flush=True)
    if app == "shadowroom":
        key("Escape")
        key("4")

        def four_star_pick(picked):
            for item in controls():
                if item.get_role_name() != "list item":
                    continue
                name = item.get_name()
                if name.startswith("Test ") and ", 4 stars" in name:
                    return (", picked" in name) == picked
            return False

        wait_for(lambda: four_star_pick(False), "four-star rating")
        key("F13")
        wait_for(lambda: four_star_pick(True), "F13 to pick the same photograph")
        print("Rating and F13 pick reflected in the accessible name", flush=True)
    key("Tab")
    wait_for(lambda: any(row[3] for row in info()), "visible keyboard focus")
    first_focus = next(row[1] for row in info() if row[3])
    key("Tab")
    wait_for(
        lambda: any(row[3] and row[1] != first_focus for row in info()),
        "next focus target",
    )
    key("shift+Tab")
    wait_for(
        lambda: any(row[3] and row[1] == first_focus for row in info()),
        "reverse focus back to the same control",
    )
    print("Tab and Shift+Tab round trip passed", flush=True)
    candidate = next(
        (
            c
            for c in controls()
            if c.get_n_actions()
            and c.get_state_set().contains(Atspi.StateType.ENABLED)
            and not c.get_state_set().contains(Atspi.StateType.FOCUSED)
        ),
        None,
    )
    assert candidate and candidate.grab_focus()

    def focused():
        candidate.clear_cache()
        return candidate.get_state_set().contains(Atspi.StateType.FOCUSED)

    wait_for(focused, "screen reader focus")
    print("Focused via AT-SPI", candidate.get_name(), flush=True)
    opener = next(
        c
        for c in controls()
        if c.get_name().startswith(("Open folder, Ctrl+O", "Open photographs, Ctrl+O"))
    )
    assert opener.do_action(0)
    wait_for(
        lambda: any(
            c.get_role_name() in ("dialog", "entry", "text") for c in controls()
        ),
        "open dialog",
    )
    capture("dialog")
    entry = wait_for(
        lambda: next((c for c in controls() if c.get_role_name() == "entry"), None),
        "path input",
    )
    assert Atspi.EditableText.set_text_contents(entry, "Résumé")
    wait_for(
        lambda: Atspi.Text.get_text(entry, 0, -1) == "Résumé", "accessible text change"
    )
    assert Atspi.Text.get_character_count(entry) == 6
    assert Atspi.EditableText.set_text_contents(entry, "")
    wait_for(lambda: Atspi.Text.get_text(entry, 0, -1) == "", "clear accessible text")
    print("Dialog Unicode editing and clear OK", flush=True)
    key("ctrl+q")
    assert proc.wait(timeout=20) == 0
    for photo, before in sources.items():
        assert hashlib.sha256(photo.read_bytes()).digest() == before
    if app == "shadowroom":
        listing = run(bin_dir / "shadowroom-engine", "list", photos)
        assert any(line.startswith("4\t1\t") for line in listing.splitlines()), listing
    else:
        folder = Path(env["XDG_CONFIG_HOME"]) / "photonic-blood" / "edits"
        records = [json.loads(p.read_text()) for p in folder.glob("*.json")]
        assert any(doc["edit"]["exposure"] == 13 for doc in records), records
    print("Dialog quit, save drain and original file hashes OK", flush=True)
except BaseException:
    if proc.poll() is None:
        try:
            capture("error")
            print("Accessible tree", info()[:18], file=sys.stderr)
        except (
            NameError,
            GLib.Error,
            RuntimeError,
            OSError,
            subprocess.SubprocessError,
        ) as exc:
            print("Could not inspect failed window", exc, file=sys.stderr)
    print(log.read_text(errors="replace")[-2200:], file=sys.stderr)
    raise
finally:
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    if output:
        (output / f"{app}.log").write_bytes(log.read_bytes())
    Atspi.exit()
