"""End-to-end check of automation: MCP server -> running desktop -> engine, with generated photos only.

Needs a display. uv run --no-project python desktop-blood/live_check.py /abs/shadowroom /abs/shadowroom-mcp /abs/shadowroom-engine [/abs/shadowroom-remote]
With the helper, network libraries are checked too: a generated `ssh` in a private PATH starts it on this computer, so nothing
is ever connected to another one.
"""
import hashlib, json, os, pathlib, shlex, shutil, socket, stat, struct, subprocess, sys, tempfile, time, zlib

desktop, server, engine = sys.argv[1:4]
helper = sys.argv[4] if len(sys.argv) > 4 else ""
passed = 0


def ok(what, condition, detail=""):
    global passed
    if not condition:
        raise SystemExit(f"FAILED: {what}\n{str(detail)[:3000]}")
    passed += 1


def png(shade, w=64, h=48):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
    rows = b"".join(b"\0" + bytes([shade % 256, (shade * 7) % 256, 90] * w) for _ in range(h))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


def tree(folder):
    return {str(p.relative_to(folder)): (hashlib.sha256(p.read_bytes()).hexdigest(), p.stat().st_mtime_ns) for p in sorted(folder.rglob("*")) if p.is_file()}


class Client:
    def __init__(self, env):
        self.p = subprocess.Popen([server], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env)
        self.n = 0
        self.send("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "live-check", "version": "1"}})

    def send(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}).encode() + b"\n")
        self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())

    def call(self, name, /, **args):
        began = time.monotonic()
        r = self.send("tools/call", {"name": name, "arguments": args})["result"]
        if time.monotonic() - began > 1:
            print(f"slow: {name} {str(args)[:80]} took {time.monotonic() - began:.1f} s", file=sys.stderr)
        return r

    def good(self, name, /, **args):
        r = self.call(name, **args)
        ok(f"{name} {str(args)[:200]}", r["isError"] is False, r)
        return r["structuredContent"]

    def bad(self, part, name, /, **args):
        r = self.call(name, **args)
        ok(f"{name} {str(args)[:200]} is refused with {part}", r["isError"] and part in r["content"][0]["text"], r)

    def until(self, what, test, tool="workspace_state", seconds=20, **args):
        end = time.monotonic() + seconds
        while True:
            r = self.call(tool, **args)
            if r["isError"] and "not running" in r["content"][0]["text"] and time.monotonic() < end:
                time.sleep(0.03)
                continue
            state = self.good(tool, **args)
            if test(state):
                return state
            ok(f"{what} in time", time.monotonic() < end, json.dumps(state))
            time.sleep(0.03)

    def durable(self):
        return self.until("decisions are saved", lambda s: s["persistence"]["state"] == "durable")


tmp = pathlib.Path(tempfile.mkdtemp(prefix="shadowroom-live-", dir=os.environ.get("TMPDIR"))).resolve()
running = []
try:
    photos, card, out, many = (tmp / n for n in ("photos", "card", "out", "many"))
    for d in (photos / "sub", card, out, many):
        d.mkdir(parents=True)
    for n, name in enumerate(["a.png", "b 📷.png", "c.png", "d.png", "sub/e.png"]):
        (photos / name).write_bytes(png(20 * n))
        os.utime(photos / name, (1_700_000_000 + n * 60, 1_700_000_000 + n * 60))
    shutil.copy2(photos / "a.png", photos / "sub/copy.png")
    for n in range(3):
        (card / f"card{n}.png").write_bytes(png(100 + n))
    for n in range(300):
        (many / f"{n:03}.png").write_bytes(png(n, 8, 8))
    config = tmp / "config"
    env = {k: v for k, v in os.environ.items() if k in ("PATH", "DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "XAUTHORITY", "LD_LIBRARY_PATH", "TMPDIR")}
    env |= {"HOME": str(tmp / "home"), "SHADOWROOM_CONFIG_DIR": str(config), "SHADOWROOM_CACHE_DIR": str(tmp / "cache"), "SHADOWROOM_STATE_DIR": str(tmp / "state"), "SHADOWROOM_ENGINE": engine}
    # Copies wait a moment while this file exists.
    slow, wrapper = tmp / "slow", tmp / "engine"
    wrapper.write_text(f"#!/bin/sh\nif [ \"$1\" = import ] && [ \"$2\" != --dry-run ] && [ -e '{slow}' ]; then sleep 1; fi\nexec '{engine}' \"$@\"\n")
    wrapper.chmod(0o755)
    env["SHADOWROOM_ENGINE"] = str(wrapper)
    # The only ssh that the desktop can find: it takes one command for one made-up host, and writes down each call.
    tools, far = tmp / "tools", tmp / "far photos"
    tools.mkdir()
    far.mkdir()
    for n, name in enumerate(["x.png", "y.png"]):
        (far / name).write_bytes(png(50 + n))
    agent = tools / "shadowroom-remote"
    agent.symlink_to(helper or "/nonexistent/shadowroom-remote")
    words = [str(agent), "serve", "--stdio", "--no-discover", "--root", str(far), "--state-dir", str(tmp / "far state")]
    calls = tools / "calls"
    calls.write_text("")
    (tools / "approved").write_text(json.dumps(words))
    (tools / "ssh").write_text(f"""#!{os.path.realpath(sys.executable)} -I
import json, os, pathlib, shlex, sys
here = pathlib.Path(__file__).parent
with (here / "calls").open("a") as f:
    f.write("call\\n")
if (here / "denied").exists():
    sys.exit("ssh: Permission denied (generated)")
if (here / "hang").exists():
    # Like ssh to a host that is silent: it stays until its input is closed.
    sys.stdin.buffer.read()
    with (here / "ended").open("a") as f:
        f.write("ended\\n")
    sys.exit(255)
words = shlex.split(sys.argv[-1])
if sys.argv[-2] != "studio.invalid" or words != json.loads((here / "approved").read_text()):
    sys.exit("not the approved command")
os.execv(words[0], words)
""")
    (tools / "ssh").chmod(0o700)
    env["PATH"] = f"{tools}:{env['PATH']}"
    env["SHADOWROOM_REMOTE"] = str(agent)
    features = subprocess.run([engine, "features"], capture_output=True, text=True, env=env, check=True).stdout.split()
    manifest = config / "automation.json"
    before, card_before, many_before = tree(photos), tree(card), tree(many)

    def start(folder):
        p = subprocess.Popen([desktop, str(folder)], env=env, stderr=subprocess.PIPE)
        running.append(p)
        return p

    def stored(folder):
        lines = subprocess.run([engine, "list", "--labels", str(folder)], capture_output=True, text=True, env=env, check=True).stdout.splitlines()
        return {line.split("\t")[3]: tuple(line.split("\t")[:3]) for line in lines}

    c = Client(env)
    c.bad("not running", "workspace_state")
    app = start(photos)
    end = time.monotonic() + 20
    while not manifest.exists():
        ok("the desktop starts", app.poll() is None and time.monotonic() < end, app.stderr.read() if app.poll() is not None else "no manifest")
        time.sleep(0.02)
    c.until("the folder opens", lambda s: s["total"] == 6)
    s = c.durable()
    ok("state", s["library"] == str(photos) and s["view"] == "grid" and s["persistence"]["state"] == "durable", s)

    # Who gets in
    ok("private files", all(stat.S_IMODE((config / n).stat().st_mode) == 0o600 for n in ("automation.json", "automation.lock")))
    told = json.loads(manifest.read_text())
    host, port = told["address"].split(":")
    ok("loopback only", host == "127.0.0.1" and told["pid"] == app.pid)

    def raw(data):
        with socket.create_connection((host, int(port)), 5) as k:
            k.sendall(data)
            return k.makefile("rb").readline()

    ok("a wrong key is refused", b"Authentication failed" in raw(json.dumps({"token": "0" * 64, "method": "quit", "params": {}}).encode() + b"\n"))
    ok("no key is refused", b"Authentication failed" in raw(b'{"method":"workspace_state"}\n'))
    ok("not JSON", b"Invalid IPC JSON" in raw(b"GET / HTTP/1.1\r\n\r\n"))
    second = start(photos)
    line = next((text for text in second.stderr if text.startswith(b"shadowroom:")), b"")
    ok("a second desktop leaves the first one's door alone", b"already running" in line and json.loads(manifest.read_text()) == told, line)
    second.kill()
    second.wait()

    # Reading and decisions
    page = c.good("library_list", scope="all")["photos"]
    ids = {pathlib.Path(p["path"]).name: p["id"] for p in page}
    ok("photos", len(ids) == 6 and page[0]["flag"] == "none", page)
    got = c.good("photo_get", id=ids["b 📷.png"])
    ok("metadata", got["photo"]["metadata"]["width"] == 64 and got["unsaved"] is False, got)
    r = c.good("rate", rating=4, ids=[ids["a.png"], ids["c.png"]])
    ok("changed", r["changed_ids"] == [ids["a.png"], ids["c.png"]], r)
    c.good("select", id=ids["d.png"])
    c.good("flag", flag="pick")
    c.good("label", label="purple")
    c.durable()
    now = stored(photos)
    ok("the engine has them", now[str(photos / "a.png")][0] == "4" and now[str(photos / "d.png")] == ("0", "1", "purple"), now)
    c.good("undo"), c.good("undo")
    c.durable()
    ok("undo is saved", stored(photos)[str(photos / "d.png")] == ("0", "0", "none"))
    c.good("redo"), c.good("redo")
    c.durable()
    c.bad("Unknown photo ID", "rate", rating=1, ids=[ids["a.png"], 999])
    ok("nothing of it was saved", stored(photos)[str(photos / "a.png")][0] == "4")

    # Views
    ok("picks", c.good("filter", filter="picks")["workspace"]["filtered_count"] == 1)
    ok("folder", c.good("filter", filter="all", folder=str(photos / "sub"))["workspace"]["filtered_count"] == 2)
    c.good("filter", clear_folder=True)
    for mode in ("loupe", "compare", "survey", "grid"):
        ok(mode, c.good("view", mode=mode)["workspace"]["view"] == mode)
    ok("zoom", c.good("zoom", mode="custom", percent=250)["workspace"]["zoom_percent"] == 250)
    c.good("zoom", mode="fit")
    c.good("pin", id=ids["c.png"])
    ok("reference", c.good("workspace_state")["reference_id"] == ids["c.png"])
    c.good("settings_set", settings={"theme": "High Contrast Light", "text_size": 125, "thumbnail_size": 300})
    c.durable()
    kept = (config / "settings").read_text()
    ok("settings are kept", "theme\t3\n" in kept and "text\t125\n" in kept, kept)
    ok("settings", c.good("settings_get")["thumbnail_size"] == 300)
    ok("previews", c.until("previews load", lambda s: s["ready"] >= 1 and s["active"] == 0 and s["queued"] == 0, "cache_stats")["errors"] == 0)

    # Checks
    if "duplicates" in features:
        c.good("duplicates", action="scan")
        s = c.until("duplicates", lambda s: s["duplicate_scan"]["phase"] == "completed")
        ok("one pair", s["duplicate_scan"]["groups"] == [sorted([ids["a.png"], ids["copy.png"]])], s["duplicate_scan"])
        ok("only duplicates", c.good("filter", duplicates_only=True)["workspace"]["filtered_count"] == 2)
        c.good("filter")
    if "groups" in features:
        c.good("group", mode="time", gap_ms=60_000)
        s = c.until("groups", lambda s: s["grouping_state"] == "ready")
        ok("one group", s["groups"] == [[ids[n] for n in ("a.png", "b 📷.png", "c.png", "d.png")]], s["groups"])
        c.good("group", mode="off")
    if "app-trash" in features:
        c.good("trash", trashed=True, ids=[ids["c.png"]])
        s = c.durable()
        ok("in Trash", s["trash_count"] == 1 and s["total"] == 5 and (photos / "c.png").exists(), s)
        c.good("filter", filter="trash")
        ok("Trash is a view", [p["id"] for p in c.good("library_list")["photos"]] == [ids["c.png"]])
        c.good("trash", trashed=False, ids=[ids["c.png"]])
        ok("restored", c.durable()["trash_count"] == 0)
        c.good("filter", filter="all")

    # Exports
    for bad in ("relative", str(out) + "/../x"):
        ok("bad destination", c.call("export_picks", destination=bad)["isError"])
    c.good("flag", flag="pick", ids=[ids["a.png"]])
    c.good("export_picks", destination=str(out))
    c.good("export_xmp", destination=str(out), ids=[ids["a.png"]])
    s = c.until("exports", lambda s: len(s["export_jobs"]) == 2 and all(j["state"] == "completed" for j in s["export_jobs"]))
    ok("copies", {"a.png", "d.png", "a.xmp"} <= {p.name for p in out.iterdir()} and (out / "a.png").read_bytes() == (photos / "a.png").read_bytes(), list(out.iterdir()))
    copied = tree(out)
    c.good("export_picks", destination=str(out))
    s = c.until("the second export ends", lambda s: s["export_jobs"][-1]["state"] == "failed")
    ok("nothing is overwritten", "already exists" in s["export_jobs"][-1]["error"] and all(tree(out)[k] == v for k, v in copied.items()), s["export_jobs"])

    # Import from a card
    c.good("ingest_scan", path=str(card))
    s = c.until("scan", lambda s: not s["scanning"], "ingest_status")
    ok("scan", s["total"] == 3 and s["items"][0]["size"] > 0 and s["scan"]["state"] == "completed", s)
    library = tmp / "library"
    c.bad("separate folders", "ingest_plan", options={"library_root": str(card / "x")})
    options = {"library_root": str(library), "folder_template": "", "file_template": "{original}"}
    if "import-only" in features:
        options["selected_ids"] = [0, 2]
    spare = [tmp / "backup 1", tmp / "backup 2"] if "backup" in features else []
    c.good("ingest_plan", options=options | {"backup_roots": [str(b) for b in spare]})
    s = c.until("plan", lambda s: s["plan"]["state"] != "planning", "ingest_status")
    ok("plan", s["plan"]["ready"] and not list(tmp.glob("library/*.png")), s["plan"])
    c.good("ingest_start")
    s = c.until("import", lambda s: s["results"], "ingest_status")
    want = {"card0.png", "card2.png"} if "import-only" in features else {f"card{n}.png" for n in range(3)}
    ok("imported", s["results"][0]["state"] == "completed" and {p.name for p in library.rglob("*.png")} == want, s["results"])
    for b in spare:
        ok("each backup is complete", {p.name: p.read_bytes() for p in b.rglob("*.png")} == {n: (card / n).read_bytes() for n in want}, list(b.rglob("*")))
    if "mark-imported" in features:
        # One backup lost a file. Nothing is new, and the import still brings it back.
        lost = next(spare[1].rglob("card0.png"))
        lost.unlink()
        c.good("ingest_plan", options=options | {"backup_roots": [str(b) for b in spare]})
        s = c.until("plan", lambda s: s["plan"]["state"] != "planning", "ingest_status")
        ok("a backup is missing", s["plan"]["new"] == 0 and s["plan"]["backups_missing"], s["plan"])
        c.good("ingest_start")
        c.until("repaired", lambda s: len(s["results"]) == 2, "ingest_status")
        ok("the backup is back", lost.read_bytes() == (card / "card0.png").read_bytes())
    c.bad("Eject", "eject", path=str(card)) if "drives" not in features else c.good("eject", path=str(card))
    s = c.until("eject", lambda s: s["eject"] and s["eject"]["state"] != "running", "ingest_status")
    ok("only drives are ejected", s["eject"]["state"] == "failed" and "not a discovered removable" in s["eject"]["error"], s["eject"])

    if "import-history" in features:
        c.good("ingest_history", limit=2)
        s = c.until("history", lambda s: s["history"] and s["history"]["state"] != "running", "ingest_status")
        ok("history", len(s["history"]["files"]) == 2 and s["history"]["files"][0]["source"].startswith(str(card)), s["history"])
    # A slow engine shows what happens in the middle of a copy
    if "import-only" in features:
        cards = []
        for n in range(3):
            cards.append(tmp / f"slow{n}")
            cards[n].mkdir()
            (cards[n] / f"s{n}.png").write_bytes(png(200 + n))
        for source in cards:
            c.good("ingest_scan", path=str(source))
            c.until("scan", lambda s: s["scan"]["state"] == "completed", "ingest_status")
            c.good("ingest_plan", options=options | {"selected_ids": [0]})
            c.until("plan", lambda s: s["plan"]["state"] == "ready", "ingest_status")
            slow.write_text("1")
            c.good("ingest_start")
        s = c.good("ingest_status")
        ok("one copies, two wait", s["progress"]["path"] == str(cards[0]) and [j["path"] for j in s["queue"]] == [str(cards[1]), str(cards[2])], s)
        c.bad("already importing", "ingest_start")
        if pathlib.Path("/proc/net/tcp").exists():
            rows = [line.split() for line in open("/proc/net/tcp").read().splitlines()[1:]]
            door = {f"socket:[{r[9]}]" for r in rows if r[1].endswith(f":{int(port):04X}") and r[3] == "0A"}
            children = subprocess.run(["pgrep", "-P", str(app.pid)], capture_output=True, text=True).stdout.split()
            held = {os.readlink(f) for pid in children for f in pathlib.Path(f"/proc/{pid}/fd").glob("*") if os.path.lexists(f)}
            ok("no child has the door", len(door) == 1 and children and not door & held, (door, children, held))
        c.good("ingest_pause")
        ok("paused", c.good("ingest_status")["progress"]["state"] == "paused")
        time.sleep(1.2)
        ok("nothing goes on while paused", not (library / "s0.png").exists())
        c.good("ingest_dequeue", path=str(cards[1]))
        c.good("ingest_resume")
        c.until("resumed copy", lambda s: any(j["path"] == str(cards[0]) and j["state"] == "completed" for j in s["results"]), "ingest_status")
        c.until("the next one runs", lambda s: s["progress"] and s["progress"]["path"] == str(cards[2]), "ingest_status")
        c.good("ingest_cancel")
        s = c.until("cancelled", lambda s: not s["progress"], "ingest_status")
        ok("only the first arrived", (library / "s0.png").exists() and not (library / "s1.png").exists() and not (library / "s2.png").exists(), s["results"])
        slow.unlink()
        c.good("ingest_retry_failed", source=str(cards[2]))
        c.until("retried", lambda s: (library / "s2.png").exists() and not s["progress"], "ingest_status")

    if "mark-imported" in features:
        c.good("ingest_scan", path=str(card))
        rows = c.until("scanned again", lambda s: s["scan"]["state"] == "completed", "ingest_status")["items"]
        c.good("ingest_mark_imported", ids=[r["id"] for r in rows])
        s = c.until("marked", lambda s: s["marking"]["state"] != "running", "ingest_status")
        ok("all are marked", s["marking"]["state"] == "completed" and s["marking"]["completed"] == len(rows) and all(r["seen"] for r in s["items"]), s)
        c.good("ingest_plan", options={"library_root": str(tmp / "never")})
        s = c.until("planned after marking", lambda s: s["plan"]["state"] != "planning", "ingest_status")
        ok("marked photos are not new", s["plan"]["new"] == 0 and s["plan"]["seen"] == len(rows), s)
        c.bad("imported before", "ingest_start")
        ok("marking copies nothing", not (tmp / "never").exists())

    # Themes, panels and other preferences
    family = tmp / "family.json"
    family.write_text('{"name":"Pair",/* two */"themes":[{"name":"Pair Night","style":{"text":"#abcdef"}},{"name":"Pair Day","appearance":"light","style":{},},]}')
    r = c.good("theme_import", path=str(family))
    ok("theme in use", r["theme"] == "Pair Night" and r["persisted_family"] and c.good("workspace_state")["theme"] == "Pair Night", r)
    kept = list((config / "themes").iterdir())
    ok("a private copy", len(kept) == 1 and kept[0].read_bytes() == family.read_bytes() and stat.S_IMODE(kept[0].stat().st_mode) == 0o600, kept)
    family.write_text('{"name":"Broken"')
    c.bad("Invalid Zed theme JSON", "theme_import", path=str(family))
    c.bad("Theme import", "theme_import", path=str(tmp / "none.json"))
    ok("only good themes are kept", list((config / "themes").iterdir()) == kept)
    r = c.good("settings_set", settings={"sidebar_width": 260, "trash_mode": "in_app", "ingest_backup_roots": [str(out / "b1"), str(out / "b2")]})
    ok("settings", r["settings"]["sidebar_width"] == 260 and "Pair Day" in r["settings"]["themes"] and len(r["settings"]["ingest_backup_roots"]) == 2, r)
    c.good("command", name="reset_layout")
    ok("layout is reset", c.good("settings_get")["sidebar_width"] == 224)
    c.good("command", name="open_theme_picker")
    c.good("command", name="close_overlay")

    # A host on the network
    host_args = {"id": "studio", "display_name": "Studio", "ssh_alias": "studio.invalid", "remote_command": shlex.join(words)}
    c.bad("SSH alias", "remote_host_add", **(host_args | {"ssh_alias": "-oProxyCommand=x"}))
    c.bad("remote_command must be", "remote_host_add", **(host_args | {"remote_command": "sh -c id"}))
    c.bad("unknown field", "remote_host_add", **(host_args | {"local_program": "/bin/sh"}))
    ok("saved, not connected", c.good("remote_host_add", **host_args)["state"] == "offline")
    c.bad("already exists", "remote_host_add", **host_args)
    for f in (config / "hosts/studio.json", config / "remote-hosts.json"):
        ok(f"{f.name} is private", stat.S_IMODE(f.stat().st_mode) == 0o600)
    c.bad("Unknown remote host", "remote_connect", host="other")
    c.bad("remote_connect first", "remote_index", host="studio", root="x")
    ok("no ssh so far", calls.read_text() == "")

    def settled():
        return c.until("the host answers", lambda s: not s["host"]["operation"], "remote_status", host="studio")["host"]

    if helper:
        far_before = tree(far)
        (tools / "denied").write_text("")
        c.good("remote_connect", host="studio")
        s = settled()
        ok("a refusal is an error", s["state"] == "error" and s["error"], s)
        (tools / "denied").unlink()
        c.good("remote_connect", host="studio")
        s = settled()
        ok("roots", s["state"] == "connected" and len(s["roots"]) == 1 and s["roots"] == c.good("remote_roots", host="studio")["roots"], s)
        root = s["roots"][0]["id"]
        c.bad("Unknown root id", "remote_index", host="studio", root=root + "x")
        c.good("remote_index", host="studio", root=root)
        s = settled()
        ok("library", s["library_open"] and s["photos"] == 2 and not s["offline"], s)
        rows = c.good("library_list")["photos"]
        ok("remote photos", [p["filename"] for p in rows] == ["x.png", "y.png"] and all(p["path"].startswith("remote://") for p in rows), rows)
        for name, args in [("trash", {"trashed": True}), ("export_xmp", {"destination": str(out)}), ("ingest_scan", {"path": str(card)}), ("duplicates", {"action": "scan"})]:
            c.bad("network library is open", name, **args)
        c.good("rate", rating=4, ids=[rows[1]["id"]])
        c.good("flag", flag="pick", ids=[rows[1]["id"]])
        c.durable()
        c.good("remote_sync", host="studio", root=root, full=True)
        ok("synced", settled()["library_open"])
        used = calls.read_text()
        c.good("remote_open", host="studio", root=root)
        s = settled()
        ok("saved metadata", s["library_open"] and s["offline"] and s["next_offset"] is None, s)
        ok("the decision is local and stays", [(p["rating"], p["flag"]) for p in c.good("library_list")["photos"]] == [(0, "none"), (4, "pick")])
        c.good("remote_connect", host="studio", offline=True)
        ok("saved roots", settled()["roots"][0]["id"] == root)
        ok("offline needs no ssh", calls.read_text() == used and len(used.split()) == 4, used)
        c.bad("remote_disconnect first", "remote_host_remove", host="studio")
        c.good("remote_disconnect", host="studio")
        c.until("the local folder is back", lambda s: s["library"] == str(photos) and not s["indexing"] and not s["network"]["active"])
        ok("nothing changed on the host", tree(far) == far_before)
        c.good("trash", trashed=False, ids=[ids["a.png"]])
    else:
        print("network libraries not checked: no shadowroom-remote given", file=sys.stderr)

    # Another folder, IDs that stay, and quitting with work left
    c.good("import", path=str(many))
    c.bad("Unknown photo ID", "rate", rating=1, ids=[ids["a.png"]]) if c.until("opened", lambda s: s["library"] == str(many) and not s["indexing"]) else None
    numbers = [p["id"] for p in c.good("library_list", limit=1000)["photos"]]
    ok("new IDs", len(numbers) == 300 and not set(numbers) & set(ids.values()))
    c.good("rate", rating=5, ids=numbers)
    c.durable()
    # Decisions and quit arrive together, before the writer can have finished.
    asked = []
    for method, params in [("flag", {"flag": "reject", "ids": [n]}) for n in numbers[:7]] + [("quit", {})]:
        k = socket.create_connection((host, int(port)), 5)
        k.sendall(json.dumps({"token": told["token"], "method": method, "params": params}).encode() + b"\n")
        asked.append(k)
        time.sleep(0.001)
    replies = [json.loads(k.makefile("rb").readline()) for k in asked]
    for k in asked:
        k.close()
    ok("all were accepted", all(r.get("result", {}).get("accepted") for r in replies), replies)
    r = replies[-1]["result"]
    ok("quit waits", r["closing"] and r["unfinished"] > 0, r)
    ok("a clean end", app.wait(30) == 0)
    now = stored(many)
    ok("every decision was saved first", all(v[0] == "5" for v in now.values()) and sum(v[1] == "-1" for v in now.values()) == 7, list(now.items())[:3])
    ok("the door is gone", not manifest.exists())
    c.bad("not running", "workspace_state")
    # A desktop that was killed leaves its manifest; the next one replaces it, and the same client finds it.
    app = start(photos)
    c.until("it starts again", lambda s: s["total"] == 6)
    app.kill()
    app.wait()
    ok("a manifest is left", manifest.exists())
    # A child that was being started when the desktop was killed has the port for a moment more.
    end = time.monotonic() + 5
    while "was lost" in (r := c.call("workspace_state"))["content"][0]["text"] and time.monotonic() < end:
        time.sleep(0.02)
    ok("then it is not running", r["isError"] and "not running" in r["content"][0]["text"], r)
    app = start(photos)
    c.until("a new one is found", lambda s: s["total"] == 6)
    ok("with a new key", json.loads(manifest.read_text())["token"] != told["token"])
    ok("IDs start again", c.good("photo_get", id=1)["photo"]["rating"] == 4)
    s = c.good("settings_get")
    ok("preferences are back", s["theme"] == "Pair Night" and s["trash_mode"] == "in_app" and s["ingest_backup_roots"] == [str(out / "b1"), str(out / "b2")], s)
    used = calls.read_text()
    s = c.good("remote_hosts")["hosts"]
    ok("the host is known, not connected", len(s) == 1 and s[0]["state"] == "offline" and s[0]["config"] == host_args, s)
    c.good("filter", filter="unrated")
    c.good("select", index=1)
    c.good("view", mode="loupe")
    here = c.good("workspace_state")["selected_index"], [p["path"] for p in c.good("library_list")["photos"]]
    c.good("quit")
    ok("it ends", app.wait(20) == 0)
    app = start(photos)
    s = c.until("the view is back", lambda s: s["view"] == "loupe")
    ok("filter and photo too", s["filter"] == "unrated" and (s["selected_index"], [p["path"] for p in c.good("library_list")["photos"]]) == here, s)
    ok("no ssh by itself", calls.read_text() == used)
    if helper:
        # A host that never answers can be cancelled and does not hold up quitting.
        (tools / "hang").write_text("")
        c.good("remote_connect", host="studio")
        c.until("ssh was started", lambda s: calls.read_text() != used, "remote_status", host="studio")
        c.good("remote_cancel", host="studio")
        s = settled()
        ok("cancelled", s["state"] == "offline" and s["error"] == "Cancelled", s)
        c.good("remote_connect", host="studio")
        began = time.monotonic()
        c.good("quit")
        ok("quitting does not wait for the host", app.wait(20) == 0 and time.monotonic() - began < 10, time.monotonic() - began)
        end = time.monotonic() + 10
        while not (tools / "ended").exists() or len((tools / "ended").read_text().split()) < 2:
            ok("no ssh is left behind", time.monotonic() < end, calls.read_text())
            time.sleep(0.05)
        app = start(photos)
        c.until("the desktop is back", lambda s: s["total"] == 6)
    c.good("remote_host_remove", host="studio")
    ok("the host is gone", c.good("remote_hosts")["hosts"] == [] and not (config / "hosts/studio.json").exists())
    c.good("quit")
    ok("it ends too", app.wait(20) == 0 and not manifest.exists())
    ok("originals untouched", tree(photos) == before and tree(card) == card_before and tree(many) == many_before)
    c.p.stdin.close()
    ok("the server ends", c.p.wait(5) == 0)
finally:
    for p in running:
        if p.poll() is None:
            p.kill()
            print("desktop said:", p.stderr.read().decode(errors="replace")[-2000:], file=sys.stderr)
    shutil.rmtree(tmp, ignore_errors=True)
print(f"{passed} checks passed")
