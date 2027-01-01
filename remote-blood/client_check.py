"""Generated stdio peer for the desktop CLI checks in check.py.

The subprocess has a private PATH containing only the stand-in. Even its
command is compared to the locally generated agent before it is started.
"""

import fcntl
import json
import os
import random
import shlex
import subprocess
import sys
from pathlib import Path

from PIL import Image

SSH = r'''#!@PYTHON@ -I
import json, os, shlex, struct, subprocess, sys, time
from pathlib import Path
base = Path(__file__).resolve().parent
mode = (base / "mode").read_text()
log = (base / "log").open("a", buffering=1)
print(json.dumps(sys.argv[1:]), file=log)
args = shlex.split(sys.argv[-1])
assert args == json.loads((base / "approved").read_text())
assert sys.argv[-2] == "studio.invalid"
if mode == "denied":
    sys.exit(255)
if mode == "slow":
    time.sleep(5)
child = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
reader, writer = sys.stdin.buffer, sys.stdout.buffer

def frame(pipe):
    prefix = pipe.read(8)
    if not prefix:
        return None, None
    body, header = struct.unpack("<II", prefix)
    return json.loads(pipe.read(header)), pipe.read(body - header - 4)

def send(pipe, value, payload, raw=None):
    header = raw or json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode()
    pipe.write(struct.pack("<II", 4+len(header)+len(payload), len(header)) + header + payload)
    pipe.flush()

try:
    while True:
        req, data = frame(reader)
        if not req:
            break
        print(json.dumps(req["message"]), file=log)
        assert req["message"]["type"] in {"hello", "index", "analyze", "list_roots", "photos", "preview"}
        send(child.stdin, req, data)
        while True:
            val, data = frame(child.stdout)
            if not val:
                sys.exit(33)
            m = val["message"]
            op = m["type"]
            if mode == "id":
                val["id"] += 1
            if mode == "device" and op == "hello":
                m["device_id"] = "a" * 32
            if mode == "renderer" and op == "hello":
                m["capabilities"] = ["preview_renderer:different" if a.startswith("preview_renderer:") else a for a in m["capabilities"]]
            if mode in ("sensor", "legacy") and op == "hello":
                m["capabilities"] = [a for a in m["capabilities"] if a != "preview_jpeg_first_v4"]
                if mode == "sensor":
                    m["capabilities"].append("preview_provenance_v2")
                else:
                    m["capabilities"] = [a for a in m["capabilities"] if not a.startswith("preview_renderer:")]
            if mode == "legacy" and op == "preview":
                for field in ("rendered_raw", "embedded_raw", "rendering_note"):
                    m.pop(field, None)
            if mode == "roots" and op == "roots":
                m["roots"] += m["roots"]
            if mode == "volume" and op == "photo":
                m["key"]["volume_id"] = "other"
            if mode == "escape" and op == "photo":
                m["key"]["relative_path"] = m["metadata"]["path"] = "../x.jpg"
            if mode == "companion" and op == "photo":
                m["key"]["companion_path"] = m["metadata"]["companion_path"] = "/x.jpg"
            if mode == "invalid" and op == "photo":
                m["metadata"]["rating"] = 7
            if mode == "revision" and op == "synced":
                m["revision"] = 0
            if mode == "history" and op == "synced":
                m["history"] = "changed"
            if mode == "cut" and op == "synced":
                sys.exit(11)
            if mode == "mime" and op == "preview":
                m["mime"] = "image/webp"
            if mode == "size" and op == "preview":
                m["width"] += 1
            if mode == "raw" and op == "preview":
                m["rendered_raw"] = m["embedded_raw"] = True
            if mode == "note" and op == "preview":
                m["rendering_note"] = "x" * 17000
            if mode == "jpeg" and op == "preview":
                data = data[:-2] + b"xx"
            if mode == "payload" and op == "preview":
                val["payload_len"] += 1
            if mode == "error" and op == "preview":
                data, val["payload_len"] = b"", 0
                val["message"] = {"type": "error", "code": "bad", "message": "bad\x1b[99m\ntext"}
            if mode == "duplicate":
                send(writer, val, data, b'{"done":true,'+json.dumps(val).encode()[1:])
            else:
                send(writer, val, data)
            if mode == "again" and op == "photo":
                send(writer, val, data)
            if val["done"]:
                break
finally:
    child.stdin.close()
    child.stdout.close()
    child.wait()
if mode == "exit-error":
    sys.exit(255)
if mode == "late-output":
    writer.write(b"unframed output after EOF")
    writer.flush()
'''


def desktop(base, helper, photos_in, tree, jpeg):
    root = photos_in(base)
    (root / "a.XMP").write_text('<x xmp:Rating="4" shadowroom:Flag="pick" xmp:Label="Blue"/>')
    (root / "--option.jpg").write_bytes(jpeg(72, 48))
    (root / "bad.jpg").write_bytes(b"bad image")
    before = tree(root)
    tools = base / "tools"
    tools.mkdir()
    ssh = tools / "ssh"
    ssh.write_text(SSH.replace("@PYTHON@", os.path.realpath(sys.executable)))
    ssh.chmod(0o700)
    agent = tools / "shadowroom-remote"
    agent.symlink_to(Path(helper).resolve())
    args = [str(agent.absolute()), "serve", "--stdio", "--no-discover", "--root", str(root),
            "--state-dir", str(base / "state")]
    (tools / "approved").write_text(json.dumps(args))
    config = {"ssh_alias": "studio.invalid", "remote_command": shlex.join(args)}
    host = base / "host.json"
    cache = base / "cache"
    history = []
    progress = []

    def run(*words, mode="good", expected=0, cfg=None, directory=cache, nossh=False, contains=None):
        host.write_text(json.dumps(config if cfg is None else cfg))
        (tools / "mode").write_text(mode)
        (tools / "log").write_text("")
        result = subprocess.run([helper, "client", "--config", host, "--cache", directory, *map(str, words)],
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
                                env={"PATH": str(tools), "HOME": str(base)}, check=False)
        assert result.returncode == expected, (words, mode, result.returncode, result.stderr, result.stdout[:500])
        if contains:
            assert contains in result.stderr, (words, result.stderr)
        assert "\x1b" not in result.stderr, result.stderr
        progress[:] = [json.loads(row) for row in result.stderr.splitlines() if row.startswith("{")]
        history[:] = [json.loads(row) for row in (tools / "log").read_text().splitlines()]
        if nossh:
            assert not history, (words, history)
        if expected != 0 and mode not in ("exit-error", "late-output"):
            assert not result.stdout, result.stdout[:1000]
        return [json.loads(row) for row in result.stdout.splitlines()]

    run("roots", "--offline", expected=1, nossh=True)
    for change in [{"ssh_alias": "-oProxyCommand=x"}, {"ssh_alias": "a b"}, {"ssh_alias": "a;b"}, {"unknown": 5},
                   {"remote_command": "shadowroom-remote serve --stdio"},
                   {"remote_command": config["remote_command"] + "; echo wrong"},
                   {"remote_command": config["remote_command"] + ' --root "/bad/$HOME"'},
                   {"remote_command": config["remote_command"] + " --listen"}]:
        run("roots", cfg={**config, **change}, expected=1, nossh=True)
    for bad in [("list",), ("preview", "r", "../file"), ("preview", "r", "/file"), ("preview", "r", "a", "--kind", "bad"),
                ("roots", "--thumbs", 1), ("index", "r", "--offline"), ("sync", "r", "--thumbs", 5000), ("roots", "--cache", cache),
                ("roots", "--timeout-seconds", 0), ("index", "r", "--timeout-seconds", 3601), ("list", "r", "--progress")]:
        run(*bad, expected=1, nossh=True)
    for mode in ["id", "duplicate", "roots", "denied"]:
        run("roots", mode=mode, expected=1)
    run("roots", "--timeout-seconds", 1, mode="slow", expected=1, contains="timed out")
    run("roots", mode="exit-error", expected=1, contains="exited unsuccessfully")
    run("roots", mode="late-output", expected=1, contains="Unexpected data")
    (info,) = run("roots")
    assert info["availability"] == "live"
    assert "StrictHostKeyChecking=yes" in history[0] and "ClearAllForwardings=yes" in history[0]
    assert history[0][-3:] == ["--", "studio.invalid", config["remote_command"]]
    root_id = info["roots"][0]["id"]
    assert run("roots", "--offline", nossh=True)[0] == {**info, "availability": "cached_offline"}
    run("roots", mode="device", expected=1, contains="identity changed")
    run("roots", "--offline", cfg={**config, "device_id": "wrong"}, expected=1, nossh=True)
    run("list", root_id, expected=1, nossh=True)
    rows = run("index", "--thumbs", 10, "--progress", "--", root_id)
    assert progress[0]["phase"] == "started" and progress[-1]["terminal"] and progress[-1]["indexed"] == 10
    assert all(m["operation"] == "index" and m["type"] == "progress" for m in progress)
    assert rows[-1]["type"] == "synced" and rows[-1]["count"] == 10 and rows[-1]["errors"] == 2, rows[-1]
    assert history[4] == {"type": "photos", "root": root_id, "since_revision": 0}
    assert {step["type"] for step in history[1:]} == {"hello", "list_roots", "index", "photos", "preview"}
    photos = {row["key"]["relative_path"]: row for row in rows[:-1]}
    assert "path" not in photos["bad.jpg"]
    assert all(row["metadata"]["source"]["type"] == "remote" and row["device_id"] == info["device_id"] for row in photos.values())
    for name, row in photos.items():
        if name != "bad.jpg":
            p = Path(row["path"])
            assert p.parent.parent == cache and p.stat().st_mode & 0o077 == 0
            assert Image.open(p).format == "JPEG" and max(Image.open(p).size) <= 384
    assert photos["a.jpg"]["metadata"]["rating"] == 4 and photos["a.jpg"]["metadata"]["label"] == "Blue"
    listed = run("list", root_id, nossh=True)
    assert [p["key"] for p in listed[:-1]] == sorted([p["key"] for p in rows[:-1]], key=lambda k: k["relative_path"])
    assert all(p["availability"] == "cached_offline" for p in listed)
    assert run("list", root_id, "--offset", 1, "--limit", 2, nossh=True)[:-1] == listed[1:3]
    assert run("preview", "--kind", "Thumbnail", "--", root_id, "--option.jpg", nossh=True)[0]["cache_hit"]
    run("preview", root_id, "a.jpg", "--offline", expected=1, nossh=True, contains="unavailable")
    run("preview", root_id, "missing.jpg", expected=1, nossh=True)
    for mode in ["mime", "size", "raw", "note", "jpeg", "payload", "error"]:
        run("preview", root_id, "a.jpg", mode=mode, expected=1)
    (fit,) = run("preview", root_id, "a.jpg")
    assert not fit["cache_hit"] and fit["preview"]["width"] == 1200 and fit["kind"] == "Fit"
    assert history[-1]["type"] == "preview" and len(history) == 4
    for extra in ([], ["--offline"]):
        hit = run("preview", root_id, "a.jpg", *extra, nossh=True)[0]
        assert hit == {**fit, "cache_hit": True, "availability": "cached_offline"}
    group = ["a.jpg", "turned.jpg", "pair.NEF"]
    run("preview", root_id, *group, "--offline", expected=1, nossh=True)
    run("preview", root_id, "turned.jpg", "missing.jpg", expected=1, nossh=True)
    run("preview", root_id, "a.jpg", "a.jpg", expected=1, nossh=True)
    run("preview", root_id, *["a.jpg"] * 257, expected=1, nossh=True, contains="256")
    results = run("preview", root_id, *group)
    assert [item["relative_path"] for item in results] == group
    assert [item["cache_hit"] for item in results] == [True, False, False]
    assert all(Path(item["path"]).is_file() for item in results)
    assert sum(isinstance(step, list) for step in history) == 1
    assert [step["key"]["relative_path"] for step in history[1:] if step["type"] == "preview"] == group[1:]
    for extra in ([], ["--offline"]):
        results = run("preview", "--kind", "Fit", *extra, "--", root_id, *group, nossh=True)
        assert all(item["cache_hit"] for item in results)
    run("preview", root_id, "a.jpg", "--kind", "Full", "--offline", nossh=True, expected=1)
    p = Path(fit["path"])
    p.write_bytes(b"damaged")
    run("preview", root_id, "a.jpg", "--offline", expected=1, nossh=True)
    assert run("preview", root_id, "a.jpg")[0] == fit
    p.with_suffix(".json").write_text("bad")
    run("preview", root_id, "a.jpg", "--offline", expected=1, nossh=True)
    assert run("preview", root_id, "a.jpg")[0] == fit
    p.unlink()
    p.symlink_to(root / "a.jpg")
    run("list", root_id, expected=1, nossh=True)
    run("roots", "--offline", nossh=True)
    run("decide", root_id, "a.jpg", "--reset", nossh=True)
    p.unlink()
    # No catalog publication after a malformed stream, disconnect or wrong source.
    catalog, = cache.glob("*.catalog")
    data = catalog.read_bytes()
    for mode in ["cut", "escape", "companion", "volume", "again", "revision", "invalid"]:
        run("sync", root_id, "--full", mode=mode, expected=1)
        assert catalog.read_bytes() == data, mode
    run("sync", root_id, mode="history", expected=1, contains="--full")
    assert catalog.read_bytes() == data
    run("sync", root_id, "--thumbs", 2)
    assert history[-1]["type"] == "photos" and history[-1]["since_revision"] == 1
    # Local decisions remain authoritative, survive resync and never reach SSH.
    for flags in [[], ["--flag", "bad"], ["--label", "bad"], ["--trashed", "maybe"], ["--rating", 6],
                  ["--rating", 1, "--reset"], ["--flag", "pick", "--flag", "reject"]]:
        run("decide", root_id, "a.jpg", *flags, expected=1, nossh=True)
    run("decide", root_id, "missing.jpg", "--rating", 2, expected=1, nossh=True)
    (zero,) = run("decide", root_id, "a.jpg", "--rating", 0, "--flag", "none", "--label", "none", nossh=True)
    assert zero["decision"] == {"rating": 0, "flag": "None", "label": "None", "trashed": False}
    (file,) = (cache / "decisions-v1").glob("*.decision")
    assert file.stat().st_mode & 0o777 == 0o600
    file.write_bytes(b"bad")
    run("decide", root_id, "a.jpg", "--flag", "pick", nossh=True, expected=1, contains="Damaged")
    assert file.read_bytes() == b"bad"
    run("decide", root_id, "a.jpg", "--reset", nossh=True)
    assert not file.exists()
    (local,) = run("decide", root_id, "a.jpg", "--rating", 5, "--flag", "reject", nossh=True)
    assert local["source_decision"] == {"rating": 4, "flag": "Pick", "label": "Blue", "trashed": False}
    assert local["decision"]["rating"] == 5 and local["decision"]["flag"] == "Reject"
    (local,) = run("decide", root_id, "a.jpg", "--label", "yellow", "--trashed", "true", nossh=True)
    assert local["decision"] == {"rating": 5, "flag": "Reject", "label": "Yellow", "trashed": True}
    run("decide", root_id, "trip/b.png", "--rating", 3, nossh=True)
    assert tree(root) == before, "desktop access altered the source"
    (root / "bad.jpg").unlink()
    (root / "trip/b.png").unlink()
    (root / "a.XMP").write_text('<x xmp:Rating="1"/>')
    (root / "new.jpg").write_bytes(jpeg(150, 140))
    # Interrupt a real delta, which includes changed decisions, new rows and tombstones.
    run("index", root_id, mode="cut", expected=1)
    assert catalog.read_bytes() == data
    old = run("list", root_id, nossh=True)
    assert old[-1]["revision"] == 1 and old[-1]["count"] == 10
    synced = run("sync", root_id)
    assert synced[-1]["revision"] == 2 and synced[-1]["count"] == 9
    assert history[-1] == {"type": "photos", "root": root_id, "since_revision": 1}
    updated = {row["key"]["relative_path"]: row for row in synced[:-1]}
    assert updated["a.jpg"]["metadata"]["rating"] == 5 and "new.jpg" in updated and "trip/b.png" not in updated
    assert updated["a.jpg"]["decision_origin"] == "local" and updated["a.jpg"]["source_decision"]["rating"] == 1
    assert run("decide", root_id, "a.jpg", "--reset", nossh=True)[0]["decision"]["rating"] == 1
    cleared = {r["key"]["relative_path"]: r for r in run("list", root_id, nossh=True)[:-1]}
    assert cleared["a.jpg"]["decision_origin"] == "remote" and cleared["a.jpg"]["metadata"]["rating"] == 1
    assert run("sync", root_id, "--full")[-1]["revision"] == 2
    (full,) = run("preview", root_id, "new.jpg", "--kind", "Full")
    assert run("preview", root_id, "new.jpg", "--offline", nossh=True)[0]["path"] == full["path"]
    run("roots", mode="renderer")
    run("preview", root_id, "new.jpg", "--offline", expected=1, nossh=True)
    run("roots")
    # The same device and renderer can speak an older preview contract.
    # A JPEG-first RAW Full must never satisfy a sensor-only Full.
    (raw,) = run("preview", root_id, "alone.nef", "--kind", "Full")
    assert raw["preview"]["embedded_raw"] and not raw["preview"]["rendered_raw"]
    run("roots", mode="sensor")
    run("preview", root_id, "alone.nef", "--kind", "Full", "--offline", expected=1, nossh=True)
    run("preview", root_id, "alone.nef", "--kind", "Full", expected=1, mode="sensor", contains="sensor-rendered")
    (old,) = run("preview", root_id, "alone.nef", "--kind", "Full", mode="legacy")
    assert "unverified" in old["preview"]["rendering_note"]
    assert run("preview", root_id, "alone.nef", "--kind", "Full", "--offline", nossh=True)[0]["preview"] == old["preview"]
    run("roots")
    assert run("preview", root_id, "alone.nef", "--kind", "Full", "--offline", nossh=True)[0]["path"] == raw["path"]
    analyzed = run("index", root_id, "--analyze", "--progress")
    assert [m["operation"] for m in progress if m["terminal"]] == ["index", "analyze"]
    assert all(row["metadata"]["dhash"] is not None for row in analyzed[:-1])
    assert any(step["type"] == "analyze" for step in history[1:])
    run("list", root_id, "--cache-budget-mb", 0, nossh=True)
    assert not list((cache / "jpeg-v4").glob("*.jpg")) and catalog.exists()
    (root / "trip/b.png").write_bytes(jpeg(77, 49))
    reappeared = {r["key"]["relative_path"]: r for r in run("index", root_id)[:-1]}
    assert reappeared["trip/b.png"]["metadata"]["rating"] == 3
    assert reappeared["trip/b.png"]["decision_origin"] == "local"
    # Cache pressure within a batch must not produce stale local paths.
    names = ["noise-1.jpg", "noise-2.jpg", "noise-3.jpg"]
    rng = random.Random(17)
    for name in names:
        Image.frombytes("RGB", (1024, 768), rng.randbytes(3 * 1024 * 768)).save(root / name, quality=95)
    run("index", root_id)
    run("preview", root_id, *names, "--cache-budget-mb", 1, expected=1, contains="budget")
    first = run("preview", root_id, names[0], "--offline", "--cache-budget-mb", 1, nossh=True)[0]
    assert first["cache_hit"] and Path(first["path"]).is_file()
    assert sum(file.stat().st_size for file in (cache / "jpeg-v4").iterdir()) <= 1024 * 1024
    result = run("preview", root_id, *names, "--cache-budget-mb", 4)
    assert len(result) == len(names) and all(Path(item["path"]).is_file() for item in result)
    with (cache / "client.lock").open("r") as fp:
        fcntl.flock(fp, fcntl.LOCK_EX)
        run("list", root_id, expected=1, nossh=True, contains="already in use")
    linked = base / "linked-cache"
    linked.symlink_to(cache)
    run("roots", directory=linked, expected=1, nossh=True)
    public = base / "public"
    public.mkdir()
    public.chmod(0o755)
    run("roots", directory=public, expected=1, nossh=True)
    catalog.write_bytes(b"invalid")
    run("list", root_id, expected=1, nossh=True, contains="Damaged")
    assert run("sync", root_id, "--full")[-1]["count"] == len(reappeared) + len(names)
