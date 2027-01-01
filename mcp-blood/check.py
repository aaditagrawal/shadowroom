"""End-to-end check of the MCP server with the real engine, in a new temporary folder.

uv run --no-project python mcp-blood/check.py /abs/shadowroom-mcp /abs/shadowroom-engine
"""
import hashlib, json, os, pathlib, socket, stat, struct, subprocess, sys, tempfile, threading, zlib

server, engine = sys.argv[1:3]
passed = 0


def ok(what, condition, detail=""):
    global passed
    if not condition:
        sys.exit(f"FAILED: {what}\n{str(detail)[:2000]}")
    passed += 1


def png(shade):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
    rows = b"".join(b"\0" + bytes([shade] * 12) for _ in range(3))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 4, 3, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


def req(i, method, params=None):
    return json.dumps({"jsonrpc": "2.0", "id": i, "method": method, **({} if params is None else {"params": params})})


def hello(version="2025-11-25"):
    return req(0, "initialize", {"protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "check", "version": "1"}})


with tempfile.TemporaryDirectory(prefix="shadowroom-mcp-") as tmp:
    tmp = pathlib.Path(tmp).resolve()
    photos, out, outside = tmp / "photos", tmp / "out", tmp / "photos-other"
    for d in (photos / "sub dir", out, outside):
        d.mkdir(parents=True)
    names = ["a one.png", "émoji 📷.png", "$(touch pwned);'\".png", "-dash.png", "sub dir/deep.png"]
    for n, name in enumerate(names):
        (photos / name).write_bytes(png(40 * n))
    (outside / "secret.png").write_bytes(png(9))
    (photos / "way out").symlink_to(outside)
    (photos / "link.png").symlink_to(outside / "secret.png")
    env = {"PATH": "/usr/bin", "HOME": str(tmp / "home"), "SHADOWROOM_STATE_DIR": str(tmp / "state"), "SHADOWROOM_ENGINE": engine}

    def tree(folder):
        return {str(p.relative_to(folder)): (hashlib.sha256(p.read_bytes()).hexdigest(), p.stat().st_mtime_ns) for p in sorted(folder.rglob("*")) if p.is_file()}

    before = tree(photos)

    def raw(data, *args, **more):
        r = subprocess.run([server, *args], input=data if isinstance(data, bytes) else data.encode(), capture_output=True, timeout=60, env={**env, **more}, cwd=tmp)
        return r, [json.loads(line) for line in r.stdout.splitlines()]

    class Client:
        def __init__(self, *args, **more):
            self.p = subprocess.Popen([server, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env={**env, **more}, cwd=tmp)
            self.n = 0
            self.send(hello())
            self.p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')

        def send(self, line):
            self.p.stdin.write(line.encode() + b"\n")
            self.p.stdin.flush()
            return json.loads(self.p.stdout.readline())

        def call(self, name, /, **args):
            self.n += 1
            r = self.send(req(self.n, "tools/call", {"name": name, "arguments": args}))
            ok("reply id", r["id"] == self.n, r)
            return r["result"]

        def good(self, name, /, **args):
            r = self.call(name, **args)
            ok(f"{name} {args}", r["isError"] is False, r)
            ok("text equals data", json.loads(r["content"][0]["text"]) == r["structuredContent"], r)
            return r["structuredContent"]

        def bad(self, part, name, /, **args):
            r = self.call(name, **args)
            ok(f"{name} {args} is refused with {part}", r["isError"] is True and part in r["content"][0]["text"], r)

        def close(self):
            self.p.stdin.close()
            ok("ends with stdin", self.p.wait(10) == 0)

    features = subprocess.run([engine, "features"], capture_output=True, text=True, env=env).stdout.split()
    has_duplicates = "duplicates" in features
    has_groups = "groups" in features

    # Protocol
    r, a = raw("bad json\n" + "\n".join([req(1, "tools/list"), req(2, "ping"), hello("nope"), '{"jsonrpc":"2.0","method":"notifications/initialized"}', "", hello(), req("x", "tools/list"), req(3, "resources/list"), req(4, "tools/call", {"name": "trash", "arguments": {}}), "[]", '{"id":1,"method":"ping"}', '{"jsonrpc":"2.0","id":1.5,"method":"ping"}', '{"jsonrpc":"2.0","id":7,"result":{}}', req(5, "tools/list", {"cursor": "z"}), '{"jsonrpc":"2.0","id":6,"method":"ping","params":[]}', '{"jsonrpc":"2.0","id":18446744073709551615,"method":"ping"}']), "--mcp", "--folder", str(photos))
    ok("exit", r.returncode == 0, r)
    codes = [x.get("error", {}).get("code") for x in a]
    ok("codes", codes == [-32700, -32002, None, None, -32600, None, -32601, -32602, -32600, -32600, -32600, -32602, -32602, None], codes)
    ok("version falls back", a[3]["result"]["protocolVersion"] == "2025-11-25", a[3])
    ok("big id", a[-1]["id"] == 18446744073709551615)
    tools = [t["name"] for t in a[5]["result"]["tools"]]
    ok("tools", tools == ["workspace_state", "library_list", "photo_get", "select", "rate", "flag", "label", "undo", "redo", "filter", "command"] + ["duplicates"] * has_duplicates + ["group"] * has_groups, tools)
    for v in ("2025-06-18", "2025-03-26", "2024-11-05"):
        ok(v, raw(hello(v))[1][0]["result"]["protocolVersion"] == v)
    ok("invalid UTF-8", raw(b'{"jsonrpc":"2.0","id":"\xff","method":"ping"}\n')[1][0]["error"]["code"] == -32700)
    ok("surrogate and depth", all("error" in x for x in raw('{"jsonrpc":"2.0","id":1,"method":"ping","params":' + "[" * 100000 + "\n")[1]))
    r, a = raw(b"x" * (1024 * 1024 + 1) + b"\n" + hello().encode() + b"\n")
    ok("long input ends the session", r.returncode == 0 and len(a) == 1 and a[0]["error"]["code"] == -32700, a)
    pad = '{"jsonrpc":"2.0","id":1,"method":"ping"}'
    ok("exactly 1 MiB is read", raw(pad + " " * (1024 * 1024 - len(pad)) + "\n")[1][0].get("result") == {})
    ok("unknown option", raw("", "--bad")[0].returncode == 1)
    ok("--tools", len(raw("", "--tools", "--folder", str(photos))[1][0]["tools"]) == 11 + has_duplicates + has_groups)
    ok("--tools without an engine", len(raw("", "--tools", "--folder", str(photos), SHADOWROOM_ENGINE="/none")[1][0]["tools"]) == 11)

    # Errors that name what to do
    for folder, part in ((tmp / "none", "none"), (photos / "a one.png", "not a folder"), ("/", "whole file system")):
        c = Client("--folder", str(folder))
        c.bad(part, "library_list")
        c.close()
    c = Client("--folder", str(photos), SHADOWROOM_ENGINE=str(tmp / "missing"))
    c.bad("engine", "library_list")
    c.close()

    # The running desktop, played by a small server
    config = tmp / "config"
    config.mkdir(mode=0o700)
    manifest, key = config / "automation.json", "5a" * 32
    live = {"SHADOWROOM_CONFIG_DIR": str(config), "SHADOWROOM_ENGINE": "/none"}
    heard, answers = [], {"undo": b'{"result":{"accepted":true}}\n', "redo": b'{"error":"Nothing \\"to\\" redo"}\n', "eject": b'{"result":[1,2]}\n', "quit": b"", "pin": b"nonsense\n",
                          "library_list": b'{"result":{"photos":["' + b"x" * 3_000_000 + b'"]}}\n', "cache_stats": b"x" * (8 * 1024 * 1024 + 9)}

    def desktop(listener):
        while True:
            try:
                s, peer = listener.accept()
            except OSError:
                return
            with s:
                line = s.makefile("rb").readline()
                heard.append((peer[0], json.loads(line)))
                try:
                    s.sendall(answers[heard[-1][1]["method"]])
                except OSError:
                    pass

    def announce(port, mode=0o600, address="127.0.0.1", token=key):
        manifest.unlink(missing_ok=True)
        manifest.write_text(json.dumps({"version": 1, "address": f"{address}:{port}", "token": token, "pid": 1}))
        manifest.chmod(mode)

    c = Client(**live)
    c.bad("not running", "workspace_state")
    listener = socket.create_server(("127.0.0.1", 0))
    port = listener.getsockname()[1]
    threading.Thread(target=desktop, args=(listener,), daemon=True).start()
    announce(port, mode=0o644)
    c.bad("owner-only", "undo")
    announce(port, address="192.0.2.1")
    c.bad("Invalid local automation endpoint", "undo")
    announce(port, token="short")
    c.bad("Invalid local automation endpoint", "undo")
    manifest.rename(config / "real.json")
    manifest.symlink_to(config / "real.json")
    c.bad("regular file", "undo")
    ok("a manifest that is not trusted is not used", heard == [])
    announce(port)
    ok("the desktop answers", c.good("undo") == {"accepted": True})
    ok("one private request", heard == [("127.0.0.1", {"token": key, "method": "undo", "params": {}})], heard)
    c.bad('Nothing "to" redo', "redo")
    ok("other results are wrapped", c.good("eject", path="/x") == {"value": [1, 2]})
    c.bad("connection to the desktop was lost", "quit")
    c.bad("connection to the desktop was lost", "pin")
    c.bad("too large", "cache_stats")
    ok("large pages", len(c.good("library_list")["photos"][0]) == 3_000_000)
    seen = len(heard)
    for part, name, args in (("maximum 5", "rate", {"rating": 6}), ("requires id", "select", {}), ("percent required", "zoom", {"mode": "custom"}), ("minimum", "photo_get", {"id": 0}), ("unknown field", "undo", {"token": "x"}), ("only valid", "duplicates", {"action": "status", "ids": [1]}),
                             ("missing remote_command", "remote_host_add", {"id": "a", "ssh_alias": "a.invalid"}), ("unknown field", "remote_connect", {"host": "a", "force": True}), ("missing root", "remote_index", {"host": "a"}), ("missing path", "theme_import", {}), ("unsupported value", "command", {"name": "run_shell"})):
        c.bad(part, name, **args)
    ok("bad arguments stay here", len(heard) == seen)
    ok("unknown tool", c.send(req(50, "tools/call", {"name": "__ping", "arguments": {}}))["error"]["code"] == -32602)
    listed = c.send(req(51, "tools/list"))["result"]["tools"]
    ok("the desktop's tools", {"workspace_state", "view", "settings_set", "trash", "ingest_start", "ingest_mark_imported", "theme_import", "remote_host_add", "remote_index", "eject", "quit"} <= {t["name"] for t in listed} and len(listed) == len({t["name"] for t in listed}))
    ok("every schema is closed", all(t["inputSchema"]["additionalProperties"] is False for t in listed))
    ok("only these reach another computer", {t["name"] for t in listed if t["annotations"]["openWorldHint"]} == {"remote_connect", "remote_index", "remote_sync"})
    listener.shutdown(socket.SHUT_RDWR)
    listener.close()
    announce(port)
    c.bad("not running", "undo")
    ok("no socket is kept", not any(os.readlink(f).startswith("socket:") for f in pathlib.Path(f"/proc/{c.p.pid}/fd").iterdir()))
    c.close()
    ok("--tools without a folder", len(raw("", "--tools", **live)[1][0]["tools"]) == len(listed))
    ok("exports need a folder", raw("", "--export-folder", str(out), **live)[0].returncode == 1)

    # Reading
    c = Client("--folder", str(photos))
    page = c.good("library_list")
    paths = {p["path"]: p["id"] for p in page["photos"]}
    ok("photos, no links", set(paths) == {str(photos / n) for n in names}, paths)
    ok("whole page", page["total"] == 5 and page["next_offset"] is None and page["offset"] == 0, page)
    first = page["photos"][0]
    ok("row", {"id", "path", "filename", "folder", "rating", "flag", "label"} == set(first) and first["flag"] == "None" and first["label"] == "None", first)
    p2 = c.good("library_list", offset=2, limit=2)
    ok("page", [p["id"] for p in p2["photos"]] == [p["id"] for p in page["photos"][2:4]] and p2["next_offset"] == 4, p2)
    ok("past the end", c.good("library_list", offset=2**64 - 1)["photos"] == [])
    got = c.good("photo_get", id=paths[str(photos / names[2])])
    ok("metadata", got["metadata_error"] is None and got["photo"]["width"] == 4 and got["photo"]["height"] == 3 and got["photo"]["size_bytes"] > 0, got)
    ids = [p["id"] for p in page["photos"]]

    # Arguments
    c.bad("maximum 1000", "library_list", limit=1001)
    c.bad("minimum 0", "library_list", offset=-1)
    c.bad("unsupported value", "library_list", scope="x")
    c.bad("unknown field", "library_list", path="/etc")
    c.bad("missing id", "photo_get")
    c.bad("Unknown photo ID", "photo_get", id=999)
    c.bad("maximum 5", "rate", rating=6, ids=ids)
    c.bad("type", "rate", rating="3", ids=ids)
    c.bad("type", "rate", rating=True, ids=ids)
    c.bad("Unknown photo ID", "rate", rating=3, ids=[ids[0], 999])
    c.bad("item count", "rate", rating=3, ids=[])
    c.bad("item count", "rate", rating=3, ids=[1] * 1001)
    c.bad("unsupported value", "command", name="rm -rf /")
    c.bad("unsupported value", "filter", filter="trash")
    c.bad("id, ids or index", "select")
    c.bad("Nothing is selected", "rate", rating=3)
    ok("nothing was written", c.good("library_list")["photos"] == page["photos"])

    # Decisions
    def marks():
        return {p["id"]: (p["rating"], p["flag"], p["label"]) for p in c.good("library_list", scope="all")["photos"]}

    r = c.good("rate", rating=4, ids=ids[:3] + ids[:1])
    ok("changed", r["changed"] == 3 and r["changed_ids"] == ids[:3] and r["persistence"]["state"] == "durable", r)
    c.good("select", index=0)
    c.good("flag", flag="pick")
    c.good("label", label="purple")
    ok("three parts", marks()[ids[0]] == (4, "Pick", "Purple"), marks())
    listed = subprocess.run([engine, "list", "--labels", str(photos)], capture_output=True, text=True, env=env).stdout
    ok("the engine agrees", listed.splitlines()[0].startswith("4\t1\tpurple\t"), listed)
    ok("same again changes nothing", c.good("rate", rating=4)["changed"] == 0)
    c.good("undo"); ok("undo label", marks()[ids[0]] == (4, "Pick", "None"))
    c.good("undo"); c.good("undo"); ok("undo all", set(marks().values()) == {(0, "None", "None")})
    c.bad("Nothing to undo", "undo")
    c.good("redo"); c.good("redo"); c.good("redo")
    ok("redo all", marks()[ids[0]] == (4, "Pick", "Purple") and marks()[ids[2]][0] == 4)
    c.bad("Nothing to redo", "redo")
    path0 = page["photos"][0]["path"]
    subprocess.run([engine, "label", path0, "red"], check=True, env=env)
    c.bad("outside this session", "undo")
    ok("the other change stays", marks()[ids[0]] == (4, "Pick", "Red"))

    # Filter, selection, navigation
    s = c.good("filter", filter="picks")["state"]
    ok("picks", s["filtered_count"] == 1 and s["total"] == 5, s)
    c.bad("excluded", "select", id=ids[1])
    c.bad("outside filtered", "select", index=1)
    ok("folder", c.good("filter", filter="all", folder=str(photos / "sub dir"))["state"]["filtered_count"] == 1)
    for bad in (outside, photos / ".." / "photos-other", photos / "way out", "/"):
        c.bad("inside", "filter", folder=str(bad))
    c.bad("absolute", "filter", folder="sub dir")
    ok("clear", c.good("filter", clear_folder=True)["state"]["filtered_count"] == 5)
    ok("stars", c.good("filter", min_rating=4)["state"]["filtered_count"] == 3)
    c.good("filter", min_rating=0)
    c.good("select", ids=ids[:2])
    ok("extend", c.good("select", id=ids[3], extend=True)["state"]["selection"] == ids[:2] + [ids[3]])
    c.good("select", index=0)
    ok("next", c.good("command", name="next")["state"]["selected_id"] == ids[1])
    ok("unreviewed", c.good("command", name="next_unreviewed")["state"]["selected_id"] == ids[3])
    ok("previous", c.good("command", name="previous")["state"]["selected_id"] == ids[2])
    c.bad("no previous unreviewed", "command", name="previous_unreviewed")
    ok("select all", len(c.good("command", name="select_all")["state"]["selection"]) == 5)
    c.good("command", name="reset_decision")
    ok("reset", set(marks().values()) == {(0, "None", "None")})
    c.good("undo")
    ok("reset undone", marks()[ids[0]] == (4, "Pick", "Red"))

    if has_duplicates:
        ok("no scan yet", c.good("duplicates", action="status")["scan"] is None)
        ok("no duplicates", c.good("duplicates", action="scan")["scan"]["groups"] == [])
        copy = photos / "sub dir" / "copy.png"
        copy.write_bytes(pathlib.Path(path0).read_bytes())
        scan = c.good("duplicates", action="scan")["scan"]
        ok("one pair", len(scan["groups"]) == 1 and ids[0] in scan["groups"][0] and scan["extra_copies"] == 1, scan)
        ok("status", c.good("duplicates", action="status")["scan"] == scan)
        ok("ids limit the scan", c.good("duplicates", action="scan", ids=ids[:2])["scan"]["groups"] == [])
        c.bad("only valid", "duplicates", action="status", ids=ids)
        c.bad("unsupported", "duplicates", action="erase")
        c.good("duplicates", action="scan")
        s = c.good("filter", duplicates_only=True)["state"]
        ok("only duplicates", s["filtered_count"] == 2 and s["duplicates_only"], s)
        ok("set order", [p["id"] for p in c.good("library_list")["photos"]] == scan["groups"][0])
        ok("off when left out", c.good("filter")["state"]["filtered_count"] == 6)
        c.good("filter", duplicates_only=True)
        copy.write_bytes(png(200))
        ok("a changed file ends the results", c.good("library_list")["photos"] == [] and c.good("duplicates", action="status")["scan"]["phase"] == "stale")
        c.good("filter")
        c.bad("type", "filter", duplicates_only="yes")
        copy.unlink()

    if has_groups:
        # Names that mix the groups in the listing; times come from the files.
        shots = tmp / "shots"
        shots.mkdir()
        for name, seconds in {"a": 1000, "b": 5000, "c": 1001.5, "d": 5001, "e": 9000, "f": 1003}.items():
            (shots / f"{name}.png").write_bytes(png(50))
            os.utime(shots / f"{name}.png", (seconds, seconds))
        still = tree(shots)
        g = Client("--folder", str(shots))
        ok("off at first", g.good("workspace_state")["grouping"] == "off")
        s = g.good("group", mode="time")["state"]
        ok("time groups", s["groups"] == [[1, 3, 6], [2, 4]] and s["group_count"] == 3 and s["stack_count"] == 2 and (s["gap_ms"], s["threshold"]) == (2000, 8), s)
        ids_seen = [g.good("command", name="next_group")["state"]["selected_id"] for _ in range(4)]
        ok("next group, with single photos, stops at the end", ids_seen == [1, 2, 5, 5], ids_seen)
        ok("previous group", g.good("command", name="previous_group")["state"]["selected_id"] == 2)
        g.good("rate", rating=3, ids=[3])
        g.good("filter", min_rating=3)
        g.good("select", id=3)
        ok("hidden groups are skipped", g.good("command", name="next_group")["state"]["selected_id"] == 3)
        g.good("filter", min_rating=0)
        s = g.good("group", mode="time", gap_ms=1000)["state"]
        ok("smaller gap", s["groups"] == [[2, 4]] and s["gap_ms"] == 1000, s)
        ok("the gap stays", g.good("group", mode="time")["state"]["gap_ms"] == 1000)
        for mode in ("visual", "burst"):
            s = g.good("group", mode=mode, gap_ms=2000, threshold=0)["state"]
            ok(mode, s["groups"] == [[1, 3, 6], [2, 4]], s)
        (shots / "c.png").rename(tmp / "c.png")
        ok("a photo that is gone leaves its group", g.good("command", name="refresh")["state"]["groups"] == [[1, 6], [2, 4]])
        (tmp / "c.png").rename(shots / "c.png")
        s = g.good("group", mode="off")["state"]
        ok("off", s["groups"] == [] and s["group_count"] == 0 and s["grouping"] == "off")
        for bad in ({}, {"mode": "x"}, {"mode": "time", "gap_ms": 0}, {"mode": "time", "threshold": 65}):
            ok("bad group", g.call("group", **bad)["isError"])
        ok("grouping writes nothing", tree(shots) == still)
        g.close()

    # A folder replaced by a link must not lead outside
    ok("photos untouched", tree(photos) == before)
    os.rename(photos / "sub dir", tmp / "moved")
    (photos / "sub dir").symlink_to(tmp / "moved")
    deep = paths[str(photos / "sub dir/deep.png")]
    c.bad("Unknown photo ID", "rate", rating=1, ids=[deep])
    os.unlink(photos / "sub dir")
    os.rename(tmp / "moved", photos / "sub dir")
    ok("the ID stays", {p["path"]: p["id"] for p in c.good("library_list")["photos"]} == paths)

    # Many photos are one engine run, and what others change meanwhile survives
    group = tmp / "group"
    group.mkdir()
    for n in range(300):
        (group / f"{n:03}.png").write_bytes(png(n % 250))
    log = tmp / "log"

    def wrapped(during, after="exit"):
        """An engine that does something else at the moment decisions are saved."""
        path = tmp / f"engine-{len(list(tmp.glob('engine-*')))}"
        path.write_text(f"""#!/bin/sh
echo "$1" >>'{log}'
if [ "$1" = apply ]; then
{during}
'{engine}' apply
code=$?
{after} $code
fi
exec '{engine}' "$@"
""")
        path.chmod(0o755)
        log.write_text("")
        return Client("--folder", str(group), SHADOWROOM_ENGINE=str(path))

    def stored():
        lines = subprocess.run([engine, "list", "--labels", str(group)], capture_output=True, text=True, env=env, check=True).stdout.splitlines()
        return [tuple(line.split("\t")[:3]) for line in lines]

    everything = list(range(1, 301))
    zero, second, last = ("0", "0", "none"), group / "001.png", group / "299.png"
    w = wrapped(":")
    w.good("library_list")
    ok("300 at once", w.good("rate", rating=3, ids=everything)["changed"] == 300 and stored() == [("3", "0", "none")] * 300)
    ok("one run saves them", log.read_text().split().count("apply") == 1 and not {"set", "label", "mark"} & set(log.read_text().split()), log.read_text())
    subprocess.run([engine, "undo"], check=True, env=env, capture_output=True)
    ok("one step for the engine too", stored() == [zero] * 300)
    w.bad("outside this session", "undo")
    # Different old values come back together.
    w.good("rate", rating=1, ids=everything[:100]); w.good("rate", rating=2, ids=everything[100:200])
    mixed = stored()
    w.good("command", name="select_all"); w.good("rate", rating=5)
    w.good("undo"); ok("undo of mixed values", stored() == mixed)
    w.good("redo"); ok("redo of a group", stored() == [("5", "0", "none")] * 300)
    # Another field changed later does not block undo and is not undone.
    subprocess.run([engine, "mark", "-", "1", "blue", str(second)], check=True, env=env)
    w.good("undo"); ok("undo leaves other fields", stored()[1] == ("1", "1", "blue") and stored()[2:] == mixed[2:], stored()[1])
    subprocess.run([engine, "mark", "4", "-", "-", str(last)], check=True, env=env)
    now = stored()
    w.bad("dropped", "redo"); ok("a newer value of the same field stays", stored() == now)
    w.close()
    subprocess.run([engine, "mark", "0", "0", "none", *map(str, sorted(group.iterdir()))], check=True, env=env)

    w = wrapped(f"'{engine}' mark - -1 red '{second}' </dev/null")
    w.good("library_list")
    w.good("rate", rating=4, ids=everything)
    ok("a flag and label set while saving stars stay", stored()[1] == ("4", "-1", "red") and stored()[2] == ("4", "0", "none"), stored()[1])
    w.close()
    w = wrapped(f"'{engine}' mark 2 - - '{second}' </dev/null")
    w.good("library_list")
    w.good("flag", flag="pick", ids=[2]); w.good("label", label="green", ids=[2])
    ok("stars set while saving a flag stay", stored()[1] == ("2", "1", "green"), stored()[1])
    w.close()

    now = stored()
    w = wrapped(f"mv '{last}' '{tmp}/gone.png'")
    w.good("library_list")
    w.bad("Nothing was changed", "rate", rating=1, ids=everything)
    (tmp / "gone.png").rename(last)
    ok("one missing photo changes none", stored() == now)
    ok("a failed change is no undo step", w.good("workspace_state")["undo_steps"] == 0)
    w.close()

    # The engine ends without an answer: what is stored decides.
    w = wrapped(":", "kill -9 $$ #")
    w.good("library_list")
    ok("saved before the crash", w.good("rate", rating=5, ids=everything)["changed"] == 300 and {r[0] for r in stored()} == {"5"})
    w.close()
    w = wrapped("kill -9 $$")
    w.good("library_list")
    w.bad("do not appear as saved", "rate", rating=1, ids=everything)
    ok("crash before saving", {r[0] for r in stored()} == {"5"})
    w.close()
    w = wrapped("echo refused >&2; exit 1")
    w.good("library_list")
    w.bad("refused. Nothing was changed", "rate", rating=1, ids=everything)
    ok("the session goes on", w.good("workspace_state")["total"] == 300)
    w.close()

    old = tmp / "engine-old"
    old.write_text(f"#!/bin/sh\nif [ \"$1\" = features ]; then echo label; exit; fi\nif [ \"$1\" = apply ]; then touch '{tmp}/called'; fi\nexec '{engine}' \"$@\"\n")
    old.chmod(0o755)
    w = Client("--folder", str(group), SHADOWROOM_ENGINE=str(old))
    w.good("library_list")
    w.bad("too old", "rate", rating=1, ids=[1])
    ok("nothing sent to an old engine", not (tmp / "called").exists())
    w.close()

    # A read-only state store fails loudly
    if os.getuid() != 0:
        for f in (tmp / "state").iterdir():
            f.chmod(0o400)
        (tmp / "state").chmod(0o500)
        c.bad("", "rate", rating=2, ids=ids)
        (tmp / "state").chmod(0o700)
        for f in (tmp / "state").iterdir():
            f.chmod(0o600)
        ok("still there", marks()[ids[0]] == (4, "Pick", "Red"))
    ok("no socket", not any(os.readlink(f).startswith("socket:") for f in pathlib.Path(f"/proc/{c.p.pid}/fd").iterdir()))
    c.close()

    # Exports only with permission
    if "export" in features and "xmp" in features:
        c = Client("--folder", str(photos), "--export-folder", str(out))
        tools = [t["name"] for t in c.send(req(99, "tools/list"))["result"]["tools"]]
        ok("export tools", tools[-2:] == ["export_picks", "export_xmp"], tools)
        c.good("library_list")
        for bad in (tmp / "elsewhere", out / ".." / "photos-other", photos, "/"):
            c.bad("inside", "export_picks", destination=str(bad))
        (out / "leak").symlink_to(outside)
        c.bad("inside", "export_picks", destination=str(out / "leak"))
        c.bad("absolute", "export_picks", destination="x")
        r = c.good("export_picks", destination=str(out / "picks"))
        ok("one pick copied", (out / "picks" / pathlib.Path(path0).name).read_bytes() == pathlib.Path(path0).read_bytes(), r)
        c.bad("already exists", "export_picks", destination=str(out / "picks"))
        c.bad("picked", "export_picks", destination=str(out / "none"), ids=[ids[4]])
        r = c.good("export_xmp", destination=str(out / "xmp"), ids=ids[:2])
        ok("sidecars", len(r["files"]) == 2 and all(pathlib.Path(f).is_file() for f in r["files"]), r)
        c.close()
        ok("outside untouched", [p.name for p in outside.iterdir()] == ["secret.png"])
    else:
        print("export and xmp: not in this engine, not checked")
    ok("photos untouched at the end", tree(photos) == before)
    ok("no shell", not list(tmp.rglob("pwned")))
print(f"{passed} checks passed")
