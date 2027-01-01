# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow", "pillow-jxl-plugin"]
# ///
"""End-to-end checks of shadowroom-remote on generated pictures.

uv run --script remote-blood/check.py /absolute/path/shadowroom-remote [WORK_FOLDER]

Every group has its own folder, photos and helper, and the groups run together.
No network, SSH or existing photo is used.
"""
import concurrent.futures
import hashlib
import io
import json
import os
import pathlib
import random
import select
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import traceback

import pillow_jxl  # noqa: F401
from PIL import Image, ImageDraw
from PIL.TiffImagePlugin import IFDRational

sys.dont_write_bytecode = True
from client_check import desktop

HELPER = os.path.abspath(sys.argv[1])
WORK = pathlib.Path(tempfile.mkdtemp(prefix="remote-check-", dir=sys.argv[2] if len(sys.argv) > 2 else os.environ.get("TMPDIR")))
MAX_PAYLOAD = 16 * 1024 * 1024 - 256 * 1024 - 4


class Closed(Exception):
    pass


class Client:
    def __init__(self, base, roots, *extra, hello=True):
        self.args = [HELPER, "serve", "--stdio", "--no-discover", "--state-dir", str(base / "state")]
        for r in roots:
            self.args += ["--root", str(r)]
        with (base / "stderr.txt").open("ab") as diagnostics:
            self.p = subprocess.Popen(self.args + list(extra), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=diagnostics,
                                      bufsize=0, env={"HOME": str(base), "PATH": "/usr/bin"})
        self.next = 0
        self.held = b""
        if hello:
            self.hello = self.ask("hello", protocol_version=1, app_version="check")[0]

    def raw(self, data):
        self.p.stdin.write(data)

    def post(self, type, /, id=None, **fields):
        if id is None:
            self.next += 1
            id = self.next
        body = json.dumps({"id": id, "done": True, "payload_len": 0, "message": {"type": type, **fields}}).encode()
        self.raw(struct.pack("<II", len(body) + 4, len(body)) + body)
        return id

    def take(self, n, limit):
        end = time.monotonic() + limit
        while len(self.held) < n:
            left = end - time.monotonic()
            if left <= 0 or not select.select([self.p.stdout], [], [], left)[0]:
                raise TimeoutError
            got = os.read(self.p.stdout.fileno(), 1 << 20)
            if not got:
                raise Closed(len(self.held))
            self.held += got
        out, self.held = self.held[:n], self.held[n:]
        return out

    def frame(self, limit=30):
        total, size = struct.unpack("<II", self.take(8, limit))
        assert total <= 16 << 20 and size <= 256 << 10
        head = json.loads(self.take(size, limit))
        data = self.take(total - 4 - size, limit)
        assert head["payload_len"] == len(data)
        return head, data

    def ask(self, type, /, **fields):
        """The final message, its payload and the messages before it."""
        id = self.post(type, **fields)
        before = []
        while True:
            head, data = self.frame()
            assert head["id"] == id, head
            if head["done"]:
                return head["message"], data, before
            before.append(head["message"])

    def good(self, type, /, **fields):
        m, data, before = self.ask(type, **fields)
        assert m["type"] != "error", m
        return m, data, before

    def bad(self, text, type, /, **fields):
        m, _, _ = self.ask(type, **fields)
        assert m["type"] == "error" and text in m["message"], (text, m)

    def photos(self, root, since=0):
        m, _, list_ = self.good("photos", root=root, since_revision=since)
        return {x["key"]["relative_path"]: x for x in list_ if x["type"] == "photo"}, [x["relative_path"] for x in list_ if x["type"] == "deleted"], m

    def index(self, root):
        m, _, before = self.good("index", root=root)
        assert m["type"] == "indexed"
        return m, [x["message"] for x in before if x["type"] == "error"]

    def close(self, code=0):
        self.p.stdin.close()
        try:
            assert self.p.wait(10) == code, self.p.returncode
        finally:
            self.p.kill()
            self.p.stdout.close()


def picture(w, h, mode="RGB"):
    im = Image.linear_gradient("L").resize((w, h))
    im = Image.merge("RGB", (im, im.transpose(Image.Transpose.FLIP_TOP_BOTTOM), Image.new("L", (w, h), 90)))
    ImageDraw.Draw(im).rectangle([0, 0, w // 4, h // 4], fill=(255, 0, 0))
    return im.convert(mode)


def exif(turn=1, model="X100V"):
    e = Image.Exif()
    e[0x112], e[0x10F], e[0x110] = turn, "FUJIFILM", model
    i = e.get_ifd(0x8769)
    i[0x9003], i[0x9011], i[0x8827], i[0x829D] = "2024:05:06 07:08:09", "+02:00", 400, IFDRational(28, 10)
    return e


def jpeg(w, h, turn=1):
    out = io.BytesIO()
    picture(w, h).save(out, "JPEG", quality=92, exif=exif(turn))
    return out.getvalue()


def raw(w, h):
    """A TIFF header with camera data, followed by a camera preview."""
    block = exif(model="Z 9").tobytes()
    return block[6 if block.startswith(b"Exif") else 0:] + b"\0" * 64 + jpeg(w, h)


def photos_in(base):
    root = base / "my photos é"
    (root / "trip/day 1").mkdir(parents=True)
    (root / "a.jpg").write_bytes(jpeg(1200, 800))
    (root / "turned.jpg").write_bytes(jpeg(1200, 800, 6))
    picture(500, 300, "RGBA").save(root / "trip/b.png")
    picture(500, 300).save(root / "trip/day 1/c.webp")
    picture(500, 300).save(root / "trip/day 1/d.tif")
    picture(500, 300).save(root / "trip/day 1/e.bmp")
    (root / "pair.NEF").write_bytes(raw(640, 480))
    (root / "pair.jpg").write_bytes(jpeg(900, 600))
    (root / "alone.nef").write_bytes(raw(1000, 700))
    (root / "notes.txt").write_text("no photo")
    (root / ".hidden.jpg").write_bytes(jpeg(64, 64))
    return root


def tree(root):
    return {str(p): (p.stat().st_mtime_ns, hashlib.sha256(p.read_bytes()).hexdigest()) for p in sorted(root.rglob("*")) if p.is_file() and not p.is_symlink()}


def protocol(base):
    root = photos_in(base)
    c = Client(base, [root], hello=False)
    m, _, _ = c.ask("ping")
    assert m["code"] == "hello_required"
    m, _, _ = c.ask("hello", protocol_version=2, app_version="x")
    assert m["code"] == "version_mismatch"
    m, _, _ = c.ask("hello", protocol_version=1, app_version="x")
    assert m["protocol_version"] == 1 and len(m["device_id"]) == 32
    assert {"read_only", "cancel", "flow_control_v1", "preview_jpeg_first_v4", "analyze", "index", "read_range"} <= set(m["capabilities"])
    assert c.good("ping")[0] == {"type": "pong"}
    c.bad("Unknown root id", "index", root="nope")
    assert c.good("cancel", request_id=999)[0] == {"type": "cancelled", "request_id": 999}
    # One frame in single bytes, then two in one write.
    body = b'{"id":70,"done":true,"payload_len":0,"message":{"type":"ping","later":1}}'
    whole = struct.pack("<II", len(body) + 4, len(body)) + body
    for i in range(len(whole)):
        c.raw(whole[i:i + 1])
    assert c.frame()[0]["id"] == 70
    c.raw(whole + whole.replace(b'"id":70', b'"id":71'))
    assert [c.frame()[0]["id"], c.frame()[0]["id"]] == [70, 71]
    device = m["device_id"]
    c.close()
    c = Client(base, [root])
    assert c.hello["device_id"] == device
    c.close()

    def fatal(data):
        c = Client(base, [root])
        c.raw(data)
        try:
            c.frame(5)
            raise AssertionError(data[:60])
        except Closed:
            pass
        c.close(1)

    def wrap(body):
        return struct.pack("<II", len(body) + 4, len(body)) + body

    fatal(struct.pack("<I", 3))
    fatal(struct.pack("<I", (16 << 20) + 1))
    fatal(struct.pack("<II", 400_000, 300_000))
    fatal(struct.pack("<II", 100, 0))
    fatal(struct.pack("<II", 1000, 10))
    fatal(wrap(b"{nonsense}"))
    fatal(wrap(b'{"id":\xff}'))
    fatal(wrap(b'{"id":0,"done":true,"payload_len":0,"message":{"type":"ping"}}'))
    fatal(wrap(b'{"id":1,"id":2,"done":true,"payload_len":0,"message":{"type":"ping"}}'))
    fatal(wrap(b'{"id":1,"done":true,"payload_len":0,"message":{"type":"stat","type":"ping"}}'))
    fatal(wrap(b'{"id":1,"done":false,"payload_len":0,"message":{"type":"ping"}}'))
    fatal(wrap(b'{"id":1,"done":true,"payload_len":5,"message":{"type":"ping"}}'))
    fatal(wrap(b'{"id":1,"done":true,"payload_len":0,"message":{"type":"write"}}'))
    fatal(wrap(b'{"id":1,"done":true,"payload_len":0,"message":{"type":"stat","root":"x"}}'))
    fatal(wrap(b'{"id":1,"done":true,"payload_len":0,"message":{"type":"flow_control","window":0}}'))
    fatal(wrap(b'{"id":1,"done":true,"payload_len":0,"message":{"type":"hello","protocol_version":1,"app_version":"x"}}'))
    # Half a frame at the end: an ordinary end once a session exists, else an error.
    c = Client(base, [root])
    c.raw(b"\x10\0")
    c.close(0)
    c = Client(base, [root], hello=False)
    c.raw(b"\x10\0")
    c.close(1)


def indexing(base):
    root = photos_in(base)
    before = tree(root)
    c = Client(base, [root])
    (r,) = c.good("list_roots")[0]["roots"]
    assert r["path"] == str(root) and r["label"] == root.name and len(r["id"]) == 64
    assert c.photos(r["id"])[2]["revision"] == 0
    m, warnings = c.index(r["id"])
    assert not warnings and m["revision"] == 1 and m["progress"]["phase"] == "finished", (m, warnings)
    assert m["progress"]["scanned"] == 9 and m["progress"]["indexed"] == 8
    got, gone, end = c.photos(r["id"])
    assert set(got) == {"a.jpg", "turned.jpg", "trip/b.png", "trip/day 1/c.webp", "trip/day 1/d.tif", "trip/day 1/e.bmp", "pair.NEF", "alone.nef"} and not gone
    a = got["a.jpg"]["metadata"]
    assert (a["width"], a["height"], a["orientation"], a["camera"], a["iso"], a["aperture"]) == (1200, 800, 1, "X100V", 400, 2.8), a
    assert (a["captured_offset"], a["capture_time_kind"], a["captured_at"]) == ("+02:00", "offset", 1714972089000), a
    assert a["filename"] == "a.jpg" and a["folder"] == "" and a["source"] == {"type": "local"} and a["flag"] == "None"
    assert got["turned.jpg"]["metadata"]["orientation"] == 6 and got["turned.jpg"]["metadata"]["width"] == 1200
    assert got["trip/day 1/d.tif"]["metadata"]["width"] == 500 and got["trip/day 1/d.tif"]["metadata"]["folder"] == "trip/day 1"
    pair = got["pair.NEF"]
    assert pair["key"]["companion_path"] == "pair.jpg" and pair["metadata"]["camera"] == "Z 9"
    assert (pair["metadata"]["width"], pair["metadata"]["height"]) == (900, 600), pair
    assert got["alone.nef"]["key"]["companion_path"] is None
    assert len({x["metadata"]["id"] for x in got.values()}) == 8
    # Nothing changed: same revision, nothing to send.
    m, _ = c.index(r["id"])
    assert m["revision"] == 1 and m["progress"]["unchanged"] == 8 and m["progress"]["indexed"] == 0
    assert c.photos(r["id"], 1)[0] == {}
    c.bad("Revision ahead", "photos", root=r["id"], since_revision=2)
    # Hashes are published as a revision of their own.
    m = c.good("analyze", root=r["id"])[0]
    assert m["progress"]["indexed"] == 8 and m["progress"]["errors"] == 0 and m["revision"] == 2, m
    got, _, _ = c.photos(r["id"], 1)
    assert len(got) == 8 and all(isinstance(x["metadata"]["dhash"], int) for x in got.values())
    history = end["history"]
    c.close()

    assert tree(root) == before, "the photos changed"
    (root / "a.jpg").unlink()
    (root / "trip/new.jpg").write_bytes(jpeg(300, 200))
    (root / "trip/broken.jpg").write_bytes(b"\xff\xd8\xffgarbage")
    c = Client(base, [root])
    m, warnings = c.index(r["id"])
    assert m["progress"]["errors"] == 1 and "broken.jpg" in warnings[0]
    # With an error nothing is taken for deleted.
    assert "a.jpg" in c.photos(r["id"])[0]
    (root / "trip/broken.jpg").unlink()
    m, warnings = c.index(r["id"])
    got, gone, end = c.photos(r["id"], 2)
    assert sorted(gone) == ["a.jpg", "trip/broken.jpg"] and set(got) == {"trip/new.jpg"}, (gone, set(got))
    assert end["history"] == history
    # An unreadable folder keeps its records.
    (root / "trip").chmod(0)
    m, warnings = c.index(r["id"])
    (root / "trip").chmod(0o755)
    assert m["progress"]["errors"] == 1 and "trip/new.jpg" in c.photos(r["id"])[0]
    # So does an empty root, such as a drive that is not mounted.
    kept = base / "kept"
    kept.mkdir()
    for x in list(root.iterdir()):
        x.rename(kept / x.name)
    m, _ = c.index(r["id"])
    assert len(c.photos(r["id"])[0]) == 8
    for x in list(kept.iterdir()):
        x.rename(root / x.name)
    c.close()
    # A damaged manifest is never served, silently reset or overwritten.
    path = base / "state" / f"{r['id']}.json"
    original = path.read_text()
    for fault in ["truncated", "duplicate", "identity", "metadata", "future", "tombstone", "overflow", "wrong-name"]:
        manifest = json.loads(original)
        name = next(iter(manifest["records"]))
        item = manifest["records"][name]
        if fault == "identity":
            item["key"]["volume_id"] = "elsewhere"
        elif fault == "metadata":
            item["metadata"]["size_bytes"] += 1
        elif fault == "future":
            item["revision"] = manifest["revision"] + 1
        elif fault == "tombstone":
            manifest["deleted"][name] = 1
        elif fault == "overflow":
            manifest["revision"] = 2**64 - 1
        elif fault == "wrong-name":
            manifest["records"]["other.jpg"] = manifest["records"].pop(name)
        bad = json.dumps(manifest)
        if fault == "truncated":
            bad = bad[:-2]
        elif fault == "duplicate":
            bad = '{"revision":1,' + bad[1:]
        path.write_text(bad)
        p = subprocess.run(c.args, stdin=subprocess.DEVNULL, capture_output=True, timeout=10, check=False)
        assert p.returncode == 1 and b"manifest" in p.stderr and path.read_text() == bad, (fault, p)


def sidecar_decisions(base):
    root = photos_in(base)
    xmp = root / "a.xmp"
    xmp.write_text('<rdf:Description xmp:Rating="4" xmp:Label="reD" shadowroom:Flag="pick"/>')
    (root / "pair.XMP").write_text('<x><xmp:Rating>-1</xmp:Rating><xmp:Label> Green </xmp:Label></x>')
    (root / "turned.jpg.xmp").write_text('<x xmp:Rating="-1" shadowroom:PriorRating="3" shadowroom:Trashed="true"/>')
    (root / "trip/b.png.xmp").write_text('<x xmp:Label="Blue"/>')
    # The shared sidecar must not decide two independent files.
    picture(4, 3).save(root / "trip/b.tif")
    (root / "trip/b.xmp").write_text('<x xmp:Rating="5"/>')
    before = tree(root)
    c = Client(base, [root])
    r = c.good("list_roots")[0]["roots"][0]["id"]
    m, warnings = c.index(r)
    assert m["revision"] == 1 and not warnings, warnings
    got = c.photos(r)[0]

    def decision(name):
        p = got[name]["metadata"]
        return (p["rating"], p["flag"], p["label"], p["trashed"])

    assert decision("a.jpg") == (4, "Pick", "Red", False)
    assert decision("turned.jpg") == (3, "Reject", "None", True)
    assert decision("pair.NEF") == (0, "Reject", "Green", False)
    assert decision("trip/b.png") == (0, "None", "Blue", False)
    assert decision("trip/b.tif") == (0, "None", "None", False)
    assert c.index(r)[0]["revision"] == 1
    c.close()
    assert tree(root) == before
    c = Client(base, [root])
    got = c.photos(r)[0]
    assert decision("turned.jpg") == (3, "Reject", "None", True)
    # Sidecar-only edits must reach a delta sync even if no image changed.
    xmp.write_text('<x xmp:Rating="0" shadowroom:Flag="none"/>')
    m, warnings = c.index(r)
    got = c.photos(r, 1)[0]
    assert m["revision"] == 2 and not warnings and set(got) == {"a.jpg"}
    assert decision("a.jpg") == (0, "None", "Red", False)
    xmp.unlink()
    (base / "outside.xmp").write_text('<x xmp:Rating="5"/>')
    xmp.symlink_to(base / "outside.xmp")
    (root / "a.XMP").write_text('<x xmp:Rating="5"/>')
    os.mkfifo(root / "alone.xmp")
    (root / "trip/day 1/c.xmp").write_bytes(b"\xff")
    with (root / "trip/day 1/d.xmp").open("wb") as fp:
        fp.truncate(4 * 1024 * 1024 + 1)
    m, warnings = c.index(r)
    assert m["revision"] == 2 and len(warnings) == 4, warnings
    got = c.photos(r)[0]
    assert decision("a.jpg") == (0, "None", "Red", False)
    assert (base / "outside.xmp").read_text() == '<x xmp:Rating="5"/>'
    c.close()


def previews(base):
    root = photos_in(base)
    (root / "damaged.jpg").write_bytes(jpeg(1200, 800)[:900])
    # Tables only: valid start, no picture.
    c = Client(base, [root])
    r = c.good("list_roots")[0]["roots"][0]
    c.index(r["id"])
    got = c.photos(r["id"])[0]

    def preview(name, kind, most=MAX_PAYLOAD, client=None):
        m, data, _ = (client or c).good("preview", key=got[name]["key"], kind=kind, max_bytes=most)
        im = Image.open(io.BytesIO(data))
        im.load()
        assert im.format == "JPEG" and im.size == (m["width"], m["height"]) and m["mime"] == "image/jpeg"
        return m, im, data

    def near(im, at, color):
        px = im.convert("RGB").getpixel(at)
        assert all(abs(a - b) < 24 for a, b in zip(px, color)), (px, color)

    m, im, first = preview("a.jpg", "Full")
    assert im.size == (1200, 800) and "Full resolution" in m["rendering_note"] and not m["embedded_raw"] and not m["rendered_raw"]
    near(im, (20, 20), (255, 0, 0))
    assert preview("a.jpg", "Fit")[1].size == (1200, 800)
    assert preview("a.jpg", "Thumbnail")[1].size == (384, 256)
    # Upright: the red corner moves to the top right.
    m, im, _ = preview("turned.jpg", "Full")
    assert im.size == (800, 1200)
    near(im, (780, 20), (255, 0, 0))
    assert preview("turned.jpg", "Thumbnail")[1].size == (256, 384)
    for name in ["trip/b.png", "trip/day 1/c.webp", "trip/day 1/d.tif", "trip/day 1/e.bmp"]:
        m, im, _ = preview(name, "Full")
        assert im.size == (500, 300), name
        near(im, (10, 10), (255, 0, 0))
    m, im, _ = preview("pair.NEF", "Full")
    assert im.size == (900, 600) and "paired companion" in m["rendering_note"] and not m["embedded_raw"]
    m, im, _ = preview("alone.nef", "Full")
    assert im.size == (1000, 700) and m["embedded_raw"] and "embedded RAW" in m["rendering_note"]
    if "damaged.jpg" in got:
        assert c.ask("preview", key=got["damaged.jpg"]["key"], kind="Fit", max_bytes=MAX_PAYLOAD)[0]["type"] == "error"
    # Limits are errors, never a smaller picture.
    c.bad("exceeds max_bytes", "preview", key=got["a.jpg"]["key"], kind="Full", max_bytes=100)
    c.bad("outside bounds", "preview", key=got["a.jpg"]["key"], kind="Full", max_bytes=0)
    c.bad("outside bounds", "preview", key=got["a.jpg"]["key"], kind="Full", max_bytes=MAX_PAYLOAD + 1)
    c.bad("Stale photo key", "preview", key={**got["a.jpg"]["key"], "size_bytes": 1}, kind="Fit", max_bytes=1000)
    c.bad("Volume identity", "preview", key={**got["a.jpg"]["key"], "volume_id": "x"}, kind="Fit", max_bytes=1000)
    c.bad("not indexed", "preview", key={**got["a.jpg"]["key"], "relative_path": "../a.jpg"}, kind="Fit", max_bytes=1000)
    c.close()

    # The cache survives a restart; a damaged entry is made again.
    c = Client(base, [root])
    files = sorted((base / "state/jpeg-blood-v1").iterdir())
    assert files and all(f.stat().st_mode & 0o77 == 0 for f in files)
    stamp = {f: f.stat().st_ino for f in files}
    assert preview("a.jpg", "Full")[2] == first
    assert {f: f.stat().st_ino for f in files} == stamp, "a cached preview was made again"
    for f in files:
        data = bytearray(f.read_bytes())
        data[-20] ^= 1
        f.write_bytes(data)
    assert preview("a.jpg", "Full")[2] == first
    # A source that changed is refused, cached or not.
    with open(root / "a.jpg", "ab") as f:
        f.write(b"x")
    c.bad("Source changed", "preview", key=got["a.jpg"]["key"], kind="Full", max_bytes=MAX_PAYLOAD)
    with open(root / "pair.jpg", "ab") as f:
        f.write(b"x")
    c.bad("Preview source changed", "preview", key=got["pair.NEF"]["key"], kind="Full", max_bytes=MAX_PAYLOAD)
    c.close()

    # Trimming a managed cache never unlinks an unrelated file or symlink.
    folder = base / "state/jpeg-blood-v1"
    (folder / "notes.preview").write_bytes(b"keep")
    link = folder / ("0" * 64 + ".preview")
    link.symlink_to(folder / "notes.preview")
    c = Client(base, [root], "--cache-budget-mb", "0")
    c.close()
    assert link.is_symlink() and link.read_bytes() == b"keep"
    assert not any(f.exists() for f in files)

    # Small budgets: the cache stays below its limit and a large picture is refused.
    small = base / "small"
    small.mkdir()
    c = Client(small, [root], "--cache-budget-mb", "0", "--decode-budget-mb", "64")
    c.index(r["id"])
    got.update(c.photos(r["id"])[0])
    preview("turned.jpg", "Thumbnail")
    assert not list((small / "state/jpeg-blood-v1").iterdir())
    picture(3000, 2000).save(root / "large.png")
    c.index(r["id"])
    got.update(c.photos(r["id"])[0])
    c.bad("--decode-budget-mb", "preview", key=got["large.png"]["key"], kind="Fit", max_bytes=MAX_PAYLOAD)
    c.close()


def damaged(base):
    """Broken files are errors of one photo; the session goes on."""
    root = base / "broken"
    root.mkdir()
    good = {"jpg": jpeg(320, 240, 6), "nef": raw(320, 240)}
    for ending, format in [("png", "PNG"), ("webp", "WEBP"), ("bmp", "BMP"), ("tif", "TIFF"), ("jxl", "JXL")]:
        out = io.BytesIO()
        picture(321, 240).save(out, format)
        good[ending] = out.getvalue()
    pick = random.Random(7)
    for ending, data in good.items():
        (root / f"good.{ending}").write_bytes(data)
        for i in range(60):
            bad = bytearray(data)
            if i % 3 == 0:
                bad = bad[:pick.randrange(1, len(bad))]
            else:
                # Most fields that matter are near the start.
                span = min(len(bad), 400) if i % 3 == 1 else len(bad)
                for _ in range(pick.randrange(1, 12)):
                    bad[pick.randrange(span)] = pick.randrange(256)
            (root / f"bad{i:02}.{ending}").write_bytes(bad)
        (root / f"wrong.{ending}").write_bytes(b"")
    (root / "photo.heic").write_bytes(b"\0\0\0\x18ftypheic" + bytes(200))
    c = Client(base, [root])
    r = c.good("list_roots")[0]["roots"][0]["id"]
    c.index(r)
    got = c.photos(r)[0]
    assert len(got) == 7 * 62 + 1 - paired(got), len(got)
    m = got["good.jxl"]["metadata"]
    assert (m["width"], m["height"], m["orientation"]) == (321, 240, 1), m
    done = refused = 0
    for x in got.values():
        for kind in ["Thumbnail", "Full"]:
            m, data, _ = c.ask("preview", key=x["key"], kind=kind, max_bytes=MAX_PAYLOAD)
            if m["type"] == "error":
                refused += 1
            else:
                done += 1
                assert Image.open(io.BytesIO(data)).size == (m["width"], m["height"])
    assert done > 100 and refused > 100, (done, refused)
    assert c.good("preview", key=got["good.png"]["key"], kind="Full", max_bytes=MAX_PAYLOAD)[0]["width"] == 321
    assert c.good("analyze", root=r)[0]["progress"]["errors"] > 50
    c.close()


def paired(got):
    return sum(x["key"]["companion_path"] is not None for x in got.values())


def confinement(base):
    root = photos_in(base)
    secret = base / "secret"
    secret.mkdir()
    (secret / "s.jpg").write_bytes(jpeg(64, 64))
    (root / "link.jpg").symlink_to(secret / "s.jpg")
    (root / "linked").symlink_to(secret)
    (root / "inside.jpg").symlink_to("a.jpg")
    os.mkfifo(root / "pipe.jpg")
    c = Client(base, [root])
    r = c.good("list_roots")[0]["roots"][0]["id"]
    for path, why in [("../secret/s.jpg", "Parent traversal"), ("trip/../../secret/s.jpg", "Parent traversal"), ("trip/..", "Parent traversal"),
                      (str(secret / "s.jpg"), "Absolute"), ("/etc/passwd", "Absolute"), ("link.jpg", "Symlinks"), ("inside.jpg", "Symlinks"),
                      ("linked/s.jpg", "Symlinks"), ("linked", "Symlinks"), ("a.jpg\0x", "NUL"), ("missing.jpg", "no such file"), ("a.jpg/x", "not a folder")]:
        c.bad(why, "stat", root=r, path=path)
        c.bad(why, "read_range", root=r, path=path, offset=0, len=10)
    assert c.good("stat", root=r, path="")[0]["is_dir"]
    m = c.good("stat", root=r, path="./a.jpg")[0]
    assert m["size_bytes"] == (root / "a.jpg").stat().st_size and m["modified_at"] == (root / "a.jpg").stat().st_mtime_ns // 1_000_000
    data = (root / "a.jpg").read_bytes()
    assert c.good("read_range", root=r, path="a.jpg", offset=5, len=100)[1] == data[5:105]
    assert c.good("read_range", root=r, path="a.jpg", offset=len(data) - 3, len=100)[1] == data[-3:]
    assert c.good("read_range", root=r, path="a.jpg", offset=len(data) + 9, len=100)[1] == b""
    c.bad("1 MiB", "read_range", root=r, path="a.jpg", offset=0, len=(1 << 20) + 1)
    c.bad("overflow", "read_range", root=r, path="a.jpg", offset=(1 << 64) - 1, len=10)
    c.bad("regular file", "read_range", root=r, path="trip", offset=0, len=10)
    c.bad("regular file", "read_range", root=r, path="pipe.jpg", offset=0, len=10)
    c.index(r)
    got = c.photos(r)[0]
    assert not {"link.jpg", "inside.jpg", "pipe.jpg", "linked/s.jpg"} & set(got)
    # A photo that became a link after the scan.
    (root / "a.jpg").rename(secret / "a.jpg")
    (root / "a.jpg").symlink_to(secret / "a.jpg")
    c.bad("Symlinks", "preview", key=got["a.jpg"]["key"], kind="Fit", max_bytes=MAX_PAYLOAD)
    # So does the root itself.
    root.rename(base / "moved")
    root.symlink_to(base / "moved")
    c.bad("Root moved", "stat", root=r, path="turned.jpg")
    assert c.ask("index", root=r)[0]["type"] == "error"
    root.unlink()
    root.mkdir()
    (root / "turned.jpg").write_bytes(b"unexpected data")
    c.bad("Root moved", "stat", root=r, path="turned.jpg")
    c.bad("Root moved", "read_range", root=r, path="turned.jpg", offset=0, len=10)
    c.bad("Root moved", "preview", key=got["turned.jpg"]["key"], kind="Fit", max_bytes=MAX_PAYLOAD)
    assert c.ask("index", root=r)[0]["type"] == "error"
    (root / "turned.jpg").unlink()
    root.rmdir()
    (base / "moved").rename(root)
    assert c.good("stat", root=r, path="turned.jpg")[0]["size_bytes"] == (root / "turned.jpg").stat().st_size
    c.close()

    def refuse(why, *args):
        p = subprocess.run([HELPER, *map(str, args)], stdin=subprocess.DEVNULL, capture_output=True, env={"HOME": str(base)}, timeout=20, check=False)
        assert p.returncode == 1 and not p.stdout and why in p.stderr.decode(), (why, p)

    refuse("outside photo roots", "serve", "--stdio", "--root", root, "--state-dir", root / "state")
    refuse("outside photo roots", "serve", "--stdio", "--root", root, "--state-dir", root)
    refuse("may not contain ..", "serve", "--stdio", "--root", root, "--state-dir", f"{base}/x/../y")
    shared = base / "shared-state"
    shared.mkdir()
    shared.chmod(0o777)
    refuse("writable by other users", "serve", "--stdio", "--root", root, "--state-dir", shared)
    assert not list(shared.iterdir())
    shared.chmod(0o700)
    target = root / "turned.jpg"
    before = target.read_bytes()
    os.link(target, shared / "agent.lock")
    refuse("Unsafe agent state lock", "serve", "--stdio", "--root", root, "--state-dir", shared)
    assert target.read_bytes() == before and not (shared / "device-id").exists()
    assert not (root / "state").exists()
    refuse("at least one photo folder", "serve", "--stdio", "--state-dir", base / "none")
    refuse("--stdio", "serve", "--root", root)
    refuse("Unknown argument", "serve", "--stdio", "--root", root, "--listen", "1")
    refuse("Missing value", "serve", "--stdio", "--root", "--state-dir", base / "none")
    refuse("between 64", "serve", "--stdio", "--root", root, "--decode-budget-mb", "1")
    refuse("directory", "serve", "--stdio", "--root", root / "notes.txt", "--state-dir", base / "none")
    refuse("no such file", "serve", "--stdio", "--root", base / "nothing", "--state-dir", base / "none")
    assert not (base / "none").exists()
    p = subprocess.run([HELPER, "--version"], capture_output=True, text=True, check=True)
    assert p.stdout == "shadowroom-remote 0.2.26 protocol 1\n"


def resume_scan(base):
    root = base / "library"
    root.mkdir()
    data = jpeg(48, 32)
    for i in range(768):
        (root / f"{i:04}.jpg").write_bytes(data)
    (root / "0002.xmp").write_text('<x xmp:Rating="1"/>')

    def cancel_after_checkpoint(c, expected):
        scan = c.post("index", root=rid)
        while True:
            h, _ = c.frame()
            assert h["id"] == scan and not h["done"], h
            if h["message"].get("indexed", 0) >= 128:
                break
        stop = c.post("cancel", request_id=scan)
        terminals = {}
        while len(terminals) < 2:
            h, _ = c.frame()
            if h["done"]:
                terminals[h["id"]] = h["message"]
        assert terminals[stop]["type"] == "cancelled"
        assert terminals[scan]["cancelled"] and terminals[scan]["revision"] == expected
        assert draft.stat().st_mode & 0o777 == 0o600

    c = Client(base, [root])
    rid = c.good("list_roots")[0]["roots"][0]["id"]
    draft = base / "state" / f"{rid}.json.scan-v1"
    cancel_after_checkpoint(c, 0)
    assert c.photos(rid)[0] == {}
    c.close()
    (root / "0000.jpg").write_bytes(jpeg(91, 47))
    (root / "0001.jpg").unlink()
    (root / "0002.xmp").write_text('<x xmp:Rating="5"/>')
    c = Client(base, [root])
    assert c.photos(rid)[0] == {}
    result, warnings = c.index(rid)
    assert result["progress"]["reused"] >= 126 and not warnings, (result, warnings)
    assert result["revision"] == 1 and not draft.exists()
    got = c.photos(rid)[0]
    assert len(got) == 767 and "0001.jpg" not in got
    assert got["0000.jpg"]["metadata"]["width"] == 91
    assert got["0002.jpg"]["metadata"]["rating"] == 5
    for p in root.glob("*.jpg"):
        os.utime(p, (2, 2))
    cancel_after_checkpoint(c, 1)
    assert c.photos(rid, 1)[0] == {}
    c.close()
    # A torn private checkpoint is disposable. The published manifest
    # remains authoritative and provides the same cursor until success.
    draft.write_bytes(draft.read_bytes()[:-10])
    c = Client(base, [root])
    assert c.photos(rid, 1)[0] == {}
    result, warnings = c.index(rid)
    assert result["revision"] == 2 and result["progress"]["reused"] == 0 and not warnings
    assert not draft.exists()
    c.close()


def flow(base):
    root = base / "many"
    root.mkdir()
    data = jpeg(200, 150)
    for i in range(1500):
        (root / f"{i:05}.jpg").write_bytes(data)
    c = Client(base, [root])
    r = c.good("list_roots")[0]["roots"][0]["id"]
    # A cancellation is answered while the scan runs.
    scan = c.post("index", root=r)
    head, _ = c.frame()
    assert head["id"] == scan and head["message"]["phase"] == "started"
    stop = c.post("cancel", request_id=scan)
    order = []
    while len(order) < 2:
        head, _ = c.frame()
        if head["done"]:
            order.append(head["id"])
    assert order == [stop, scan] and head["message"]["cancelled"] and head["message"]["revision"] == 0, (order, head)
    assert c.photos(r)[0] == {}, "a cancelled scan was published"
    m, _ = c.index(r)
    assert m["progress"]["indexed"] == 1500
    # A ping and a preview are answered in the middle of a long run.
    key = c.photos(r)[0]["00007.jpg"]["key"]
    long = c.post("analyze", root=r)
    c.frame()
    quick = {c.post("ping"), c.post("preview", key=key, kind="Fit", max_bytes=MAX_PAYLOAD)}
    while quick:
        head, _ = c.frame()
        assert head["id"] != long or not head["done"], "the long run held the others back"
        if head["done"]:
            assert head["message"]["type"] in ("pong", "preview")
            quick.remove(head["id"])
    c.post("cancel", request_id=long)
    while not (head["id"] == long and head["done"]):
        head, _ = c.frame()
    assert head["message"]["code"] == "cancelled"
    # Without flow control everything comes at once.
    assert len(c.photos(r)[0]) == 1500
    c.post("flow_control", window=100)
    id = c.post("photos", root=r, since_revision=0)
    count = 0
    for _ in range(100):
        assert not c.frame()[0]["done"]
        count += 1
    try:
        c.frame(0.5)
        raise AssertionError("more frames than the window allows")
    except TimeoutError:
        pass
    # The session still works while the stream waits.
    other = c.post("stat", root=r, path="00001.jpg")
    c.post("credit", request_id=id, frames=250)
    for _ in range(250):
        assert c.frame()[0]["id"] == id
    c.post("credit", request_id=id, frames=5000)
    while True:
        head, _ = c.frame()
        if head["id"] == id and head["done"]:
            break
        count += 1
    assert count + 250 == 1500 and c.frame()[0]["id"] == other
    # A waiting stream can be cancelled.
    id = c.post("photos", root=r, since_revision=0)
    for _ in range(100):
        c.frame()
    c.post("cancel", request_id=id)
    ends = [c.frame()[0]["message"], c.frame()[0]["message"]]
    assert ends[0]["type"] == "cancelled" and ends[1]["code"] == "cancelled", ends
    # At most 32 requests at a time; the blocked stream holds the others back.
    id = c.post("photos", root=r, since_revision=0)
    for _ in range(100):
        c.frame()
    rest = [c.post("ping") for _ in range(40)]
    busy = [c.frame()[0] for _ in range(9)]
    assert all(b["message"].get("code") == "busy" for b in busy), busy
    c.post("credit", request_id=id, frames=5000)
    seen = {}
    while len(seen) < 32:
        head, _ = c.frame()
        if head["done"]:
            seen[head["id"]] = head["message"]["type"]
    assert seen[id] == "synced" and set(seen) - {id} == set(rest[:31])
    # The client leaves in the middle of a scan.
    for i in range(1500):
        os.utime(root / f"{i:05}.jpg", (1, 1))
    c.post("index", root=r)
    c.frame()
    start = time.monotonic()
    c.close()
    assert time.monotonic() - start < 2
    # And a client that stops reading as well.
    c = Client(base, [root])
    c.post("photos", root=r, since_revision=0)
    c.p.stdout.close()
    assert c.p.wait(10) == 0


def one_owner(base):
    root = photos_in(base)
    c = Client(base, [root])
    p = subprocess.run(c.args, stdin=subprocess.DEVNULL, capture_output=True, timeout=20, check=False)
    assert p.returncode == 1 and b"already in use" in p.stderr, p
    c.close()
    assert (base / "state").stat().st_mode & 0o77 == 0
    # A manifest from the Rust helper is taken over with its IDs and history.
    c = Client(base, [root])
    r = c.good("list_roots")[0]["roots"][0]["id"]
    c.index(r)
    c.close()
    path = base / "state" / f"{r}.json"
    old = json.loads(path.read_text())
    old["history"] = "ab" * 16
    for i, x in enumerate(old["records"].values()):
        x["metadata"]["id"] = 100 + i
        x["metadata"]["future_field"] = None
    old["deleted"] = {"gone.jpg": 1}
    path.write_text(json.dumps(old))
    c = Client(base, [root])
    got, gone, end = c.photos(r)
    assert end["history"] == "ab" * 16 and gone == ["gone.jpg"] and min(x["metadata"]["id"] for x in got.values()) == 100
    assert c.index(r)[0]["progress"]["unchanged"] == 8
    c.close()


def probing(base):
    """`probe` through a stand-in for ssh that runs the command locally."""
    root = photos_in(base)
    tools = base / "bin"
    tools.mkdir()
    approved = [HELPER, "serve", "--stdio", "--no-discover", "--root", str(root), "--state-dir", str(base / "state")]
    (tools / "approved").write_text(json.dumps(approved))
    stub = r"""#!@PYTHON@ -I
import json, os, shlex, sys
from pathlib import Path
tools = Path(__file__).resolve().parent
(tools.parent / "args").write_text("\n".join(sys.argv[1:]) + "\n")
if sys.argv[-1] == "exit 3":
    sys.exit(3)
if sys.argv[-1] == "echo Welcome to this computer; cat":
    print("Welcome to this computer", flush=True)
    sys.exit(0)
args = shlex.split(sys.argv[-1])
assert args == json.loads((tools / "approved").read_text())
os.execv(args[0], args)
"""
    (tools / "ssh").write_text(stub.replace("@PYTHON@", os.path.realpath(sys.executable)))
    (tools / "ssh").chmod(0o755)

    def probe(*args, code=0):
        p = subprocess.run([HELPER, "probe", *map(str, args)], capture_output=True, text=True, timeout=30, stdin=subprocess.DEVNULL,
                           env={"HOME": str(base), "PATH": str(tools)}, check=False)
        assert p.returncode == code, p
        return p

    remote = shlex.join(approved)
    out = probe("--ssh", "studio", "--remote-cmd", remote, "--index", root, "--fetch-thumbs", 3, "--out", base / "thumbs").stdout
    assert "photos=8 " in out and "thumbnail=3 " in out and "total_payload_bytes=" in out and "thumbnail=4" not in out, out
    assert (base / "args").read_text().splitlines() == ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-T", "--", "studio", remote]
    names = sorted(f.name for f in (base / "thumbs").iterdir())
    assert names == ["thumbnail-0000.jpg", "thumbnail-0001.jpg", "thumbnail-0002.jpg"]
    assert all(max(Image.open(base / "thumbs" / n).size) == 384 for n in names)
    cache = base / "client cache"
    args = ("--ssh", "studio", "--remote-cmd", remote, "--index", root, "--fetch-thumbs", 3, "--cache-dir", cache)
    first = probe(*args).stdout
    assert first.count("cache_hit=false") == 3
    assert first.count("cache_hit=true wire_bytes=0") == 3, first
    again = probe(*args).stdout
    assert again.count("wire_received_bytes=0 wire_sent_bytes=0") == 3, again
    assert "total_payload_bytes=0" in again
    assert len(list((cache / "jpeg-v4").glob("*.jpg"))) == 3
    output = base / "thumbs" / "thumbnail-0000.jpg"
    output.unlink()
    output.symlink_to(base / "nowhere")
    probe(*args, "--out", output.parent, code=1)
    assert not (base / "nowhere").exists()
    (base / "args").unlink()
    for host in ["-oProxyCommand=x", "a b", "a\nb"]:
        assert "Invalid SSH host" in probe("--ssh", host, code=1).stderr
    assert "requires --ssh" in probe(code=1).stderr
    assert not (base / "args").exists(), "a refused host reached ssh"
    assert "ended the connection" in probe("--ssh", "studio", "--remote-cmd", "exit 3", code=1).stderr
    assert "banner" in probe("--ssh", "studio", "--remote-cmd", "echo Welcome to this computer; cat", code=1).stderr


def desktop_client(base):
    desktop(base, HELPER, photos_in, tree, jpeg)


def main():
    groups = [protocol, indexing, sidecar_decisions, previews, damaged, confinement, resume_scan, flow, one_owner, probing, desktop_client]
    failed = 0
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        jobs = {}
        for g in groups:
            (WORK / g.__name__).mkdir()
            jobs[pool.submit(g, WORK / g.__name__)] = g.__name__
        for job in concurrent.futures.as_completed(jobs):
            e = job.exception()
            print(f"{'FAIL' if e else 'ok  '} {jobs[job]}", flush=True)
            if e:
                failed += 1
                traceback.print_exception(e)
    if failed:
        print(f"{failed} of {len(groups)} groups failed; kept {WORK}")
        return 1
    shutil.rmtree(WORK)
    print(f"all {len(groups)} groups passed")
    return 0


sys.exit(main())
