# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow", "numpy", "tifffile", "imagecodecs", "pillow-jxl-plugin"]
# ///
"""End-to-end checks of shadowroom-engine on synthetic photos in a temporary folder.

uv run --script tests/test_engine.py /path/to/shadowroom-engine
"""

import concurrent.futures as pool
import fcntl
import hashlib
import io
import json
import os
import pathlib
import shutil
import signal
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import traceback
from unittest import SkipTest

import numpy as np
import pillow_jxl  # noqa: F401
import tifffile
from PIL import Image, ImageCms, ImageDraw, ImageFilter
from PIL.TiffImagePlugin import IFDRational as R

ENGINE = os.path.abspath(sys.argv[1])
ROOT = pathlib.Path(tempfile.mkdtemp(prefix="shadowroom-engine-test-", dir=os.environ.get("TMPDIR")))
PHOTOS = ROOT / "my photos"
ENV = {"PATH": os.environ["PATH"], "HOME": str(ROOT / "home"), "XDG_DATA_HOME": str(ROOT / "data"),
       "SHADOWROOM_STATE_DIR": str(ROOT / "state")}


RAWS = pathlib.Path(os.environ["SHADOWROOM_RAW_SAMPLES"]) if os.environ.get("SHADOWROOM_RAW_SAMPLES") else None


def run(*args, ok=True, env=None):
    p = subprocess.run([ENGINE, *map(str, args)], cwd=ROOT, check=False, capture_output=True, env=env or ENV, timeout=60)
    if ok is not None:
        assert (p.returncode == 0) == ok, (args, p.returncode, p.stdout[-400:], p.stderr[-800:])
    p.out = p.stdout.decode()
    p.err = p.stderr.decode(errors="replace")
    p.lines = p.out.splitlines()
    return p


def picture(w, h, seed=0):
    y, x = np.mgrid[0:h, 0:w]
    a = np.stack([x * 255 // w, y * 255 // h, np.full_like(x, seed * 40 % 256)], -1).astype("uint8")
    im = Image.fromarray(a)
    ImageDraw.Draw(im).rectangle([0, 0, w // 4, h // 4], fill=(255, 0, 0))
    return im


def exif(turn, model="X100V"):
    e = Image.Exif()
    e[0x112], e[0x10F], e[0x110] = turn, "FUJIFILM", model
    i = e.get_ifd(0x8769)
    i.update({0x9003: "2026:10:02 14:30:05", 0x8827: 400, 0x829A: R(1, 250), 0x829D: R(28, 10), 0x920A: R(23, 1), 0xA434: "XF 23mm"})
    return e


def jpeg(im, **k):
    b = io.BytesIO()
    im.save(b, "JPEG", **k)
    return b.getvalue()


def fixtures():
    deep = PHOTOS / "sub dir" / "deep"
    deep.mkdir(parents=True)
    (PHOTOS / ".hidden").mkdir()
    picture(4000, 3000).save(PHOTOS / "a one.jpg", quality=90, exif=exif(1))
    shutil.copy(PHOTOS / "a one.jpg", PHOTOS / "copy.jpg")
    # The same upright picture, stored in each of the eight orientations.
    up = picture(600, 400)
    T = Image.Transpose
    undo = {1: None, 2: T.FLIP_LEFT_RIGHT, 3: T.ROTATE_180, 4: T.FLIP_TOP_BOTTOM, 5: T.TRANSPOSE, 6: T.ROTATE_90, 7: T.TRANSVERSE, 8: T.ROTATE_270}
    for o, t in undo.items():
        (up.transpose(t) if t is not None else up).save(PHOTOS / "sub dir" / f"o{o}.jpg", quality=95, exif=exif(o))
    picture(1200, 800, 2).save(deep / "prog.JPG", progressive=True)
    picture(1200, 800, 2).convert("CMYK").save(deep / "cmyk.jpg")
    for name in ("p.png", "w.webp", "b.bmp", "j.jxl"):
        picture(700, 500, 1).save(PHOTOS / name)
    picture(700, 500, 1).save(PHOTOS / "av1.heic", "AVIF")
    picture(900, 600).save(PHOTOS / "t.tif")
    picture(900, 600).save(PHOTOS / "lzw.tif", compression="tiff_lzw")
    picture(900, 600).save(PHOTOS / "zip.tif", compression="tiff_adobe_deflate")
    tifffile.imwrite(PHOTOS / "t16.tif", np.asarray(picture(300, 200)).astype("uint16") * 257, photometric="rgb")
    noise = np.random.default_rng(1).bytes(300_000)
    raw = exif(6, "ILCE-7M4").tobytes()[6:] + noise + jpeg(picture(160, 120)) + noise[:999] + jpeg(picture(1600, 1200)) + noise
    (PHOTOS / "raw1.ARW").write_bytes(raw)
    (PHOTOS / "raw1.xmp").write_text('<x xmp:Rating="3" xmp:Label="Blue"/>')
    small = jpeg(picture(160, 120))
    (PHOTOS / "émoji 📷 % ' \".jpg").write_bytes(small)
    (PHOTOS / "tab\tname.jpg").write_bytes(small)
    (pathlib.Path(os.fsdecode(os.fsencode(PHOTOS) + b"/bad\xff.jpg"))).write_bytes(small)
    (PHOTOS / ".hidden" / "h.jpg").write_bytes(small)
    (PHOTOS / "broken.jpg").write_bytes(b"\xff\xd8\xff\xe0junk")
    (PHOTOS / "cut.jpg").write_bytes((PHOTOS / "a one.jpg").read_bytes()[:60000])
    (PHOTOS / "empty.png").touch()
    (PHOTOS / "notes.txt").write_text("x")
    (PHOTOS / "clip.mp4").write_bytes(noise)
    (PHOTOS / "link.jpg").symlink_to(PHOTOS / "p.png")


def digest(folder):
    out = {}
    for base, _, names in os.walk(os.fsencode(folder)):
        for n in names:
            p = os.path.join(base, n)
            s = os.lstat(p)
            with open(p, "rb") as stream:
                out[p] = (hashlib.file_digest(stream, "sha256").hexdigest(), s.st_mtime_ns, s.st_mode)
    return out


def decisions(folder=PHOTOS):
    rows = (line.split("\t") for line in run("list", "--labels", folder).lines)
    return {p: (int(r), int(f), label) for r, f, label, p in rows}


def test_list():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "list state")}
    p = run("list", PHOTOS, env=env)
    paths = [line.split("\t")[2] for line in p.lines]
    assert all(line.startswith("0\t0\t/") for line in p.lines)
    assert str(PHOTOS / "sub dir/deep/prog.JPG") in paths and str(PHOTOS / "émoji 📷 % ' \".jpg") in paths
    assert not any(x in q for q in paths for x in ("hidden", "link.jpg", "notes", "tab", "bad", ".xmp"))
    assert str(PHOTOS / "clip.mp4") in paths
    assert p.err.count("Warning") == 2
    # A relative folder and a link to it give the same absolute paths.
    link = ROOT / "link"
    link.symlink_to(PHOTOS)
    assert run("list", link, env=env).lines == p.lines
    for bad in ([], [ROOT / "missing"], [PHOTOS / "p.png"], [""], [PHOTOS, "x"]):
        assert run("list", *bad, ok=False).err


def test_control_characters_in_roots():
    root, env = workspace("unprintable roots")
    folder = root / "tab\tin folder"
    alias = root / "alias"
    folder.mkdir()
    alias.symlink_to(folder)
    picture(64, 48).save(folder / "photo.jpg")
    for source in (folder, alias):
        for command in ("list", "index", "browse", "cameras", "duplicates", "trash-list"):
            result = run(command, source, env=env, ok=False)
            assert not result.lines and "control character" in result.err
    source = root / "source"
    source.mkdir()
    picture(64, 48).save(source / "image.jpg")
    run("import", source, alias / "copy", env=env, ok=False)
    assert not (folder / "copy").exists()
    invalid = root / "state\nstore"
    run("set", source / "image.jpg", 5, 1, env={**env, "SHADOWROOM_STATE_DIR": str(invalid)}, ok=False)
    assert not invalid.exists()


def test_decisions():
    a, b = str(PHOTOS / "a one.jpg"), str(PHOTOS / "p.png")
    run("set", a, 4, 1)
    run("label", a, "Red")
    run("set", b, 0, -1)
    assert decisions()[a] == (4, 1, "red") and decisions()[b] == (0, -1, "none")
    for bad in ((a, 6, 0), (a, -1, 0), (a, 1, 2), (a, "x", 0), (a, 1), (ROOT / "no.jpg", 1, 0), (PHOTOS / "notes.txt", 1, 0), (PHOTOS, 1, 0)):
        run("set", *bad, ok=False)
    run("label", a, "pink", ok=False)
    assert decisions()[a] == (4, 1, "red")
    assert run("undo").lines == [f"0\t0\tnone\t{b}"]
    assert run("undo").lines == [f"4\t1\tnone\t{a}"]
    assert run("redo").lines == [f"4\t1\tred\t{a}"]
    run("set", a, 5, 1)
    run("redo", ok=False)
    assert decisions()[a] == (5, 1, "red") and decisions()[b] == (0, 0, "none")
    # Similar folder names must not share decisions.
    other = ROOT / "my photos 2"
    other.mkdir()
    shutil.copy(b, other / "p.png")
    run("set", other / "p.png", 1, 0)
    assert decisions(other) == {str(other / "p.png"): (1, 0, "none")}
    assert not any(" 2/" in p for p in decisions())
    assert oct((ROOT / "state").stat().st_mode & 0o777) == "0o700"


def test_concurrent_first_use():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "fresh" / "state")}
    files = sorted(PHOTOS.glob("sub dir/*.jpg")) * 5
    with pool.ThreadPoolExecutor(8) as ex:
        list(ex.map(lambda i: run("set", files[i], i % 6, 1, env=env), range(len(files))))
    assert sum("\t1\t" in x for x in run("list", PHOTOS, env=env).lines) == 8


def test_killed_writer():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "killed")}
    f = PHOTOS / "p.png"
    acknowledged = 0
    for i in range(40):
        p = subprocess.Popen([ENGINE, "set", f, str(i % 5 + 1), "0"], env=env)
        time.sleep(i * 0.0004)
        p.send_signal(signal.SIGKILL)
        if p.wait() == 0:
            acknowledged = i % 5 + 1
        got = next(x for x in run("list", PHOTOS, env=env).lines if x.endswith("/p.png")).split("\t")[0]
        assert p.returncode != 0 or int(got) == acknowledged
    db = sqlite3.connect(ROOT / "killed" / "decisions.sqlite3")
    assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
    db.close()


def shown(name, edge=300, ok=True):
    out = ROOT / "previews" / f"{hashlib.md5(name.encode()).hexdigest()}-{edge}.png"
    out.parent.mkdir(exist_ok=True)
    p = run("preview", PHOTOS / name, out, edge, ok=ok)
    if not ok:
        assert p.err and not out.exists()
        return None
    im = Image.open(out)
    im.load()
    return im.convert("RGB")


def near(im, want, limit=6.0):
    want = want.convert("RGB").resize(im.size, Image.Resampling.LANCZOS)
    diff = np.abs(np.asarray(im).astype(int) - np.asarray(want).astype(int)).mean()
    assert diff < limit, diff


def test_previews():
    for o in range(1, 9):
        im = shown(f"sub dir/o{o}.jpg")
        assert im.size == (300, 200), (o, im.size)
        near(im, picture(600, 400))
    for name, w, h, seed in (("p.png", 700, 500, 1), ("w.webp", 700, 500, 1), ("b.bmp", 700, 500, 1), ("j.jxl", 700, 500, 1),
                             ("av1.heic", 700, 500, 1), ("t.tif", 900, 600, 0), ("lzw.tif", 900, 600, 0), ("zip.tif", 900, 600, 0),
                             ("t16.tif", 300, 200, 0), ("a one.jpg", 4000, 3000, 0), ("sub dir/deep/prog.JPG", 1200, 800, 2)):
        im = shown(name)
        assert max(im.size) == 300 and im.size[1] == round(300 * h / w), (name, im.size)
        near(im, picture(w, h, seed))
    shown("sub dir/deep/cmyk.jpg")
    # RAW: the embedded preview, turned as the camera data says, at two sizes.
    near(shown("raw1.ARW"), picture(1600, 1200).transpose(Image.Transpose.ROTATE_270))
    assert shown("raw1.ARW", 2000).size == (1200, 1600)
    assert shown("raw1.ARW", 100).size == (75, 100)
    assert shown("p.png", 5000).size == (700, 500)
    assert shown("p.png", 1).size == (1, 1)
    for bad in ("broken.jpg", "cut.jpg", "empty.png", "clip.mp4", "notes.txt", "missing.jpg"):
        shown(bad, ok=False)
    taken = ROOT / "previews" / "taken.png"
    taken.write_text("mine")
    run("preview", PHOTOS / "p.png", taken, 100, ok=False)
    assert taken.read_text() == "mine"


def test_jpeg_sampling_and_progressive_scans():
    # Odd edges exercise the last chroma block. Keep the same files across
    # decoder changes, including uncommon sampling factors and restart markers.
    cases = pathlib.Path(__file__).resolve().parent / "jpeg"
    names = {"411", "420", "420-progressive", "420-restart", "422", "440", "444", "gray-progressive"}
    assert {p.stem for p in cases.glob("*.jpg")} == names
    root, env = workspace("JPEG sampling")
    before = digest(cases)
    for name in sorted(names):
        src, out = cases / (name + ".jpg"), root / (name + ".png")
        run("preview", src, out, 8000, env=env)
        with Image.open(src) as reference, Image.open(out) as actual:
            assert actual.size == reference.size == (139, 93), name
            assert actual.convert("RGB").tobytes() == reference.convert("RGB").tobytes(), name
    assert digest(cases) == before


def test_heif_and_jxl_rows():
    root, env = workspace("odd stills")
    # The native decoder can pad every scanline. A gradient and a distinct
    # last row expose both shifted channels and accidentally copied padding.
    expected = picture(301, 179, 3)
    ImageDraw.Draw(expected).line((0, 178, 300, 178), fill=(40, 30, 230))
    for ext, codec in (("heic", "AVIF"), ("jxl", "JXL")):
        source, out = root / f"source.{ext}", root / f"{ext}.png"
        expected.save(source, codec, quality=95)
        before = source.read_bytes()
        run("preview", source, out, 500, env=env)
        with Image.open(out) as preview:
            assert preview.size == expected.size
            near(preview.convert("RGB"), expected)
            assert preview.getpixel((150, 178))[2] > preview.getpixel((150, 80))[2]
        assert source.read_bytes() == before
        damaged, target = root / f"cut.{ext}", root / f"failed-{ext}.png"
        damaged.write_bytes(before[:len(before) // 3])
        result = run("preview", damaged, target, 500, env=env, ok=False)
        assert result.returncode > 0 and str(damaged) in result.err and not target.exists()
        # Both decoders must return straight RGBA, including the last row.
        transparent = expected.convert("RGBA")
        transparent.putalpha(expected.getchannel("G"))
        for pixels in (transparent, expected.convert("L")):
            source, out = root / f"{pixels.mode}.{ext}", root / f"{pixels.mode}-{ext}.png"
            settings = {"lossless": True, "num_threads": 1} if codec == "JXL" else {"quality": 100}
            pixels.save(source, codec, **settings)
            run("preview", source, out, 500, env=env)
            with Image.open(out) as preview:
                actual = np.asarray(preview.convert("RGBA")).astype(int)
            errors = np.abs(actual - np.asarray(pixels.convert("RGBA"))).mean((0, 1))
            assert errors[3] < 1 and errors[:3].mean() < 3, (ext, pixels.mode, errors)


def test_raw_preview_selection():
    root, env = workspace("camera previews")
    folder = root / "photos"
    folder.mkdir()
    raw = folder / "burst.NEF"
    # The RAW knows the orientation. Its embedded JPEG supplies the missing
    # camera name, but its own orientation must not replace the RAW's.
    outer = Image.Exif()
    outer[0x112] = 6
    image = picture(640, 400, 3)
    full = jpeg(image, progressive=True, quality=96, exif=exif(1, "Preview camera"))
    nested = jpeg(Image.new("RGB", (960, 640), "red"))
    app = b"\xff\xef" + struct.pack(">H", len(nested) + 2) + nested
    small = jpeg(Image.new("RGB", (160, 120), "blue"))
    broken = jpeg(Image.new("RGB", (1400, 900), "yellow"))
    scan = broken.index(b"\xff\xda")
    end = scan + 2 + int.from_bytes(broken[scan + 2:scan + 4], "big")
    empty = broken[:end] + b"\xff\xd9"
    raw.write_bytes(outer.tobytes()[6:] + broken[:-30] + empty + small + full[:2] + app + full[2:] + b"sensor bytes")
    before = digest(folder)
    info = dict(line.split("\t") for line in run("info", raw, env=env).lines)
    assert info["camera"] == "Preview camera" and info["orientation"] == "6", info
    assert (info["width"], info["height"], info["dimensions_source"]) == ("400", "640", "embedded"), info
    assert int(info["bytes"]) == raw.stat().st_size
    expected = image.transpose(Image.Transpose.ROTATE_270)
    for edge, size in ((128, (80, 128)), (16384, (400, 640))):
        out = root / f"preview-{edge}.png"
        run("preview", raw, out, edge, env=env)
        with Image.open(out) as shown:
            assert shown.size == size
            near(shown.convert("RGB"), expected)
    assert digest(folder) == before
    # If the container has no orientation of its own, use the selected JPEG.
    raw.write_bytes(b"Camera header" + jpeg(image, exif=exif(8)))
    run("preview", raw, root / "rotated.png", 16384, env=env)
    with Image.open(root / "rotated.png") as shown:
        assert shown.size == (400, 640)
        near(shown.convert("RGB"), image.transpose(Image.Transpose.ROTATE_90))
    # Orientation 1 is explicit, even when the outer camera name is absent.
    outer[0x112] = 1
    raw.write_bytes(outer.tobytes()[6:] + jpeg(image, exif=exif(6, "Preview camera")))
    info = dict(line.split("\t") for line in run("info", raw, env=env).lines)
    assert (info["orientation"], info["width"], info["height"]) == ("1", "640", "400"), info
    run("preview", raw, root / "upright.png", 16384, env=env)
    with Image.open(root / "upright.png") as shown:
        assert shown.size == image.size
        near(shown.convert("RGB"), image)


def test_raw_preview_ranges():
    root, env = workspace("RAW preview ranges")
    photo = picture(321, 179, 2)
    primary = jpeg(photo, quality=95, exif=exif(6))
    start = 146_000
    for name, order in (("fuji.raf", None), ("little.nef", "<"), ("big.NEF", ">")):
        head = bytearray(start)
        if order is None:
            head[:16] = b"FUJIFILMCCD-RAW "
            struct.pack_into(">II", head, 84, start, len(primary))
        else:
            # The JPEG directory is beyond the first 64 KiB. The second
            # SubIFD follows the JPEG, outside the prefix read for the hint.
            head[:2] = b"II" if order == "<" else b"MM"
            struct.pack_into(order + "HIH", head, 2, 42, 8, 1)
            struct.pack_into(order + "HHII", head, 10, 330, 4, 2, 32)
            struct.pack_into(order + "II", head, 32, 91_680, start + len(primary))
            struct.pack_into(order + "H", head, 91_680, 3)
            struct.pack_into(order + "HHIH", head, 91_682, 259, 3, 1, 6)
            struct.pack_into(order + "HHII", head, 91_694, 513, 4, 1, start)
            struct.pack_into(order + "HHII", head, 91_706, 514, 4, 1, len(primary))
        # A bounded blind scan would exhaust its candidate count here.
        head[4096:4352] = b"\xff\xd8\xff\xd9" * 64
        source = root / name
        original = head + primary + bytes(512)
        source.write_bytes(original)
        out = root / f"{name}.png"
        run("preview", source, out, 8000, env=env)
        with Image.open(out) as shown:
            assert shown.size == (179, 321)
            near(shown.convert("RGB"), photo.transpose(Image.Transpose.ROTATE_270))
        assert source.read_bytes() == original

    # An invalid offset, a truncated range and a bogus size all fall back
    # to scanning. None of them can make the engine read past EOF.
    invalid = ((start - 10, len(primary)), (start, len(primary) - 2),
               (start, 0xFFFFFFFF), (0xFFFFFFFF, len(primary)))
    for i, pair in enumerate(invalid):
        head = bytearray(start)
        head[:16] = b"FUJIFILMCCD-RAW "
        struct.pack_into(">II", head, 84, *pair)
        source, out = root / f"bad{i}.raf", root / f"bad{i}.png"
        source.write_bytes(head + primary)
        run("preview", source, out, 8000, env=env)
        assert out.read_bytes() == (root / "fuji.raf.png").read_bytes()


def test_raw_zoom_and_cached_pixels():
    root, env = workspace("zoom cache")
    folder = root / "photos"
    folder.mkdir()
    raw, jpg, heif = folder / "Shot.NEF", folder / "sHOT.jpg", folder / "shot.HEIC"
    raw.write_bytes(b"camera" + jpeg(Image.new("RGB", (360, 240), "green")))
    Image.new("RGB", (510, 340), "yellow").save(heif, "AVIF", quality=95)
    reds = jpeg(Image.new("RGB", (450, 300), "red"))
    blues = jpeg(Image.new("RGB", (450, 300), "blue"))
    length = max(len(reds), len(blues))
    jpg.write_bytes(reds.ljust(length, b"\0"))

    def cached():
        lines = run("thumbs", folder, root / "cache", 120, env=env).lines
        mapping = {pathlib.Path(photo): pathlib.Path(png)
                   for png, photo in (row.split("\t") for row in lines)}
        assert list(mapping) == sorted(folder.iterdir())
        assert mapping[raw] == mapping[jpg if jpg.exists() else heif]
        return mapping[raw]

    run("preview", raw, root / "full.png", 8000, env=env)
    with Image.open(root / "full.png") as shown:
        assert shown.size == (450, 300) and shown.getpixel((20, 20))[0] > 240
    first = cached()
    assert len(list((root / "cache").glob("*.png"))) == 2
    stamp = first.stat()
    assert cached() == first and first.stat().st_mtime_ns == stamp.st_mtime_ns
    with Image.open(first) as shown:
        assert shown.size == (120, 80) and shown.getpixel((20, 20))[0] > 240
    # Pixel changes with identical size and mtime still invalidate the RAW.
    original = jpg.stat()
    replacement = root / "replaced.jpg"
    replacement.write_bytes(blues.ljust(length, b"\0"))
    os.utime(replacement, ns=(original.st_atime_ns, original.st_mtime_ns))
    replacement.replace(jpg)
    second = cached()
    assert second != first
    with Image.open(second) as shown:
        assert shown.getpixel((20, 20))[2] > 240
    jpg.unlink()
    assert cached() != second
    run("preview", raw, root / "heif.png", 8000, env=env)
    with Image.open(root / "heif.png") as shown:
        assert shown.size == (510, 340)
    heif.write_bytes(b"damaged companion")
    partial = run("thumbs", folder, root / "cache", 120, env=env, ok=False)
    assert len(partial.lines) == 1 and partial.lines[0].endswith("\t" + str(raw))
    assert str(heif) in partial.err
    with Image.open(partial.lines[0].split("\t")[0]) as fallback:
        assert fallback.getpixel((20, 20))[1] > 100
    run("preview", raw, root / "embedded.png", 8000, env=env)
    with Image.open(root / "embedded.png") as shown:
        assert shown.size == (360, 240)


def test_color():
    # Display P3 with the usual curve, as phones write it, against Little CMS.
    def tag(kind, body):
        return kind + b"\0" * 4 + body
    s15 = lambda *v: b"".join(struct.pack(">i", round(x * 65536)) for x in v)
    tags = {b"rXYZ": tag(b"XYZ ", s15(0.51512, 0.2412, -0.00105)), b"gXYZ": tag(b"XYZ ", s15(0.29198, 0.69225, 0.04189)),
            b"bXYZ": tag(b"XYZ ", s15(0.1571, 0.06657, 0.78407)), b"wtpt": tag(b"XYZ ", s15(0.9642, 1, 0.82491))}
    curve = tag(b"para", b"\0\3\0\0" + s15(2.4, 1 / 1.055, 0.055 / 1.055, 1 / 12.92, 0.04045))
    tags.update({k: curve for k in (b"rTRC", b"gTRC", b"bTRC")})
    table, body, at = struct.pack(">I", len(tags)), b"", 132 + 12 * len(tags)
    for k, v in tags.items():
        table += k + struct.pack(">II", at + len(body), len(v))
        body += v
    size = at + len(body)
    head = struct.pack(">I4sI4s4s4s", size, b"\0" * 4, 0x04000000, b"mntr", b"RGB ", b"XYZ ").ljust(36, b"\0") + b"acsp"
    icc = head.ljust(68, b"\0") + s15(0.9642, 1, 0.82491)
    icc = icc.ljust(128, b"\0") + table + body
    im = picture(200, 120, 3)
    p3 = ImageCms.ImageCmsProfile(io.BytesIO(icc))
    want = ImageCms.profileToProfile(im, p3, ImageCms.createProfile("sRGB"), renderingIntent=1)
    folder = ROOT / "color"
    folder.mkdir()
    for name in ("a.png", "a.jpg", "a.webp", "a.tif", "embedded.nef"):
        if name == "embedded.nef":
            (folder / name).write_bytes(b"RAW" + (folder / "a.jpg").read_bytes())
        else:
            im.save(folder / name, icc_profile=icc, **({"lossless": True} if name == "a.webp" else {"quality": 100, "subsampling": 0} if name == "a.jpg" else {}))
        run("preview", folder / name, folder / f"{name}.png", 200)
        got = np.asarray(Image.open(folder / f"{name}.png").convert("RGB")).astype(int)
        assert np.abs(got - np.asarray(want)).mean() < 1.0, (name, np.abs(got - np.asarray(want)).mean())


def test_info():
    got = dict(x.split("\t") for x in run("info", PHOTOS / "a one.jpg").lines)
    assert got["width"] == "4000" and got["height"] == "3000" and got["camera"] == "X100V" and got["iso"] == "400"
    assert got["aperture"] == "f/2.8" and got["focal"] == "23 mm" and got["taken"] == "2026-10-02 14:30:05" and got["lens"] == "XF 23mm"
    assert "250" in got["shutter"], got
    assert dict(x.split("\t") for x in run("info", PHOTOS / "raw1.ARW").lines)["camera"] == "ILCE-7M4"
    got = dict(x.split("\t") for x in run("info", PHOTOS / "av1.heic").lines)
    assert (got["width"], got["height"]) == ("700", "500"), got
    got = dict(x.split("\t") for x in run("info", PHOTOS / "sub dir/o6.jpg").lines)
    assert (got["width"], got["height"]) == ("600", "400")


def test_odd_camera_data():
    # Shorts instead of fractions, and the signature of Olympus RAW files.
    folder = ROOT / "odd"
    folder.mkdir()
    e = exif(8, "E-M1")
    e.get_ifd(0x8769).update({0x829A: (1, 250), 0x829D: (28, 10)})
    picture(600, 400).save(folder / "a.jpg", exif=e)
    block = exif(6, "E-M1").tobytes()[6:]
    (folder / "b.orf").write_bytes(block[:2] + b"OR" + block[4:] + jpeg(picture(800, 600)))
    for name, size in (("a.jpg", ("400", "600")), ("b.orf", ("600", "800"))):
        got = dict(x.split("\t") for x in run("info", folder / name).lines)
        assert (got["width"], got["height"]) == size and got["camera"] == "E-M1" and got["shutter"] == "1/250 s" and got["iso"] == "400", got
    # Damaged camera data must not stop a preview.
    rng = np.random.default_rng(7)
    good = (PHOTOS / "sub dir/o6.jpg").read_bytes()
    for i in range(60):
        bad = bytearray(good)
        for at in rng.integers(20, 240, 6):
            bad[at] = rng.integers(0, 256)
        (folder / "c.jpg").write_bytes(bad)
        (folder / "c.nef").write_bytes(bad[30:])
        for args in (("info", folder / "c.jpg"), ("info", folder / "c.nef"), ("preview", folder / "c.jpg", folder / f"{i}.png", 50)):
            assert run(*args, ok=None).returncode in (0, 1)


def test_library():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "library state")}
    got = dict(x.split("\t") for x in run("index", PHOTOS, env=env).lines)
    n = int(got["found"])
    assert got["indexed"] == str(n) and got["failed"] == "0" and got["synced"] == "1", got
    got = dict(x.split("\t") for x in run("index", PHOTOS, env=env).lines)
    assert got["unchanged"] == str(n) and got["indexed"] == "0" and got["synced"] == "0", got
    rows = [x.split("\t") for x in run("browse", PHOTOS, "--stars", 3, env=env).lines]
    assert [r[:3] + r[4:6] for r in rows] == [["3", "0", "blue", "ILCE-7M4", "1200x1600"]], rows
    assert len(run("browse", PHOTOS, "--text", "x100v", env=env).lines) == 11
    assert run("browse", PHOTOS, "--filter", "picks", env=env).lines == []
    run("browse", PHOTOS, "--filter", "x", env=env, ok=False)
    # Deleted files leave the index; decisions made before stay.
    folder = ROOT / "shrinking"
    shutil.copytree(PHOTOS / "sub dir", folder)
    run("index", folder, env=env)
    (folder / "o1.jpg").unlink()
    assert "removed\t1" in run("index", folder, env=env).lines


def test_index_external_renames():
    root, env = workspace("external renames")
    card = root / "source"
    card.mkdir()
    photo = card / "a.jpg"
    picture(90, 55).save(photo, exif=exif(1))
    library = root / "library"
    [imported] = run("import", card, library, env=env).lines
    old = pathlib.Path(imported)
    run("index", library, env=env)
    run("mark", 5, 1, "green", old, env=env)
    run("app-trash", old, env=env)
    moved = library / "🎞 external" / "new name.jpg"
    moved.parent.mkdir()
    old.rename(moved)
    counters = dict(row.split("\t") for row in run("index", library, env=env).lines)
    assert counters["relinked"] == "1" and counters["removed"] == "0", counters
    assert run("trash-list", library, env=env).lines == [f"5\t1\tgreen\t{moved}"]
    assert run("history", env=env).lines[0].endswith("\t" + str(moved))
    assert not run("import", card, library, env=env).lines
    run("undo", env=env)
    assert run("list", "--labels", library, env=env).lines == [f"5\t1\tgreen\t{moved}"]
    run("undo", env=env)
    assert run("list", "--labels", library, env=env).lines == [f"0\t0\tnone\t{moved}"]
    run("redo", env=env)
    # A temporarily empty drive hides its entries without discarding them.
    parked = root / "parked.jpg"
    moved.rename(parked)
    assert "removed\t0" in run("index", library, env=env).lines
    assert run("browse", library, env=env).lines == []
    parked.rename(moved)
    assert len(run("browse", library, "--filter", "picks", env=env).lines) == 1

    # Same size and mtime on a different inode cannot steal the old decision.
    other = library / "similar.jpg"
    shutil.copy2(moved, other)
    moved.unlink()
    assert "relinked\t0" in run("index", library, env=env).lines
    assert run("list", "--labels", library, env=env).lines == [f"0\t0\tnone\t{other}"]
    # Nor can an ambiguous pair of hard links transfer either decision.
    twin = library / "twin.jpg"
    os.link(other, twin)
    run("mark", 2, 0, "blue", other, env=env)
    run("mark", 1, 0, "red", twin, env=env)
    run("index", library, env=env)
    moved_again = library / "again.jpg"
    other.rename(moved_again)
    twin.unlink()
    assert "relinked\t0" in run("index", library, env=env).lines
    assert run("list", "--labels", library, env=env).lines == [f"0\t0\tnone\t{moved_again}"]


def test_thumbs():
    cache = ROOT / "thumbs"
    first = run("thumbs", PHOTOS / "sub dir", cache, 128)
    assert len(first.lines) == 10
    for line in first.lines:
        png, source = line.split("\t")
        assert max(Image.open(png).size) == 128 and source.startswith(str(PHOTOS))
    stamps = {p: p.stat().st_mtime_ns for p in cache.iterdir()}
    assert run("thumbs", PHOTOS / "sub dir", cache, 128).lines == first.lines
    assert stamps == {p: p.stat().st_mtime_ns for p in cache.iterdir()}
    # Damaged photos are reported, and the rest still arrive.
    p = run("thumbs", PHOTOS, cache, 64, ok=False)
    assert p.err.count("cut.jpg") == 1 and len(p.lines) == len(decisions()) - 4


def test_export():
    out = ROOT / "ex port" / "new"
    p = run("export", out, PHOTOS / "raw1.ARW", PHOTOS / "p.png", PHOTOS / "p.png")
    assert p.lines == [str(out / x) for x in ("raw1.ARW", "raw1.xmp", "p.png")]
    for x in p.lines:
        assert pathlib.Path(x).read_bytes() == (PHOTOS / pathlib.Path(x).name).read_bytes()
        assert os.stat(x).st_mtime_ns == (PHOTOS / pathlib.Path(x).name).stat().st_mtime_ns
    report = json.loads((out / "shadowroom-selection-manifest.json").read_text())
    assert [r["status"] for r in report] == ["verified"] * 3
    (out / "raw1.ARW").unlink()
    (out / "raw1.xmp").write_text("mine")
    p = run("export", out, PHOTOS / "raw1.ARW", PHOTOS / "b.bmp", ok=False)
    assert p.lines == [str(out / "b.bmp")] and "raw1.xmp: already exists" in p.err
    assert (out / "raw1.xmp").read_text() == "mine" and not (out / "raw1.ARW").exists()
    assert (out / "shadowroom-selection-manifest-1.json").exists()
    run("export", PHOTOS / "out", PHOTOS / "p.png", ok=False)
    run("export", "relative", PHOTOS / "p.png", ok=False)
    assert not (PHOTOS / "out").exists()


def test_file_list_input():
    root, env = workspace("file lists")
    source = root / "source"
    source.mkdir()
    dest, decisions = root / "deliver", root / "decisions"
    a, b = source / "first.jpg", source / "café 2.jpg"
    for seed, path in enumerate((a, b)):
        picture(250, 125, seed).save(path)
    sidecar = a.with_suffix(".xmp")
    sidecar.write_bytes(b"original edit")
    before = digest(source)
    payload = f"{a}\n{b}\n".encode()

    def invoke(command, data, success):
        cmd = [ENGINE, *command, "--files-stdin", "2"]
        result = subprocess.run(cmd, input=data, env=env, capture_output=True, timeout=40)
        assert (result.returncode == 0) == success, (cmd, result.stdout, result.stderr)
        return result.stdout.decode().splitlines()

    export = ["export", "--pairs", dest]
    xmp = ["xmp", decisions]
    for cmd in (export, xmp, ["mark-imported"], ["unmark-imported"]):
        for data in (b"", payload[:-1], payload * 2, f"{a}\n{a}\n".encode(),
                     f"{a}\n{root}/missing.jpg\n".encode()):
            invoke(cmd, data, False)
    assert not dest.exists() and not decisions.exists()
    assert not pathlib.Path(env["SHADOWROOM_STATE_DIR"]).exists()
    assert set(invoke(export, payload, True)) == {str(dest / f.name) for f in (a, b, sidecar)}
    for f in (a, b, sidecar):
        assert f.read_bytes() == (dest / f.name).read_bytes()
    invoke(xmp, payload, True)
    assert len(list(decisions.rglob("*.xmp"))) == 2
    invoke(["mark-imported"], payload, True)
    dry = ("import", source, root / "copy", "--dry-run")
    seen = run(*dry, env=env).lines
    assert len(seen) == 3 and all(line.startswith("SEEN\t") for line in seen), seen
    invoke(["unmark-imported"], payload, True)
    new = run(*dry, env=env).lines
    assert len(new) == 3 and all(line.startswith("NEW\t") for line in new), new
    assert digest(source) == before


def test_export_pairs():
    folder = ROOT / "pairs"
    folder.mkdir()
    for name in ("raw1.ARW", "raw1.xmp"):
        shutil.copy(PHOTOS / name, folder)
    shutil.copy(PHOTOS / "copy.jpg", folder / "RAW1.JPG")
    everything = ["RAW1.JPG", "raw1.ARW", "raw1.xmp"]
    for i, chosen in enumerate((["raw1.ARW"], ["RAW1.JPG"], ["raw1.ARW", "RAW1.JPG"])):
        out = ROOT / f"pairs out {i}"
        p = run("export", "--pairs", out, *(folder / c for c in chosen))
        assert sorted(pathlib.Path(x).name for x in p.lines) == everything, p.lines


def test_export_atomic_pair_and_roots():
    root, env = workspace("pair export")
    folder, destination = root / "photos", root / "output"
    write_pair(folder)
    raw = folder / "A.NEF"
    jpeg = folder / "a.JPG"
    explicit = folder / "a.JPG.xmp"
    explicit.write_bytes(b"companion XMP")
    before = digest(folder)
    destination.mkdir()
    for item in (jpeg, explicit):
        occupied = destination / item.name
        occupied.write_bytes(b"pre-existing")
        result = run("export", "--pairs", destination, raw, jpeg, env=env, ok=False)
        assert result.lines == [] and occupied.read_bytes() == b"pre-existing"
        assert {p for p in destination.iterdir() if p.suffix != ".json"} == {occupied}
        occupied.unlink()
    copied = run("export", "--pairs", destination, jpeg, raw, env=env).lines
    assert sorted(pathlib.Path(p).name for p in copied) == sorted(p.name for p in folder.iterdir())
    run("index", folder, env=env)
    link = root / "linked"
    link.symlink_to(folder, target_is_directory=True)
    for operation in ("export", "xmp"):
        run(operation, link / "nested", raw, env=env, ok=False)
        assert not (folder / "nested").exists()
        run(operation, folder / ".." / "out", raw, env=env, ok=False)
    assert digest(folder) == before


def test_groups():
    folder = ROOT / "groups"
    folder.mkdir()
    y, x = np.mgrid[0:200, 0:300]
    waves = [Image.fromarray((128 + 100 * np.sin(x / a + y / b)).astype("uint8")).convert("RGB") for a, b in ((20, 35), (9, 60))]
    for name, im, second in (("a", 0, 0), ("b", 0, 1), ("c", 1, 2), ("d", 0, 30), ("e", 0, 31)):
        e = exif(1)
        e.get_ifd(0x8769)[0x9003] = f"2026:10:02 14:30:{second:02}"
        waves[im].save(folder / f"{name}.jpg", exif=e, quality=80 + second % 10)

    def got(*args):
        out = {}
        for line in run("groups", folder, *args).lines:
            k, p = line.split("\t")
            out.setdefault(k, []).append(pathlib.Path(p).stem)
        return ["".join(v) for v in out.values()]

    assert got("time") == ["abc", "de"], got("time")
    assert got("burst") == ["ab", "de"], got("burst")
    assert got("time", 60000) == ["abcde"]
    assert "ab" in got("visual")[0]
    run("groups", folder, "nope", ok=False)
    assert run("groups", PHOTOS / "sub dir", "time").returncode == 0
    empty = ROOT / "empty"
    empty.mkdir()
    assert run("groups", empty, "burst").lines == run("list", empty).lines == []
    run("drives")


def test_group_cache_and_capture_domains():
    root, env = workspace("group cache")
    folder = root / "photos"
    folder.mkdir()
    raw, companion = folder / "A.NEF", folder / "a.jpg"
    raw.write_bytes(b"synthetic RAW")
    frame = picture(320, 180)
    frame.save(companion, exif=exif(1))
    # A RAW and its own JPEG are one shot, never a burst of two.
    assert not run("groups", folder, "time", env=env).lines
    assert len(run("groups", folder, "pairs", env=env).lines) == 2
    match = folder / "B.jpg"
    frame.save(match, exif=exif(1))
    first = run("groups", folder, "visual", env=env).lines
    assert {p.split("\t")[1] for p in first} == {str(raw), str(match)}, first
    db_path = pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3"
    with sqlite3.connect(db_path) as db:
        assert db.execute("SELECT count(*) FROM group_cache").fetchone() == (2,)
        db.execute("""CREATE TRIGGER no_decode BEFORE INSERT ON group_cache
                      BEGIN SELECT raise(ABORT, 'recomputed a cached hash'); END""")
    assert run("groups", folder, "burst", 3000, 20, env=env).lines == first
    with sqlite3.connect(db_path) as db:
        db.execute("DROP TRIGGER no_decode")
    # A replacement invalidates a RAW hash derived from its old companion.
    frame.transpose(Image.Transpose.FLIP_LEFT_RIGHT).save(companion, exif=exif(1))
    assert not run("groups", folder, "visual", 1500, 1, env=env).lines
    with sqlite3.connect(db_path) as db:
        assert db.execute("SELECT count(*) FROM group_cache").fetchone() == (3,)

    # Offsetless camera wall time must not group with an explicit UTC instant
    # that happens to have the same integer timestamp.
    zoned = exif(1)
    zoned.get_ifd(0x8769).update({0x9011: "+00:00", 0x9291: "127", 0xA431: "Serial-42"})
    frame.save(companion, exif=zoned)
    fields = dict(x.split("\t") for x in run("info", raw, env=env).lines)
    assert fields["offset"] == "+00:00" and fields["serial"] == "Serial-42" and fields["subsecond"] == "127"
    assert not run("groups", folder, "time", 3000, env=env).lines
    zoned.get_ifd(0x8769).update({0x9011: "+02:00", 0x9003: "2026:10:02 16:30:05"})
    frame.save(match, exif=zoned)
    assert len(run("groups", folder, "time", 3000, env=env).lines) == 2


def test_xmp():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "xmp state")}
    run("set", PHOTOS / "p.png", 4, -1, env=env)
    [path] = run("xmp", ROOT / "xmp", PHOTOS / "p.png", env=env).lines
    text = pathlib.Path(path).read_text()
    assert 'xmp:Rating="-1"' in text and 'PriorRating="4"' in text and 'Flag="reject"' in text
    # What it writes, it reads back.
    folder = ROOT / "roundtrip"
    folder.mkdir()
    shutil.copy(PHOTOS / "p.png", folder)
    shutil.copy(path, folder)
    run("index", folder, env=env)
    assert run("list", folder, env=env).lines == [f"4\t-1\t{folder / 'p.png'}"]


def test_import():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "import state")}
    library = ROOT / "library"
    args = ("import", PHOTOS, library, "--folder", "{YYYY}/{YYYY}-{MM}-{DD}{_job}", "--name", "{date}_{original}", "--job", "Trip")
    p = run(*args, env=env)
    day = library / "2026" / "2026-10-02_Trip"
    assert (day / "20261002_raw1.ARW").read_bytes() == (PHOTOS / "raw1.ARW").read_bytes()
    assert (day / "20261002_raw1.xmp").exists() and (day / "20261002_a one.jpg").exists()
    assert "0 failed" in p.err and len(p.lines) == len(set(p.lines))
    before = digest(library)
    with sqlite3.connect(pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3") as db:
        assert "imports_size" in {r[1] for r in db.execute("PRAGMA index_list(imports)")}
        db.execute("DROP INDEX imports_size")  # Simulate a store from an earlier version.
    again = run(*args, env=env)
    with sqlite3.connect(pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3") as db:
        assert "imports_size" in {r[1] for r in db.execute("PRAGMA index_list(imports)")}
    assert again.lines == [] and digest(library) == before, again.err
    flat = ROOT / "flat"
    (flat).mkdir()
    (flat / "p.png").write_text("mine")
    # Import history belongs to the selected library even with one shared state DB.
    run("import", PHOTOS, flat, env=env)
    assert not run("import", PHOTOS, flat, env=env).lines
    assert (flat / "p.png").read_text() == "mine" and (flat / "p-1.png").read_bytes() == (PHOTOS / "p.png").read_bytes()
    # An unrelated same-sized replacement must not suppress a new copy.
    fresh = flat / "p-1.png"
    fresh.write_bytes(bytes(fresh.stat().st_size))
    run("import", PHOTOS, flat, env=env)
    assert (flat / "p-2.png").read_bytes() == (PHOTOS / "p.png").read_bytes()
    assert not run("import", PHOTOS, flat, env=env).lines
    run("import", PHOTOS, PHOTOS / "lib", ok=False)
    run("import", PHOTOS / "sub dir", PHOTOS, ok=False)
    run("import", PHOTOS, ROOT / "esc", "--folder", "../{YYYY}", ok=False)
    run("import", PHOTOS, ROOT / "esc", "--folder", "{nope}", ok=False)
    assert not (PHOTOS / "lib").exists()


def test_duplicates():
    rows = [x.split("\t") for x in run("duplicates", PHOTOS).lines]
    assert [r[1].rsplit("/", 1)[1] for r in rows] == ["a one.jpg", "copy.jpg"] and rows[0][0] == rows[1][0]


def duplicate_action(env, folder, rows, action="--plan", guard=None, ok=True):
    command = [ENGINE, "duplicates", action, folder]
    if guard is not None:
        command.append(guard)
    payload = "".join(f"{sig}\t{keep}\t{copy}\n" for sig, keep, copy in rows)
    result = subprocess.run(command, input=payload, text=True, capture_output=True, env=env, timeout=60)
    assert result.returncode == (0 if ok else 1), (command, result.returncode, result.stderr[:600])
    if not ok:
        assert result.stderr
    return [line.split("\t") for line in result.stdout.splitlines()]


def test_duplicate_guard():
    root, env = workspace("verified duplicates")
    shoot, other = root / "trip", root / "trip 2"
    shoot.mkdir()
    other.mkdir()
    first, second = shoot / "A.NEF", shoot / "B.nef"
    for path in (first, second, other / "not in scope.NEF"):
        path.write_bytes(b"same original")
        path.with_suffix(".JPG").write_bytes(b"render")
        path.with_suffix(".xmp").write_bytes(b"edits")
    def review():
        result = run("duplicates", "--review", shoot, env=env)
        return {pathlib.Path(p): (group, sig) for group, sig, p in (line.split("\t") for line in result.lines)}
    # Matching RAW files with different paired JPEGs are distinct assets.
    first.with_suffix(".JPG").write_bytes(b"unique")
    assert not review()
    first.with_suffix(".JPG").write_bytes(b"render")
    first.with_suffix(".xmp").write_bytes(b"other")
    groups = review()
    assert set(groups) == {first, second}
    assert groups[first][0] == groups[second][0] and groups[first][1] != groups[second][1]
    untouched = digest(root / "trip")
    duplicate_action(env, shoot, [(groups[first][1], first, second)], ok=False)
    assert digest(shoot) == untouched
    first.with_suffix(".xmp").unlink()
    first.with_suffix(".xmp").symlink_to(second.with_suffix(".xmp"))
    linked = review()
    assert linked[first][0] == linked[second][0] and linked[first][1] == "0"
    duplicate_action(env, shoot, [(linked[second][1], second, first)], ok=False)
    assert first.with_suffix(".xmp").is_symlink()
    first.with_suffix(".xmp").unlink()
    first.with_suffix(".xmp").write_bytes(b"edits")
    groups = review()
    assert groups[first] == groups[second]
    token = groups[first][1]
    rows = [(token, first, second)]
    duplicate_action(env, shoot, [(token, first, first)], ok=False)
    duplicate_action(env, shoot, [(token, other / "not in scope.NEF", second)], ok=False)
    duplicate_action(env, shoot, [*rows, (token, second, first)], ok=False)
    duplicate_action(env, shoot, rows, "--delete", "never", ok=False)
    plan = duplicate_action(env, shoot, rows)
    assert plan[0][0] == "guard" and len(plan[0][1]) == 64
    assert {k: pathlib.Path(v).name for k, v in plan[1:]} == {
        "keep": "A.NEF", "media": "B.nef", "pair": "B.JPG", "sidecar": "B.xmp"}
    # Replacing the keeper with identical bytes still invalidates the review.
    fresh = root / "replacement"
    shutil.copy2(first, fresh)
    fresh.replace(first)
    untouched = digest(shoot)
    duplicate_action(env, shoot, rows, "--trash", plan[0][1], ok=False)
    assert digest(shoot) == untouched and not (root / "data/Trash/files").exists()
    guard = duplicate_action(env, shoot, rows)[0][1]
    run("mark", 5, 1, "green", second, env=env)
    duplicate_action(env, shoot, rows, "--trash", guard, ok=False)
    assert digest(shoot) == untouched
    run("undo", env=env)
    guard = duplicate_action(env, shoot, rows)[0][1]
    duplicate_action(env, shoot, rows, "--app-trash", guard)
    assert not review() and digest(shoot) == untouched
    run("undo", env=env)
    assert review() == groups
    guard = duplicate_action(env, shoot, rows)[0][1]
    second.with_suffix(".xmp").write_bytes(b"fresh edit")
    duplicate_action(env, shoot, rows, "--trash", guard, ok=False)
    assert second.exists() and second.with_suffix(".xmp").read_bytes() == b"fresh edit"
    second.with_suffix(".xmp").write_bytes(b"edits")
    guard = duplicate_action(env, shoot, rows)[0][1]
    duplicate_action(env, shoot, rows, "--trash", guard)
    assert {p.name for p in shoot.iterdir()} == {"A.NEF", "A.JPG", "A.xmp"}
    assert {p.name for p in (root / "data/Trash/files").iterdir()} == {"B.nef", "B.JPG", "B.xmp"}
    assert (other / "not in scope.NEF").read_bytes() == b"same original"


def test_duplicate_large_folder():
    root, env = workspace("large duplicate shoot")
    folder = root / "event"
    keep, copies = folder / "1", folder / "2"
    keep.mkdir(parents=True)
    copies.mkdir()
    for index in range(1131):
        for dest in (keep, copies):
            (dest / f"{index}.jpg").write_bytes(struct.pack("<I", index))
    # Equal-length files that differ outside all sample ranges never match.
    (folder / "a.jpg").write_bytes(bytes(131072))
    (folder / "b.jpg").write_bytes(bytes(24576) + b"!" + bytes(131072 - 24577))
    matches = run("duplicates", "--review", folder, env=env).lines
    assert len(matches) == 2262
    rows = []
    for i in range(0, len(matches), 2):
        left, right = (line.split("\t") for line in matches[i:i + 2])
        assert left[:2] == right[:2] and int(left[0]) == i // 2 + 1
        assert pathlib.Path(left[2]).parent == keep and pathlib.Path(right[2]).parent == copies
        rows.append((left[1], left[2], right[2]))
    report = duplicate_action(env, folder, rows)
    assert len(report) == 2263 and report[0][0] == "guard"
    duplicate_action(env, folder, rows, "--app-trash", report[0][1])
    assert len(run("list", "--trash", folder, env=env).lines) == 1131
    assert not run("duplicates", folder, env=env).lines
    assert len(run("undo", env=env).lines) == 1131
    assert len(run("duplicates", folder, env=env).lines) == 2262


def test_trash():
    folder = ROOT / "to trash"
    folder.mkdir()
    name = "ü a%.jpg"
    for _ in range(2):
        shutil.copy(PHOTOS / "p.png", folder / name)
        run("trash", folder / name)
    assert not (folder / name).exists()
    files = sorted(p.name for p in (ROOT / "data/Trash/files").iterdir())
    assert files == ["ü a%.2.jpg", name]
    note = (ROOT / f"data/Trash/info/{name}.trashinfo").read_text()
    assert "Path=" + str(folder).replace(" ", "%20") + "/%C3%BC%20a%25.jpg\n" in note and "DeletionDate=20" in note
    p = run("trash", folder / "missing.jpg", folder, ok=False)
    assert p.err.count("\n") == 2
    (folder / "l.jpg").symlink_to(PHOTOS / "p.png")
    run("trash", folder / "l.jpg", ok=False)
    assert (PHOTOS / "p.png").exists() and (folder / "l.jpg").is_symlink()


def test_private_trash_and_state_directories():
    root, env = workspace("private directories")
    source = root / "photos"
    source.mkdir()
    photo = source / "personal.jpg"
    picture(60, 40).save(photo)
    before = digest(source)
    state = pathlib.Path(env["SHADOWROOM_STATE_DIR"])
    state.mkdir()
    state.chmod(0o777)
    run("set", photo, 3, 1, env=env, ok=False)
    assert not list(state.iterdir())
    state.chmod(0o700)
    run("set", photo, 3, 1, env=env)
    data = pathlib.Path(env["XDG_DATA_HOME"])
    trash = data / "Trash"
    trash.mkdir(parents=True)
    trash.chmod(0o777)
    run("trash", photo, env=env, ok=False)
    assert not list(trash.iterdir()) and digest(source) == before
    trash.chmod(0o700)
    elsewhere = root / "elsewhere"
    elsewhere.mkdir()
    (trash / "files").symlink_to(elsewhere, target_is_directory=True)
    run("trash", "--pairs", photo, env=env, ok=False)
    assert not list(elsewhere.iterdir()) and digest(source) == before
    (trash / "files").unlink()
    run("trash", photo, env={**env, "XDG_DATA_HOME": "relative"}, ok=False)
    assert digest(source) == before
    run("trash", photo, env=env)
    assert (trash / "files/personal.jpg").is_file() and not photo.exists()


def test_rust_catalog():
    old = ROOT / "old"
    old.mkdir()
    db = sqlite3.connect(old / "catalog.sqlite3")
    db.execute("PRAGMA journal_mode=WAL")
    db.execute("CREATE TABLE photos(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, modified_at INTEGER, size_bytes INTEGER, rating INTEGER, flag TEXT, label TEXT, data TEXT)")
    db.executemany("INSERT INTO photos(path, rating, flag, label) VALUES(?,?,?,?)",
                   [(str(PHOTOS / "p.png"), 5, "pick", "Red"), (str(PHOTOS / "b.bmp"), 0, "reject", ""), (str(PHOTOS / "w.webp"), 0, "none", "")])
    db.commit()  # stays in the journal while this connection is open
    before = digest(old)
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "taken over")}
    run("set", PHOTOS / "b.bmp", 2, 0, env=env)
    assert run("catalog", old / "catalog.sqlite3", env=env).lines == ["check\tok", "photos\t3"]
    assert run("import-catalog", old / "catalog.sqlite3", env=env).lines == ["decisions\t2", "added\t1", "kept\t1"]
    got = run("list", "--labels", PHOTOS, env=env).out
    assert f"5\t1\tred\t{PHOTOS / 'p.png'}" in got and f"2\t0\tnone\t{PHOTOS / 'b.bmp'}" in got
    assert digest(old) == before and sorted(p.name for p in (ROOT / "taken over").iterdir()) == ["decisions.sqlite3", "open.lock"]
    db.close()
    run("catalog", PHOTOS / "p.png", ok=False)


def test_commands():
    required = {
        "label", "export", "info", "trash", "app-trash", "trash-list", "restore", "related", "delete",
        "pairs", "grouped-list", "group-cache", "eye-boxes", "eye-cache", "play", "video-info", "cameras",
        "rename", "move", "rename-batch", "rename-folder", "move-folder", "undo-move", "undo-move-expect",
        "import-plan", "import-history", "import-only", "import-stdin", "files-stdin", "backup", "sequence", "video-folder", "relink-index",
        "catalog", "import-catalog", "carry-over", "import-catalog-history", "mark-imported", "unmark-imported", "deep-check",
    }
    features = run("features").lines
    assert required <= set(features) and len(set(features)) == len(features)
    assert "import SOURCE" in run("help").out
    assert run("nonsense", ok=None).returncode == 2


def test_raw_development():
    if not RAWS or not RAWS.is_dir():
        raise SkipTest("set SHADOWROOM_RAW_SAMPLES to enable the optional public RAW samples")
    folder = ROOT / "raws"
    folder.mkdir()
    # Isolate the originals from any JPEG companions in the samples folder.
    originals = folder / "cameras"
    originals.mkdir()
    for name, native in (("fujifilm-x-e1.raf", (1920, 1280)), ("nikon-d70s.nef", (3008, 2000))):
        camera = originals / name
        shutil.copyfile(RAWS / name, camera)
        data = camera.read_bytes()
        assert b"\xff\xd8\xff" in data
        (folder / name).write_bytes(data.replace(b"\xff\xd8\xff", b"\0\0\0"))
        before = digest(originals)
        full = folder / f"{name} full.png"
        run("preview", camera, full, 16384)
        with Image.open(full) as shown:
            assert shown.size == native, (name, shown.size)
        pictures = []
        for source, out in ((camera, folder / f"{name} a.png"), (folder / name, folder / f"{name} b.png")):
            run("preview", source, out, 600)
            with Image.open(out) as shown:
                pictures.append(shown.convert("L").resize((60, 40)))
        assert digest(originals) == before
        # The camera renders brighter, but both show the same scene the same way up.
        a, b = (np.asarray(x).astype(float).ravel() for x in pictures)
        assert np.corrcoef(a, b)[0, 1] > 0.9, (name, np.corrcoef(a, b)[0, 1])
    # Too little sensor data, and none at all.
    (folder / "cut.nef").write_bytes((folder / "nikon-d70s.nef").read_bytes()[:200_000])
    (folder / "noise.nef").write_bytes(b"II*\0" + bytes(range(256)) * 400)
    for bad in ("cut.nef", "noise.nef"):
        result = run("preview", folder / bad, folder / "none.png", 600, ok=False)
        assert result.returncode > 0 and not (folder / "none.png").exists()


def test_videos():
    folder = ROOT / "videos"
    folder.mkdir()
    def ffmpeg(*args):
        subprocess.run(["/usr/bin/ffmpeg", "-nostdin", "-v", "error", *args], check=True, cwd=folder)
    ffmpeg("-f", "lavfi", "-i", "testsrc2=size=640x360:rate=10", "-t", "1", "-c:v", "mpeg4", "a b'$(x).mp4")
    ffmpeg("-display_rotation", "90", "-i", "a b'$(x).mp4", "-c", "copy", "turned.MOV")
    ffmpeg("-i", "a b'$(x).mp4", "-c", "copy", "./-- b.mkv")
    ffmpeg("-i", "a b'$(x).mp4", "-c:v", "mpeg2video", "c.m2ts")
    ffmpeg("-i", "a b'$(x).mp4", "-c:v", "wmv2", "-threads", "1", "d.wmv")
    names = {"a b'$(x).mp4": (320, 180), "turned.MOV": (180, 320), "-- b.mkv": (320, 180),
             "c.m2ts": (320, 180), "d.wmv": (320, 180)}
    for i, (name, size) in enumerate(names.items()):
        run("preview", folder / name, folder / f"{i}.png", 320)
        im = Image.open(folder / f"{i}.png")
        assert im.size == size and np.asarray(im.convert("L")).std() > 20, (name, im.size)
        info = dict(row.split("\t") for row in run("info", folder / name).lines)
        assert (int(info["width"]), int(info["height"])) == (size[0] * 2, size[1] * 2), info
        assert 900 <= int(info["duration_ms"]) <= 1200 and info.get("codec"), info
    with Image.open(folder / "0.png") as original, Image.open(folder / "1.png") as rotated:
        near(rotated.convert("RGB"), original.transpose(Image.Transpose.ROTATE_90))
    player = folder / "fake opener"
    record = folder / "argv.txt"
    player.write_text('#!/bin/sh\nprintf "%s\\n" "$@" >"$PLAYER_RECORD"\n')
    player.chmod(0o700)
    player_env = {**ENV, "SHADOWROOM_PLAYER": str(player), "PLAYER_RECORD": str(record)}
    video = folder / "a b'$(x).mp4"
    run("play", video, env=player_env)
    for _ in range(100):
        if record.exists() and record.stat().st_size > 0:
            break
        time.sleep(0.01)
    assert record.read_text().splitlines() == [str(video)]
    run("play", PHOTOS / "p.png", env=player_env, ok=False)
    # A playlist under a video name must not make the decoder open another file.
    (folder / "list.mp4").write_text(f"#EXTM3U\n#EXTINF:1,\nfile://{folder}/c.m2ts\n" + "#" * 500)
    (folder / "concat.mkv").write_text("ffconcat version 1.0\nfile c.m2ts\n" + "#" * 500)
    (folder / "cut.mp4").write_bytes((folder / "a b'$(x).mp4").read_bytes()[:500])
    for bad in ("list.mp4", "concat.mkv", "cut.mp4"):
        run("preview", folder / bad, folder / "bad.png", 320, ok=False)
        assert not (folder / "bad.png").exists()
        if bad != "cut.mp4":
            run("play", folder / bad, env=player_env, ok=False)
            assert "width" not in run("info", folder / bad).out
    p = run("thumbs", folder, ROOT / "video thumbs", 64, ok=False)
    assert len(p.lines) == len(names) * 2 and p.err.count("Video") == 3, (p.lines, p.err)
    run("set", folder / "turned.MOV", 3, 1)
    assert decisions(folder)[str(folder / "turned.MOV")] == (3, 1, "none")


def test_video_with_inherited_descriptors():
    root, env = workspace("video descriptors")
    clip, out = root / "01 moving.mp4", root / "still.png"
    subprocess.run(["/usr/bin/ffmpeg", "-nostdin", "-loglevel", "error", "-filter_threads", "1", "-threads", "1",
                    "-f", "lavfi", "-i", "testsrc2=size=460x260:rate=25:duration=12", "-an", "-c:v", "mpeg4",
                    "-q:v", "3", "-threads", "1", clip], check=True)
    before = clip.read_bytes()
    # A busy caller can occupy every descriptor below the media tool's
    # eventual 32-file limit. Startup still needs to connect both pipes.
    handles = [open(os.devnull, "rb") for _ in range(45)]
    try:
        options = dict(pass_fds=tuple(f.fileno() for f in handles), env=env, timeout=15, capture_output=True, check=True)
        result = subprocess.run([ENGINE, "info", clip], **options)
        data = dict(line.split("\t") for line in result.stdout.decode().splitlines())
        assert (data["width"], data["height"], data["duration_ms"], data["fps"]) == ("460", "260", "12000", "25")
        subprocess.run([ENGINE, "preview", clip, out, "2048"], **options)
    finally:
        for handle in handles:
            handle.close()
    with Image.open(out) as frame:
        assert frame.size == (460, 260) and np.asarray(frame.convert("L")).std() > 20
    assert clip.read_bytes() == before


def test_video_frame_limits_and_failures():
    root, env = workspace("video limits")
    wide = root / "odd and wide.mkv"
    ffmpeg = ["/usr/bin/ffmpeg", "-nostdin", "-v", "error", "-filter_threads", "1", "-f", "lavfi", "-i"]
    subprocess.run([*ffmpeg, "testsrc=size=4113x227:rate=1", "-frames:v", "1", "-threads", "1",
                    "-c:v", "ffv1", "-pix_fmt", "bgr0", wide], check=True)
    info = dict(line.split("\t") for line in run("info", wide, env=env).lines)
    assert (info["width"], info["height"], info["codec"]) == ("4113", "227", "ffv1")
    for edge in (16384, 317):
        out = root / f"frame-{edge}.png"
        run("preview", wide, out, edge, env=env)
        with Image.open(out) as frame:
            width = min(4096, edge)
            assert frame.size == (width, round(227 * width / 4113)), frame.size
            assert np.asarray(frame.convert("L")).std() > 20
    # The first is a valid container with no usable video. The others reach
    # the probe with recognized magic but invalid or incomplete contents.
    audio = root / "audio only.mov"
    subprocess.run([*ffmpeg, "anullsrc=r=8000:cl=mono", "-t", "0.1", "-c:a", "pcm_s16le", audio], check=True)
    bad, short = root / "invalid.mp4", root / "short.mkv"
    bad.write_bytes(b"\x00\x00\x00\x18ftyp" + bytes(512))
    short.write_bytes(wide.read_bytes()[:399])
    for source in (audio, bad, short):
        before = source.read_bytes()
        metadata = dict(line.split("\t") for line in run("info", source, env=env).lines)
        assert not {"width", "height", "duration_ms", "codec", "fps"}.intersection(metadata), metadata
        target = root / "failed.png"
        result = run("preview", source, target, 320, env=env, ok=False)
        assert result.returncode > 0 and str(source) in result.err and not target.exists()
        assert source.read_bytes() == before


def test_batches():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "batch state")}
    def rows():
        return run("list", "--labels", PHOTOS, env=env).out
    def apply(text, ok=True):
        p = subprocess.run([ENGINE, "apply"], input=text.encode(), check=False, capture_output=True, env=env, timeout=60)
        assert (p.returncode == 0) == ok, p.stderr
        return p.stderr.decode()
    files = sorted(map(str, PHOTOS.glob("sub dir/*.jpg")))
    blank = rows()
    run("mark", 3, 1, "red", *files, env=env)
    first = rows()
    assert first.count("3\t1\tred\t") == 8
    run("mark", "-", -1, "-", files[0], files[1], env=env)
    assert rows().count("3\t-1\tred\t") == 2
    second = rows()
    # One bad file or row, and nothing changes.
    run("mark", 5, 0, "none", files[0], PHOTOS / "missing.jpg", env=env, ok=False)
    run("mark", 6, 0, "none", files[0], env=env, ok=False)
    good = f"5\t0\tblue\t{files[0]}\n"
    for bad in (f"5\t0\tblue\t{files[0]}", good + "1\t1\n", good + f"9\t0\tred\t{files[1]}\n", good + "1\t0\tred\t/nope.jpg\n",
                good + "1\t0\tred\trelative.jpg\n"):
        assert "Nothing was changed" in apply(bad, ok=False) or "nope" in bad
    assert rows() == second
    # What `list` prints, `apply` takes back, as one step.
    apply(first)
    assert rows() == first
    assert len(run("undo", env=env).lines) == 2 and rows() == second
    assert len(run("undo", env=env).lines) == 2 and rows() == first
    assert len(run("undo", env=env).lines) == 8 and rows() == blank
    run("undo", env=env, ok=False)
    assert len(run("redo", env=env).lines) == 8 and rows() == first
    # The same file twice in a batch: the last row wins, and undo goes back to the start.
    apply(good + f"-\t1\t-\t{files[0]}\n")
    assert f"5\t1\tblue\t{files[0]}\n" in rows()
    run("undo", env=env)
    assert rows() == first
    many = ROOT / "many"
    many.mkdir()
    for i in range(3000):
        (many / f"{i}.jpg").touch()
    start = time.time()
    apply("".join(f"1\t0\tnone\t{many / f'{i}.jpg'}\n" for i in range(3000)))
    assert time.time() - start < 5
    assert len(run("undo", env=env).lines) == 3000


def test_older_store():
    state = ROOT / "older"
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(state)}
    f = PHOTOS / "p.png"
    run("set", f, 2, 0, env=env)
    run("set", f, 3, 0, env=env)
    db = sqlite3.connect(state / "decisions.sqlite3")
    db.execute("ALTER TABLE history DROP COLUMN batch")
    db.execute("PRAGMA user_version=1")
    db.commit()
    db.close()
    run("set", f, 4, 0, env=env)
    assert [run("undo", env=env).out[0] for _ in range(3)] == ["3", "2", "0"]


def test_private_store_guards():
    root, env = workspace("store guards")
    state = pathlib.Path(env["SHADOWROOM_STATE_DIR"])
    state.mkdir()
    database = state / "decisions.sqlite3"
    sentinel = root / "unrelated.sqlite3"
    photo = PHOTOS / "p.png"
    with sqlite3.connect(sentinel) as db:
        db.execute("CREATE TABLE unrelated(value TEXT)")
        db.execute("INSERT INTO unrelated VALUES ('keep')")
    before = sentinel.read_bytes()
    for name in ("decisions.sqlite3", "open.lock", "decisions.sqlite3-wal", "decisions.sqlite3-shm",
                 "decisions.sqlite3-journal"):
        path = state / name
        for link in (os.symlink, os.link):
            link(sentinel, path)
            assert run("set", photo, 4, 1, env=env, ok=False).returncode == 1
            if path == database:
                run("history", env=env, ok=False)
            assert sentinel.read_bytes() == before
            path.unlink()
    shutil.copyfile(sentinel, database)
    run("list", PHOTOS, env=env, ok=False)
    assert database.read_bytes() == before
    database.unlink()
    run("set", photo, 4, 1, env=env)
    with sqlite3.connect(database) as db:
        assert db.execute("PRAGMA application_id").fetchone() == (0x5352424C,)
        db.execute("PRAGMA application_id=0")
    assert f"4\t1\t{photo}" in run("list", PHOTOS, env=env).lines
    with sqlite3.connect(database) as db:
        assert db.execute("PRAGMA application_id").fetchone() == (0x5352424C,)
        db.execute("PRAGMA application_id=42")
    run("set", photo, 1, 0, env=env, ok=False)
    run("history", env=env, ok=False)
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT rating,flag FROM decisions").fetchone() == (4, 1)
        db.execute("PRAGMA application_id=0")
        db.execute("PRAGMA user_version=1000")
    run("set", photo, 0, 0, env=env, ok=False)
    with sqlite3.connect(database) as db:
        db.execute("PRAGMA user_version=5")
        db.execute("PRAGMA ignore_check_constraints=ON")
        db.execute("UPDATE decisions SET label=99")
    error = run("list", "--labels", PHOTOS, env=env, ok=False)
    assert error.returncode == 1 and "Invalid rating" in error.err


def staging_path(root, destination, env):
    seed = root / "seed"
    seed.mkdir()
    # Obtain the exact BLAKE3 of the destination string via an ordinary
    # verified export without adding a dependency to this test suite.
    marker = seed / "destination.jpg"
    marker.write_bytes(os.fsencode(destination))
    fingerprints = root / "fingerprints"
    run("export", fingerprints, marker, env=env)
    [receipt] = json.loads((fingerprints / "shadowroom-selection-manifest.json").read_text())
    return destination.parent / (".shadowroom-" + receipt["blake3"][:24] + ".part")


def wait_for_open(child, path):
    deadline = time.monotonic() + 15
    while child.poll() is None and time.monotonic() < deadline:
        try:
            for fd in pathlib.Path(f"/proc/{child.pid}/fd").iterdir():
                try:
                    if os.readlink(fd) == str(path):
                        return
                except FileNotFoundError:
                    continue
        except FileNotFoundError:
            break
        time.sleep(0.01)
    raise AssertionError(f"engine did not reach the locked file {path}")


def test_source_change_while_waiting():
    root, env = workspace("waiting importer")
    source, library = root / "card", root / "library"
    source.mkdir()
    photo = source / "a.jpg"
    replacement = root / "replacement.jpg"
    picture(160, 120).save(photo, exif=exif(1, "Old1"))
    picture(160, 120).save(replacement, exif=exif(1, "New2"))
    stamp = photo.stat()
    os.utime(replacement, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    assert stamp.st_size == replacement.stat().st_size
    state = pathlib.Path(env["SHADOWROOM_STATE_DIR"])
    state.mkdir(mode=0o700)
    lock = state / "import.lock"
    args = ("import", source, library, "--name", "{camera}-{seq_stored:3}")
    with lock.open("w+b") as gate:
        fcntl.flock(gate, fcntl.LOCK_EX)
        fcntl.lockf(gate, fcntl.LOCK_EX)
        child = subprocess.Popen([ENGINE, *map(str, args)], cwd=ROOT, env=env,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            wait_for_open(child, lock)
            replacement.replace(photo)
            fcntl.lockf(gate, fcntl.LOCK_UN)
            fcntl.flock(gate, fcntl.LOCK_UN)
            out, err = child.communicate(timeout=20)
        finally:
            if child.poll() is None:
                child.kill()
                child.communicate(timeout=10)
    assert child.returncode == 1 and b"changed" in err and not out, (child.returncode, out, err)
    assert not library.exists() and not run("history", env=env).lines
    assert run(*args, env=env).lines == [str(library / "New2-001.jpg")]


def test_backup_before_primary():
    root, env = workspace("backup interruption")
    card, library, backup = root / "card", root / "library", root / "backup"
    card.mkdir()
    backup.mkdir()
    source = card / "photo.jpg"
    picture(128, 96).save(source)
    args = ("import", card, library, "--backup", backup, "--name", "{seq_stored:3}")
    part = staging_path(root, backup / "001.jpg", env)
    with part.open("w+b") as gate:
        fcntl.flock(gate, fcntl.LOCK_EX)
        fcntl.lockf(gate, fcntl.LOCK_EX)
        child = subprocess.Popen([ENGINE, *map(str, args)], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            wait_for_open(child, part)
            assert not (library / "001.jpg").exists(), "primary was published while backup remained blocked"
        finally:
            if child.poll() is None:
                child.kill()
            child.communicate(timeout=10)
    assert not run("history", env=env).lines
    assert run(*args, env=env).lines == [str(library / "001.jpg")]
    assert (library / "001.jpg").read_bytes() == (backup / "001.jpg").read_bytes() == source.read_bytes()
    assert not part.exists()
    with sqlite3.connect(pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3") as db:
        assert db.execute("SELECT value FROM sequences WHERE scope='stored'").fetchone() == (1,)


def test_staging_recovery_guards():
    root, env = workspace("staging")
    card, library = root / "card", root / "output"
    for folder in (card, library):
        folder.mkdir()
    source = card / "photo.jpg"
    destination = library / source.name
    picture(120, 80).save(source)
    original = digest(card)
    part = staging_path(root, destination, env)
    private = root / "unrelated"
    private.write_bytes(source.read_bytes()[:64])
    lock = pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "import.lock"
    for path in (part, lock):
        for link in (os.link, os.symlink):
            link(private, path)
            run("import", card, library, env=env, ok=False)
            assert private.read_bytes() == source.read_bytes()[:64]
            assert not destination.exists()
            path.unlink()
        if lock.exists():
            lock.unlink()
    part.write_bytes(b"unrelated file")
    run("import", card, library, env=env, ok=False)
    assert part.read_bytes() == b"unrelated file" and not destination.exists()
    part.write_bytes(source.read_bytes()[:127])
    assert run("import", card, library, env=env).lines == [str(destination)]
    assert not part.exists() and source.read_bytes() == destination.read_bytes()
    assert digest(card) == original


def test_interrupted_import():
    source = ROOT / "card"
    source.mkdir()
    rng = np.random.default_rng(3)
    for i in range(12):
        (source / f"{i:02}.nef").write_bytes(rng.bytes(3_000_000))
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "interrupted state")}
    library = ROOT / "interrupted"
    for i in range(12):
        p = subprocess.Popen([ENGINE, "import", source, library], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(0.01 + i * 0.006)
        p.send_signal(signal.SIGKILL)
        p.wait()
        # Whatever has a real name is whole.
        for f in library.glob("*.nef") if library.exists() else ():
            assert f.read_bytes() == (source / f.name[:2]).with_suffix(".nef").read_bytes()
    run("import", source, library, env=env)
    assert digest_names(library) >= digest_names(source) and not list(library.glob(".shadowroom-*"))
    assert run("import", source, library, env=env).lines == []


def digest_names(folder):
    return {(f.name, hashlib.sha256(f.read_bytes()).hexdigest()) for f in folder.iterdir()}


def test_export_race():
    out = ROOT / "race"
    big = ROOT / "race source" / "big.nef"
    big.parent.mkdir()
    big.write_bytes(np.random.default_rng(4).bytes(20_000_000))
    with pool.ThreadPoolExecutor(4) as ex:
        codes = sorted(p.returncode for p in ex.map(lambda _: run("export", out, big, ok=None), range(4)))
    assert codes == [0, 1, 1, 1], codes
    assert (out / "big.nef").read_bytes() == big.read_bytes() and not list(out.glob(".shadowroom-*"))


def face(closed, size=900):
    """A drawn head, so the test needs no photo of a person."""
    im = Image.new("RGB", (size, size), (150, 165, 180))
    d = ImageDraw.Draw(im)
    def e(x, y, rx, ry, c):
        d.ellipse([x - rx, y - ry, x + rx, y + ry], fill=c)
    d.rectangle([370, 650, 530, 900], fill=(205, 160, 135))
    e(450, 960, 330, 160, (60, 80, 120))
    e(450, 380, 240, 270, (70, 45, 30))
    e(450, 450, 200, 260, (228, 184, 158))
    d.pieslice([245, 150, 655, 500], 180, 360, fill=(70, 45, 30))
    e(450, 370, 175, 90, (228, 184, 158))
    for s in (-1, 1):
        x = 450 + s * 80
        e(x, 425, 52, 34, (208, 160, 135))
        d.line([x - 48, 372, x, 358, x + 48, 372], fill=(80, 50, 35), width=11, joint="curve")
        if closed:
            d.arc([x - 40, 405, x + 40, 445], 10, 170, fill=(60, 35, 28), width=6)
        else:
            e(x, 428, 40, 20, (245, 243, 240))
            e(x, 428, 18, 18, (75, 50, 35))
            e(x, 428, 8, 8, (10, 8, 8))
            e(x + 5, 422, 4, 4, (255, 255, 255))
            d.arc([x - 41, 406, x + 41, 450], 185, 355, fill=(60, 35, 28), width=6)
    d.polygon([(440, 430), (428, 530), (472, 530), (460, 430)], fill=(238, 196, 170))
    e(450, 527, 27, 15, (222, 172, 147))
    for s in (-1, 1):
        e(450 + s * 17, 537, 8, 5, (140, 85, 72))
    d.ellipse([385, 590, 515, 630], fill=(185, 90, 88))
    d.line([385, 609, 450, 614, 515, 609], fill=(120, 50, 50), width=5)
    return im.filter(ImageFilter.GaussianBlur(3))


def test_eyes():
    env = {**ENV, "SHADOWROOM_STATE_DIR": str(ROOT / "eyes state")}
    folder = ROOT / "eyes"
    folder.mkdir()
    # a and b are a burst; c is closed and alone; d has no face; e is a closed pick of a second burst with f.
    for name, closed, second in (("a", False, 0), ("b", True, 1), ("c", True, 30), ("e", True, 50), ("f", False, 51)):
        x = exif(1)
        x.get_ifd(0x8769)[0x9003] = f"2026:10:02 14:30:{second:02}"
        face(closed).save(folder / f"{name}.jpg", exif=x, quality=92)
    picture(600, 400).save(folder / "d.jpg")
    run("set", folder / "e.jpg", 0, 1, env=env)
    rows = {pathlib.Path(r[3]).stem: tuple(map(int, r[:3])) for r in (x.split("\t") for x in run("eyes", folder, env=env).lines)}
    assert {k: v[:2] for k, v in rows.items()} == {"a": (0, 1), "b": (1, 1), "c": (1, 1), "d": (0, 0), "e": (1, 1), "f": (0, 1)}, rows
    assert rows["b"][2] >= 75 and rows["a"][2] == 0
    database = pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3"
    with sqlite3.connect(database) as db:
        cached = db.execute("SELECT path,stamp,faces FROM eye_cache ORDER BY path").fetchall()
        assert len(cached) == 6 and all(len(json.loads(row[2])) % 10 == 0 for row in cached)
        # Rechecking with a different threshold must reuse the raw measurements.
        db.execute("CREATE TRIGGER no_recompute BEFORE INSERT ON eye_cache BEGIN SELECT raise(ABORT,'cache missed'); END")
    boxes = [row.split("\t") for row in run("eyes", "--boxes", "--sensitivity", "high", folder, env=env).lines]
    assert len(boxes) == 5 and all(len(row) == 7 for row in boxes)
    for row in boxes:
        left, top, width, height, closed, confidence = map(int, row[:6])
        assert 0 <= left < left + width <= 10000 and 0 <= top < top + height <= 10000
        assert 0 <= confidence <= 100 and closed in (0, 1)
        if row[-1].endswith("/b.jpg"):
            assert closed == 1 and confidence >= 75
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT path,stamp,faces FROM eye_cache ORDER BY path").fetchall() == cached
        db.execute("DROP TRIGGER no_recompute")
    stamp = (folder / "d.jpg").stat().st_mtime_ns
    face(True).save(folder / "d.jpg", quality=92)
    os.utime(folder / "d.jpg", ns=(stamp, stamp))
    assert run("eyes", folder / "d.jpg", env=env).out.startswith("1\t1\t")
    picture(600, 400).save(folder / "d.jpg")
    assert run("eyes", folder / "d.jpg", env=env).out.startswith("0\t0\t")
    assert not run("eyes", PHOTOS / "clip.mp4", env=env).lines
    def rejected():
        return "".join(pathlib.Path(x.split("\t")[2]).stem for x in run("list", folder, env=env).lines if x.split("\t")[1] == "-1")
    assert rejected() == ""
    run("eyes", "--reject", "better", folder, env=env)
    assert rejected() == "b"
    run("eyes", "--reject", "always", folder, env=env)
    assert rejected() == "bc"
    run("undo", env=env)
    assert rejected() == "b"
    p = run("eyes", folder / "a.jpg", PHOTOS / "broken.jpg", env=env, ok=False)
    assert len(p.lines) == 1 and "broken.jpg" in p.err
    run("eyes", "--sensitivity", "x", folder, env=env, ok=False)
    run("eyes", env=env, ok=False)


def workspace(name):
    root = ROOT / name
    root.mkdir()
    state = root / "État #1"
    return root, {**ENV, "SHADOWROOM_STATE_DIR": str(state), "XDG_DATA_HOME": str(root / "data")}


def write_pair(folder):
    folder.mkdir(parents=True, exist_ok=True)
    for name in ("A.NEF", "a.JPG", "A.NEF.xmp", "a.xmp", "A.THM", "A.AAE", "A.WAV"):
        (folder / name).write_bytes(name.encode())


def test_catalog_trash_migration():
    root, env = workspace("catalog migration")
    photos = root / "local"
    write_pair(photos)
    legacy = root / "legacy"
    legacy.mkdir()
    db_path = legacy / "catalog.sqlite3"
    with sqlite3.connect(db_path) as db:
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("""CREATE TABLE photos(path TEXT PRIMARY KEY, rating INTEGER, flag TEXT,
                     label TEXT, data TEXT, trashed INTEGER, source_device TEXT)""")
        db.executemany("INSERT INTO photos VALUES(?,?,?,?,?,?,?)", [
            (str(photos / "A.NEF"), 5, "pick", "Red", json.dumps({"companion_path": str(photos / "a.JPG")}), 1, None),
            (str(photos / "remote.jpg"), 5, "pick", "", None, 0, "remote"),
            (str(photos / "missing.jpg"), 0, "none", "", "not-json", 1, None),
            (str(photos / "invalid.jpg"), 8, "pick", "red", None, 0, None),
            (str(photos / "nonmedia.txt"), 5, "pick", "", None, 0, None),
            ("relative.jpg", 5, "pick", "", None, 0, None),
            (str(photos / "bad\nrow.jpg"), 5, "pick", "", None, 0, None),
        ])
        db.commit()
        before = digest(legacy)
        assert run("import-catalog", db_path, env=env).lines == ["decisions\t3", "added\t3", "kept\t0"]
        assert run("list", "--labels", photos, env=env).out == ""
        assert run("trash-list", photos, env=env).lines == [f"5\t1\tred\t{photos / n}" for n in ("A.NEF", "a.JPG")]
        run("restore", photos / "A.NEF", env=env)
        assert "added\t0" in run("import-catalog", db_path, env=env).lines
        assert len(run("list", photos, env=env).lines) == 2
        assert digest(legacy) == before
    db.close()
    # Nothing follows a symbolic link masquerading as a database journal.
    wal = legacy / "catalog.sqlite3-wal"
    wal.symlink_to(photos / "A.NEF")
    before = digest(legacy)
    run("import-catalog", db_path, env=env, ok=False)
    assert digest(legacy) == before
    wal.unlink()
    rollback = legacy / "catalog.sqlite3-journal"
    rollback.write_bytes(b"pending write")
    run("catalog", db_path, env=env, ok=False)
    assert rollback.read_bytes() == b"pending write"
    rollback.unlink()
    fake = legacy / "fake.db"
    with sqlite3.connect(fake) as hostile:
        hostile.execute("CREATE VIEW photos AS SELECT '/bogus.jpg' path,5 rating,'pick' flag,'red' label")
    run("import-catalog", fake, env=env, ok=False)
    assert not list(pathlib.Path(env["SHADOWROOM_STATE_DIR"]).glob("catalog-*"))


def test_catalog_import_history():
    root, env = workspace("catalog receipts")
    source, library, legacy = [root / name for name in ("card", "library", "legacy")]
    source.mkdir()
    legacy.mkdir()
    first, second = source / "A.jpg", source / "B.jpg"
    picture(100, 80).save(first, exif=exif(1))
    picture(140, 80).save(second, exif=exif(1))
    run("export", library, first, env=env)
    [receipt] = json.loads((library / "shadowroom-selection-manifest.json").read_text())
    target = library / "previous-name.jpg"
    (library / "A.jpg").rename(target)
    backup = root / "not a primary.jpg"
    record = {"source": str(first), "size": first.stat().st_size, "blake3": receipt["blake3"],
              "destinations": [str(target), str(backup)]}
    database = legacy / "catalog.sqlite3"
    with sqlite3.connect(database) as db:
        db.execute("CREATE TABLE photos(path TEXT, rating INTEGER, flag TEXT, label TEXT)")
        db.execute("INSERT INTO photos VALUES (?,5,'pick','Green')", (str(target),))
        db.execute("CREATE TABLE ingest_log(imported_at INTEGER, job_id TEXT, data TEXT)")
        db.execute("CREATE TABLE ingest_sequences(key TEXT PRIMARY KEY, value INTEGER)")
        db.executemany("INSERT INTO ingest_sequences VALUES (?,?)", [
            ("stored", 45), ("day:2026-10-02", 6), ("day:2026-99-00", 9), ("other", 777)])
        db.executemany("INSERT INTO ingest_log VALUES (?,?,?)", [
            (123456, "legacy", json.dumps({"marked": False, "files": [record]})),
            (234567, "broken", "{malformed"),
            (345678, "marked", json.dumps({"marked": True, "files": [{**record, "destinations": [str(backup)]}]})),
            (456789, "bad path", json.dumps({"files": [{**record, "destinations": ["relative.jpg"]}]})),
            (567890, "bad hash", json.dumps({"files": [{**record, "blake3": "bad"}]})),
            (678901, "not records", json.dumps({"files": [False, 0, None, "ignored"]})),
        ])
    before = digest(legacy), digest(source), digest(library)
    assert run("import-catalog", database, env=env).lines == ["decisions\t1", "added\t1", "kept\t0"]
    assert not run("history", env=env).lines
    args = ("import-catalog", "--with-history", database)
    assert run(*args, env=env).lines[-2:] == ["history\t1", "sequences\t2"]
    assert run(*args, env=env).lines[-2:] == ["history\t0", "sequences\t0"]
    assert run("history", env=env).lines == [f"123456\t{record['size']}\t{record['blake3']}\t{first}\t{target}"]
    assert not run("import", source, library, "--only", first, env=env).lines
    assert before == (digest(legacy), digest(source), digest(library))
    assert not backup.exists()
    [new] = run("import", source, library, "--name", "{seq_stored:4}-{seq_day:3}-{original}",
                "--only", second, env=env).lines
    assert pathlib.Path(new).name == "0046-007-B.jpg"
    assert run(*args, env=env).lines[-2:] == ["history\t0", "sequences\t0"]
    # The imported receipt alone is never proof of intact destination bytes.
    target.write_bytes(bytes(first.stat().st_size))
    assert run("import", source, library, "--only", first, env=env).lines == [str(library / "A.jpg")]

    # A broken history table aborts the corresponding decision import, too.
    with sqlite3.connect(database) as db:
        db.execute("INSERT INTO photos VALUES (?,4,'reject','Red')", (str(second),))
        db.execute("DROP TABLE ingest_sequences")
        db.execute("CREATE VIEW ingest_sequences AS SELECT 'stored' key,42 value")
    run(*args, env=env, ok=False)
    assert f"0\t0\t{second}" in run("list", source, env=env).lines
    run("import-catalog", database, env=env)
    assert f"4\t-1\t{second}" in run("list", source, env=env).lines


def test_carry_over():
    root, env = workspace("upgrade")
    del env["SHADOWROOM_STATE_DIR"]
    photos, data = root / "photos", root / "data"
    photos.mkdir()
    first, second = photos / "a.jpg", photos / "b.jpg"
    for path in (first, second):
        picture(60, 40).save(path)
    store = data / "shadowroom-blood"
    # Nothing earlier: nothing to do, and no trace of having looked.
    assert run("carry-over", env=env).lines == ["none"]
    run("set", second, 2, 0, env=env)
    assert not (store / "rust-catalog").exists()

    old = data / "shadowroom"
    old.mkdir()
    db = sqlite3.connect(old / "catalog.sqlite3")
    db.execute("PRAGMA journal_mode=WAL")
    db.execute("CREATE TABLE photos(path TEXT, rating INTEGER, flag TEXT, label TEXT)")
    db.execute("CREATE TABLE sources(path TEXT PRIMARY KEY)")
    db.execute("INSERT INTO sources VALUES (?)", (str(photos),))
    db.executemany("INSERT INTO photos VALUES (?,?,?,?)", [(str(first), 5, "pick", "Red"), (str(second), 1, "reject", "")])
    db.commit()
    (old / "workspace.lock").touch()
    before = digest(old)
    with (old / "workspace.lock").open() as lease:
        fcntl.flock(lease, fcntl.LOCK_EX)
        assert "still open" in run("carry-over", env=env, ok=False).err
        # Work goes on meanwhile.
        p = run("list", photos, env=env)
        assert f"0\t0\t{first}" in p.lines and "still open" in p.err
    # Any command that needs the store brings the library over, once, even when many start together.
    with pool.ThreadPoolExecutor(6) as jobs:
        for p in jobs.map(lambda _: run("list", "--labels", photos, env=env), range(6)):
            assert p.lines == [f"5\t1\tred\t{first}", f"2\t0\tnone\t{second}"], p.out
            assert not p.err
    assert run("carry-over", env=env).lines == ["kept", f"source\t{photos}"]
    assert digest(old) == before
    run("set", first, 0, 0, env=env)
    db.execute("UPDATE photos SET rating=3")
    db.commit()
    assert f"0\t0\t{first}" in run("list", photos, env=env).lines
    assert not list(store.glob("catalog-*"))
    db.close()
    # A chosen state folder stands alone.
    alone = {**env, "SHADOWROOM_STATE_DIR": str(root / "alone")}
    assert run("carry-over", env=alone).lines == ["none"]
    assert f"0\t0\t{first}" in run("list", photos, env=alone).lines


def test_carry_over_of_damaged_catalog():
    root, env = workspace("damaged upgrade")
    del env["SHADOWROOM_STATE_DIR"]
    photos, old = root / "photos", root / "data/shadowroom"
    photos.mkdir()
    old.mkdir(parents=True)
    photo = photos / "a.jpg"
    picture(60, 40).save(photo)
    (old / "catalog.sqlite3").write_bytes(b"SQLite format 3\0" + b"x" * 5000)
    p = run("list", photos, env=env)
    assert p.lines == [f"0\t0\t{photo}"] and "Could not bring over" in p.err
    # Said once. Only the desktop's own request tries an unchanged catalog again.
    assert not run("list", photos, env=env).err
    run("carry-over", env=env, ok=False)
    (old / "catalog.sqlite3").unlink()
    with sqlite3.connect(old / "catalog.sqlite3") as db:
        db.execute("CREATE TABLE photos(path TEXT, rating INTEGER, flag TEXT, label TEXT)")
        db.execute("INSERT INTO photos VALUES (?,4,'none','')", (str(photo),))
    db.close()
    assert run("list", photos, env=env).lines == [f"4\t0\t{photo}"]


def test_grouped_decisions_and_app_trash():
    root, env = workspace("app trash")
    folder = root / "photos"
    write_pair(folder)
    raw, jpg = folder / "A.NEF", folder / "a.JPG"
    png = folder / "a.png"
    picture(80, 40).save(png)
    before = digest(folder)
    run("mark", "5", "1", "purple", jpg, env=env)
    pair = run("groups", folder, "pairs", env=env).lines
    assert pair == [f"1\t{raw}", f"1\t{jpg}"]
    assert run("list", "--labels", "--grouped", folder, env=env).lines == [
        f"5\t1\tpurple\t{raw}", f"0\t0\tnone\t{png}"]
    run("index", folder, env=env)
    run("trash", "--app", raw, env=env)
    assert run("list", folder, env=env).lines == [f"0\t0\t{png}"]
    assert run("list", "--grouped", "--labels", "--trash", folder, env=env).lines == [f"5\t1\tpurple\t{raw}"]
    assert len(run("browse", folder, "--filter", "trash", env=env).lines) == 2
    assert run("groups", folder, "pairs", env=env).lines == []
    assert len(run("browse", folder, env=env).lines) == 1
    xmp = pathlib.Path(run("xmp", root / "sidecars", raw, env=env).out.strip())
    assert 'Trashed="True"' in xmp.read_text()
    run("undo", env=env)
    assert len(run("list", folder, env=env).lines) == 3
    run("redo", env=env)
    assert len(run("trash-list", folder, env=env).lines) == 2
    run("restore", jpg, env=env)
    run("app-trash", jpg, root / "missing.png", env=env, ok=False)
    assert run("trash-list", folder, env=env).out == ""
    assert digest(folder) == before


def test_late_companion_and_noop_history():
    root, env = workspace("late pair")
    folder = root / "photos"
    folder.mkdir()
    jpeg, raw = folder / "Before.JPG", folder / "before.NEF"
    picture(120, 80).save(jpeg, exif=exif(1))
    run("mark", 4, 1, "green", jpeg, env=env)
    raw.write_bytes(b"later card")
    (folder / "before.NEF.xmp").write_text('<x xmp:Rating="1" xmp:Label="Blue"/>')
    assert run("list", "--grouped", "--labels", folder, env=env).lines == [f"4\t1\tgreen\t{raw}"]
    [xmp] = run("xmp", root / "decisions", raw, env=env).lines
    assert 'xmp:Rating="4"' in pathlib.Path(xmp).read_text()
    run("app-trash", raw, env=env)
    assert len(run("trash-list", folder, env=env).lines) == 2
    run("undo", env=env)
    run("restore", jpeg, env=env)  # This no-op must leave Redo intact.
    run("redo", env=env)
    assert len(run("trash-list", folder, env=env).lines) == 2
    run("restore", raw, env=env)
    run("index", folder, env=env)
    assert all(row.startswith("4\t1\tgreen\t") for row in run("browse", folder, env=env).lines)

    second = folder / "Second.jpg"
    picture(112, 70).save(second)
    run("mark", 3, -1, "red", second, env=env)
    (folder / "Second.CR3").write_bytes(b"another raw")
    (folder / "Second.xmp").write_text('<x xmp:Rating="1" xmp:Label="Green"/>')
    run("index", folder, env=env)
    assert len(run("browse", folder, "--filter", "rejects", "--label", "red", env=env).lines) == 2


def test_guarded_cleanup():
    root, env = workspace("guarded cleanup")
    for action in (["trash", "--pairs"], ["delete", "--permanent"]):
        folder = root / action[0]
        write_pair(folder)
        raw = folder / "A.NEF"
        (folder / "a.png").write_bytes(b"unselected")
        (folder / "other.log").write_bytes(b"unrelated")
        expected = {"A.NEF": "media", "a.JPG": "pair", "a.xmp": "shared",
                    "A.NEF.xmp": "sidecar", "A.WAV": "shared", "A.THM": "shared", "A.AAE": "shared"}
        assert {pathlib.Path(p).name: k for k, p in (r.split("\t") for r in run("related", raw, env=env).lines)} == expected
        before = digest(folder)
        run("delete", raw, env=env, ok=False)
        run(*action, raw, folder / "missing.jpg", env=env, ok=False)
        assert digest(folder) == before
        (folder / "a.JPG.xmp").symlink_to(folder / "other.log")
        run(*action, raw, env=env, ok=False)
        (folder / "a.JPG.xmp").unlink()
        assert digest(folder) == before
        if action[0] == "delete":
            run("mark", 3, 1, "purple", raw, env=env)
            state = pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3"
            with sqlite3.connect(state) as db:
                db.execute("""CREATE TRIGGER refuse_cleanup BEFORE DELETE ON decisions
                              BEGIN SELECT raise(ABORT, 'keep my files'); END""")
            run(*action, raw, env=env, ok=False)
            assert digest(folder) == before
            with sqlite3.connect(state) as db:
                db.execute("DROP TRIGGER refuse_cleanup")
        run(*action, raw, env=env)
        assert {p.name for p in folder.iterdir()} == {"a.png", "a.xmp", "A.WAV", "A.THM", "A.AAE", "other.log"}
    moved = {f.name for f in (root / "data/Trash/files").iterdir()}
    assert moved == {k for k, v in expected.items() if v != "shared"}


def test_relocation_and_rollback():
    root, env = workspace("file relocation")
    folder = root / "🎄 album"
    write_pair(folder)
    raw = folder / "A.NEF"
    run("mark", 4, 1, "blue", raw, env=env)
    run("index", folder, env=env)
    before = digest(folder)
    for invalid in ("../escape", "bad\nname", ".hidden", "wrong.mp4", "", "/absolute"):
        run("rename", raw, invalid, env=env, ok=False)
    assert digest(folder) == before
    taken = folder / "new.JPG"
    taken.write_bytes(b"belongs to someone else")
    run("rename", raw, "new", env=env, ok=False)
    assert taken.read_bytes() == b"belongs to someone else" and raw.is_file()
    taken.unlink()
    plan = ("--root", folder, "--folder", "{YYYY}/keepers", "--name", "{job}-{seq:3}", "--job", "Trip", raw)
    dry = run("rename-batch", "--dry-run", *plan, env=env)
    assert len(dry.lines) == 7 and digest(folder) == before and not [child for child in folder.iterdir() if child.is_dir()]
    assert run("rename-batch", *plan, env=env).lines == dry.lines
    new = pathlib.Path(dry.lines[0].split("\t")[1])
    assert new.name == "Trip-001.NEF" and new.is_file()
    assert f"4\t1\tblue\t{new}" in run("list", "--labels", folder, env=env).lines
    assert str(new) in run("browse", folder, env=env).out
    run("undo-move", "--expect", folder / "not-the-latest.jpg", env=env, ok=False)
    assert new.is_file() and not raw.exists()
    run("undo-move", "--expect", new, env=env)
    assert digest(folder) == before and not new.parent.exists()
    run("rename", raw, "Z.NEF", env=env)
    run("move", root / "archive", folder / "Z.JPG", env=env)
    run("rename-folder", root / "archive", "Été", env=env)
    run("move-folder", root / "Été", root / "deep", env=env)
    new = root / "deep/Été/Z.NEF"
    assert new.read_bytes() == b"A.NEF" and str(new) in run("browse", root, env=env).out
    assert f"4\t1\tblue\t{new}" in run("list", "--labels", root, env=env).lines
    assert str(new) in run("undo", env=env).out
    run("redo", env=env)
    assert f"4\t1\tblue\t{new}" in run("list", "--labels", root, env=env).lines
    # Abort after one physical move and force the transaction and name changes to roll back.
    with sqlite3.connect(pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3") as db:
        db.execute("""CREATE TRIGGER fail_after_first BEFORE INSERT ON last_move
                    WHEN (SELECT count(*) FROM last_move)>0 BEGIN SELECT raise(ABORT,'injected failure'); END""")
    before = digest(new.parent)
    run("move", root / "new folder", new, env=env, ok=False)
    assert digest(new.parent) == before and not (root / "new folder").exists()
    assert f"4\t1\tblue\t{new}" in run("list", "--labels", root, env=env).lines
    run("move-folder", root / "deep", root / "deep/inside", env=env, ok=False)



def test_manual_import_marks():
    root, env = workspace("manual marks")
    source, library, backup = root / "card", root / "photos", root / "backup"
    write_pair(source)
    raw, jpeg = source / "A.NEF", source / "a.JPG"
    other = source / "B.png"
    picture(110, 70).save(other)
    before = digest(source)
    state = pathlib.Path(env["SHADOWROOM_STATE_DIR"])
    missing = source / "unknown.jpg"
    assert run("mark-imported", raw, missing, ok=False, env=env).lines == []
    assert not state.exists()
    linked = source / "bad.jpg"
    linked.symlink_to(other)
    assert run("mark-imported", raw, linked, env=env, ok=False).lines == []
    linked.unlink()
    assert run("mark-imported", jpeg, jpeg, env=env).lines == [str(jpeg)]
    group_args = (source, library, "--backup", backup, "--only", raw)
    plan = run("import", "--dry-run", *group_args, env=env)
    assert len(plan.lines) == 7 and all(r.startswith("SEEN\t") for r in plan.lines), plan.lines
    assert "7 manually marked" in plan.err
    assert run("import", *group_args, env=env).lines == []
    assert not library.exists() and not backup.exists() and not run("history", env=env).lines
    assert digest(source) == before
    # A changed companion or sidecar invalidates the whole skip, even with
    # equal size and mtime. Restore its bytes to exercise manual unmark.
    for path in (jpeg, source / "a.xmp"):
        previous = path.read_bytes()
        stamp = path.stat()
        path.write_bytes(bytes(len(previous)))
        os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        assert all(r.startswith("NEW\t") for r in run("import", "--dry-run", *group_args, env=env).lines)
        path.write_bytes(previous)
    assert run("unmark-imported", raw, env=env).lines == [str(raw)]
    assert all(r.startswith("NEW\t") for r in run("import", "--dry-run", *group_args, env=env).lines)
    # The first group must also roll back when the second insert fails.
    with sqlite3.connect(state / "decisions.sqlite3") as db:
        db.execute("""CREATE TRIGGER stop_marks BEFORE INSERT ON manual_imports
                      WHEN NEW.source LIKE '%B.png' BEGIN SELECT raise(ABORT, 'stop marks'); END""")
    assert not run("mark-imported", raw, other, env=env, ok=False).lines
    with sqlite3.connect(state / "decisions.sqlite3") as db:
        assert db.execute("SELECT count(*) FROM manual_imports").fetchone() == (0,)
        db.execute("DROP TRIGGER stop_marks")
    assert run("mark-imported", other, raw, env=env).lines == [str(other), str(raw)]
    assert not run("import", source, library, env=env).lines
    assert not library.exists()
    run("unmark-imported", other, env=env)
    [copied] = run("import", source, library, "--name", "{seq_stored:3}-{original}", env=env).lines
    assert copied == str(library / "001-B.png") and len(run("history", env=env).lines) == 1


def test_camera_card_roots():
    root, env = workspace("camcorder card")
    card, dest, backup = root / "CAMERA A", root / "library", root / "backup"
    stream = card / "AVCHD/BDMV/STREAM"
    stream.mkdir(parents=True)
    first = stream / "00041.MTS"
    first.write_bytes(b"unsupported video 41")
    os.utime(first, (1_790_000_000, 1_790_000_000))
    second = stream / "00042.MTS"
    second.write_bytes(b"unsupported video 42")
    # Bare AVCHD with no PRIVATE or DCIM at any level.
    def scan():
        return [pathlib.Path(r.split("\t")[-1]) for r in run("list", "--card", "--grouped", "--labels", card, env=env).lines]
    assert scan() == [first, second]
    assert run("timeline", "--card", card, env=env).lines[0] == f"1790000000000\t2026-09-21 14:13:20\t{first}"
    run("preview", first, root / "no.png", "512", env=env, ok=False)
    assert not (root / "no.png").exists()
    (stream / "00041.MTS.xmp").write_bytes(b"notes")
    (stream / "00041.LRV").write_bytes(b"proxy")
    external = root / "external"
    external.mkdir()
    (external / "not on card.jpg").write_bytes(b"outside")
    (stream / "00041.THM").symlink_to(external / "not on card.jpg")
    info = dict(r.split("\t") for r in run("info", first, env=env).lines)
    assert info["format"] == "Video" and "width" not in info
    assert info["sidecars"] == "2" and int(info["total_bytes"]) == first.stat().st_size + 10
    assert info["modified"] == "2026-09-21 14:13:20 UTC"
    (stream / "00041.THM").unlink()
    (card / "DCIM").symlink_to(external, target_is_directory=True)
    (stream / "linked").symlink_to(external, target_is_directory=True)
    other = card / "Work/private.jpg"
    other.parent.mkdir()
    other.write_bytes(b"ordinary folder")
    assert scan() == [first, second]
    assert str(other) in run("list", card, env=env).out
    (card / "DCIM").unlink()
    more = [card / "dCiM/101CAM/DSC0123.JPG", card / "Private/AVCHD/BDMV/STREAM/00041.MTS", card / "mp_root/101/clip.M2TS"]
    for name in more:
        name.parent.mkdir(parents=True)
        name.write_bytes(str(name).encode())
    expected = {first, second, *more}
    assert set(scan()) == expected
    timeline = run("timeline", "--card", card, env=env).lines
    assert {pathlib.Path(line.split("\t")[-1]) for line in timeline} == expected
    before = digest(card)
    args = ("import", card, dest, "--card", "--backup", backup)
    run(*args, "--only", other, env=env, ok=False)
    run("import", card, card / "Library", "--card", env=env, ok=False)
    plan = run(*args, "--dry-run", env=env)
    assert len(plan.lines) == len(expected) + 2
    assert not dest.exists() and not backup.exists()
    copied = [pathlib.Path(p) for p in run(*args, env=env).lines]
    assert len(copied) == len(plan.lines)
    assert {p.read_bytes() for p in copied} == {p.read_bytes() for p in expected} | {b"notes", b"proxy"}
    assert digest_names(backup) == digest_names(dest)
    assert run(*args, env=env).lines == []
    assert digest(card) == before
    # Extra folders remain normal recursive sources. A missing card tree
    # cannot silently broaden a scan to all files below the mount.
    extra = run(*args, "--source", external, "--only", external / "not on card.jpg", env=env)
    assert len(extra.lines) == 1 and pathlib.Path(extra.lines[0]).read_bytes() == b"outside"
    for command in (("list", "--card", external), ("timeline", "--card", external), ("import", external, dest, "--card")):
        assert "No camera folders" in run(*command, env=env, ok=False).err


def test_checked_selection_input():
    root, env = workspace("checked paths")
    source = root / "card"
    source.mkdir()
    dest = root / "library"
    first = source / "a file.jpg"
    second = source / "café 2.mp4"
    excluded = source / "not selected.jpg"
    outside = root / "outside.jpg"
    sidecar = source / "a file.jpg.xmp"
    for path in (first, second, excluded, outside, sidecar):
        path.write_bytes(path.name.encode())

    def send(payload, *args, expect_success=False):
        result = subprocess.run(
            [ENGINE, "import", source, dest, *args, "--only-stdin", "2"],
            input=payload, env=env, capture_output=True, timeout=60,
        )
        assert (result.returncode == 0) == expect_success, (result.stdout, result.stderr)
        return result.stdout.decode().splitlines()

    rows = f"{first}\n{second}\n".encode()
    before = digest(source)
    for payload in (b"", rows[:-1], f"{first}\n".encode(), b"\xff\n", rows * 2,
                    f"{first}\n{first}\n".encode(), f"{first}\n{outside}\n".encode(),
                    f"{first}\n{excluded.name}\n".encode(), f"{first}\n{sidecar}\n".encode()):
        assert send(payload) == []
    plan = send(rows, "--dry-run", expect_success=True)
    assert {line.split("\t")[1] for line in plan} == {str(first), str(second), str(sidecar)}
    assert not dest.exists() and not pathlib.Path(env["SHADOWROOM_STATE_DIR"]).exists()
    # A new file can appear while the user is reading the plan.
    late = source / "arrived after planning.jpg"
    late.write_bytes(b"late")
    assert set(send(rows, expect_success=True)) == {str(dest / f.name) for f in (first, second, sidecar)}
    assert not (dest / excluded.name).exists() and not (dest / late.name).exists()
    assert all((dest / f.name).read_bytes() == f.read_bytes() for f in (first, second, sidecar))
    late.unlink()
    assert digest(source) == before


def test_complete_copy_reports():
    root, env = workspace("second card")
    card = root / "first card"
    photos = card / "dcim"
    dest = root / "library"
    photos.mkdir(parents=True)
    dest.mkdir()
    raw = photos / "A.NEF"
    jpg = photos / "A.jpg"
    xmp = photos / "A.NEF.xmp"
    for p in (raw, jpg, xmp):
        p.write_bytes(p.name.encode())
    other = photos / "B.png"
    other.write_bytes(b"something else")
    video = photos / "clip.MTS"
    video.write_bytes(b"no preview")
    (card / "outside.jpg").write_bytes(b"outside")
    quick = ("check-copies", card, "--quick", "--card")
    deep = ("check-copies", card, dest, "--card")
    assert run(*quick, env=env).lines == []
    no_copies = run(*deep, env=env)
    assert len(no_copies.lines) == 2 and all(r.startswith("REVIEW\t") for r in no_copies.lines)
    assert not pathlib.Path(env["SHADOWROOM_STATE_DIR"]).exists()
    run("check-copies", card, photos, env=env, ok=False)
    run("import", card, dest, "--card", "--only", raw, video, env=env)
    quick_rows = {r.split("\t")[1] for r in run(*quick, env=env).lines}
    assert quick_rows == {str(raw), str(video)}
    receipts = run("history", env=env).out
    # A moved whole set is still one exact photo. Its old primary and
    # companion are separate skipped locations. A hard link never counts.
    moved = dest / "reorganized"
    moved.mkdir()
    for file in (raw, jpg, xmp):
        (dest / file.name).rename(moved / ("shot" + file.name[1:]))
    os.link(other, dest / "not a separate copy.png")
    before = digest(card), digest(dest)
    assert run(*quick, env=env).lines == [f"KNOWN\t{video}\t{dest / video.name}"]
    result = run(*deep, env=env)
    rows = [r.split("\t") for r in result.lines]
    assert [r for r in rows if r[0] == "EXACT"] == [["EXACT", str(raw), str(moved / "shot.NEF")]], rows
    assert {r[1] for r in rows if r[0] == "REVIEW"} == {str(other)}
    assert "shares its file" in result.out
    assert {r[1] for r in rows if r[0] == "SKIPPED"} == {str(dest / "A.NEF"), str(dest / "A.jpg")}, rows
    assert all(r[2] for r in rows)
    assert before == (digest(card), digest(dest))
    assert run("history", env=env).out == receipts
    # Same length, different content and missing paired files stay in New.
    (moved / "shot.NEF.xmp").write_bytes(b"Z.NEF.xmp")
    incomplete = run(*deep, env=env)
    assert "EXACT" not in incomplete.out and "A.NEF.xmp differs" in incomplete.out
    (moved / "shot.NEF.xmp").write_bytes(xmp.read_bytes())
    (moved / "shot.jpg").unlink()
    incomplete = run(*deep, env=env)
    assert "EXACT" not in incomplete.out and "Missing A.jpg" in incomplete.out
    (moved / "shot.jpg").symlink_to(jpg)
    assert "EXACT" not in run(*deep, env=env).out
    extra = root / "extra"
    extra.mkdir()
    (extra / "test.jpg").write_bytes(b"test")
    assert str(extra / "test.jpg") in run(*deep, "--source", extra, env=env).out


def test_quick_copy_invalidations():
    root, env = workspace("verified receipt invalidation")
    source, dest = root / "in", root / "out"
    source.mkdir()
    for name in ("one.jpg", "one.xmp", "two.jpg", "three.jpg"):
        (source / name).write_bytes(name.encode())
    run("import", source, dest, env=env)
    quick = ("check-copies", source, "--quick")
    assert len(run(*quick, env=env).lines) == 3
    (source / "one.xmp").write_bytes(b"two.xmp")
    (dest / "two.jpg").write_bytes(b"one.jpg")
    (source / "three.jpg.xmp").write_bytes(b"new edit")
    assert not run(*quick, env=env).lines
    assert "EXACT" not in run("check-copies", source, dest, env=env).out


def test_deep_check_unrecorded_library():
    root, env = workspace("deep check")
    source, library, backup = root / "card", root / "library", root / "backup"
    source.mkdir()
    folder = library / "prior"
    folder.mkdir(parents=True)
    original = source / "FILE.JPG"
    picture(160, 100).save(original, exif=exif(1))
    (source / "FILE.JPG.xmp").write_bytes(b"sidecar")
    # A shared inode, a same-size impostor and an incompatible sidecar
    # must all be rejected before considering the intact independent copy.
    os.link(original, folder / "0-hardlink.jpg")
    (folder / "1-different.jpg").write_bytes(bytes(original.stat().st_size))
    shutil.copyfile(original, folder / "2-conflict.jpg")
    (folder / "2-conflict.JPG.xmp").write_bytes(b"other decision")
    existing = folder / "renamed.jpg"
    shutil.copyfile(original, existing)
    before = digest(source), digest(library)
    args = (source, library, "--backup", backup, "--name", "{seq_stored:3}-{original}")
    plain = run("import", "--dry-run", *args, env=env)
    assert len(plain.lines) == 2 and all(r.startswith("NEW\t") for r in plain.lines)
    plan = run("import", "--dry-run", *args, "--deep-check", env=env)
    sidecar = folder / "renamed.JPG.xmp"
    assert plan.lines == [f"SEEN\t{original}\t{existing}", f"NEW\t{source / 'FILE.JPG.xmp'}\t{sidecar}"], plan.lines
    assert "2 backup files" in plan.err
    assert before == (digest(source), digest(library))
    assert not backup.exists() and not pathlib.Path(env["SHADOWROOM_STATE_DIR"]).exists()
    assert run("import", *args, "--deep-check", env=env).lines == [str(sidecar)]
    assert sidecar.read_bytes() == b"sidecar" and (folder / "2-conflict.JPG.xmp").read_bytes() == b"other decision"
    assert (backup / "prior/renamed.jpg").read_bytes() == original.read_bytes()
    assert (backup / "prior/renamed.JPG.xmp").read_bytes() == b"sidecar"
    assert len(run("history", env=env).lines) == 2
    # Future plans reuse the verified receipt without requesting Deep Check.
    (backup / "prior/renamed.jpg").unlink()
    retry = run("import", "--dry-run", *args, env=env)
    assert all(line.startswith("SEEN\t") for line in retry.lines) and "1 backup files" in retry.err
    assert run("import", *args, env=env).lines == []
    assert (backup / "prior/renamed.jpg").read_bytes() == original.read_bytes()
    # A hard link from the backup path back to the library is only one
    # physical copy. Preserve the link and create an independent backup.
    (backup / "prior/renamed.jpg").unlink()
    os.link(existing, backup / "prior/renamed.jpg")
    assert run("import", *args, env=env).lines == []
    safer = backup / "prior/renamed-1.jpg"
    assert safer.read_bytes() == original.read_bytes() and not os.path.samefile(safer, existing)
    assert os.path.samefile(existing, backup / "prior/renamed.jpg")
    next_file = source / "next.png"
    picture(70, 70).save(next_file)
    assert run("import", *args, "--only", next_file, env=env).lines == [str(library / "001-next.png")]


def test_backup_plan_and_sequences():
    root, env = workspace("backup plan")
    card = root / "card"
    write_pair(card)
    second = root / "other card"
    second.mkdir()
    extra = second / "third.png"
    picture(80, 70).save(extra)
    skipped = second / "not selected.png"
    picture(80, 60).save(skipped)
    t = 1_800_000_000
    for path in card.iterdir():
        os.utime(path, (t, t))
    os.utime(extra, (t + 1, t + 1))
    os.utime(skipped, (t + 2, t + 2))
    before = digest(card), digest(second)
    library, backup, additional = root / "library", root / "backup", root / "other backup"
    args = (card, library, "--source", second, "--source", card, "--backup", backup, "--backup", additional,
            "--name", "{job}-{seq_session:2}-{seq_stored:3}-{seq_day:2}_{original}", "--job", "Trip",
            "--only", card / "a.JPG", extra)
    dry = run("import", "--dry-run", *args, env=env)
    rows = [line.split("\t") for line in dry.lines]
    assert len(rows) == 8 and all(row[0] == "NEW" for row in rows)
    assert not library.exists() and not backup.exists() and not pathlib.Path(env["SHADOWROOM_STATE_DIR"]).exists()
    assert run("history", env=env).lines == [] and not pathlib.Path(env["SHADOWROOM_STATE_DIR"]).exists()
    run("mark", 3, 1, "blue", card / "A.NEF", env=env)
    p = run("import", *args, env=env)
    assert "16 backup files" in p.err
    assert p.lines == [row[2] for row in rows]
    assert digest_names(library) == digest_names(backup) == digest_names(additional)
    assert (library / "Trip-01-001-01_A.NEF.xmp").read_bytes() == b"A.NEF.xmp"
    assert (library / "Trip-02-002-02_third.png").is_file()
    assert not list(library.glob("*not selected*"))
    assert f"3\t1\tblue\t{library / 'Trip-01-001-01_A.NEF'}" in run("list", "--labels", library, env=env).lines
    state = pathlib.Path(env["SHADOWROOM_STATE_DIR"])
    old = digest(state)
    again = run("import", "--dry-run", *args, env=env)
    assert [line.replace("SEEN\t", "NEW\t", 1) for line in again.lines] == dry.lines
    assert all(line.startswith("SEEN\t") for line in again.lines)
    logged = [line.split("\t") for line in run("history", 2, env=env).lines]
    assert len(logged) == 2 and all(len(row) == 5 and int(row[0]) > 0 and len(row[2]) == 64 for row in logged)
    assert digest(state) == old, "planning or history changed the state store"
    # A missing backup is repaired in place without copying a second primary or advancing counts.
    removed = backup / "Trip-01-001-01_A.JPG"
    removed.unlink()
    primary = digest(library)
    assert run("import", *args, env=env).lines == []
    assert removed.read_bytes() == (card / "a.JPG").read_bytes()
    assert digest(library) == primary
    assert run("import", second, library, "--name", "{seq}-{seq_stored}-{seq_day}", "--only", skipped, env=env).lines == [
        str(library / "1-3-3.png")]
    assert (digest(card), digest(second)) == before


def test_import_day_boundary_and_collision():
    root, env = workspace("overnight")
    card = root / "card"
    card.mkdir()
    for i, when in enumerate(["2026:12:31 23:50:01", "2027:01:01 02:59:59", "2027:01:01 03:00:00"]):
        details = exif(1)
        details.get_ifd(0x8769).update({0x9003: when, 0x9291: "23", 0x9011: "+05:30"})
        picture(70, 40, i).save(card / f"{i}.jpg", exif=details)
    dest, backup = root / "dest", root / "backup"
    (backup / "2026").mkdir(parents=True)
    conflict = backup / "2026/01-2026-230.jpg"
    conflict.write_bytes(b"existing backup")
    args = ("import", card, dest, "--backup", backup, "--folder", "{YYYY}", "--shoot-day", "--day-start", "3",
            "--name", "{seq_day:2}-{YYYY}-{subsec}")
    p = run(*args, env=env)
    assert p.lines == [str(dest / path) for path in ("2026/01-2026-230-1.jpg", "2026/02-2027-230.jpg", "2027/01-2027-230.jpg")], p.lines
    assert conflict.read_bytes() == b"existing backup"
    assert not run(*args, env=env).lines
    for path in p.lines:
        file = pathlib.Path(path)
        assert (backup / file.relative_to(dest)).read_bytes() == file.read_bytes()
    info = dict(r.split("\t") for r in run("info", card / "0.jpg", env=env).lines)
    assert info["offset"] == "+05:30" and info["subsecond"] == "23"
    for token in ("{seq_day:0}", "{seq_stored:19}", "{seq_day:}", "{seq:foo}", "{seq_session:1:2}", "{bad}", "x}"):
        run("import", card, root / "bad", "--name", token, env=env, ok=False)
    assert not (root / "bad").exists()


def test_import_safety_and_rollback():
    root, env = workspace("import safety")
    source, library = root / "card", root / "library"
    write_pair(source)
    before = digest(source)
    alias = root / "alias"
    alias.symlink_to(source)
    for options in [
        ("--backup", source / "inside"), ("--backup", library), ("--backup", alias / "inside"),
        ("--backup", library / "nested"), ("--video-folder", source / "videos"),
        ("--video-folder", "../videos"), ("--only",), ("--only", PHOTOS / "p.png"),
        ("--folder", "/escape"), ("--name", "../escape"),
    ]:
        run("import", source, library, *options, env=env, ok=False)
    assert not library.exists() and digest(source) == before
    library.mkdir()
    (library / "escape").symlink_to(source)
    run("import", source, library, "--folder", "escape/new", env=env, ok=False)
    assert not (source / "new").exists()
    run("list", source, env=env)
    store = pathlib.Path(env["SHADOWROOM_STATE_DIR"]) / "decisions.sqlite3"
    with sqlite3.connect(store) as db:
        db.execute("""CREATE TRIGGER injected BEFORE INSERT ON import_log
                    WHEN (SELECT count(*) FROM import_log)>0 BEGIN SELECT raise(ABORT,'injected failure'); END""")
    run("import", source, library, "--backup", root / "backup", env=env, ok=False)
    assert list(library.iterdir()) == [library / "escape"] and not (root / "backup").exists()
    with sqlite3.connect(store) as db:
        for table in ("imports", "import_log", "sequences"):
            assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (0,)
        db.execute("DROP TRIGGER injected")
    run("import", source, library, "--backup", root / "backup", "--name", "{seq_stored:3}", env=env)
    assert (library / "001.NEF").read_bytes() == b"A.NEF"
    assert digest(source) == before


def test_concurrent_sequence_and_resume():
    root, env = workspace("concurrent import")
    dest = root / "library"
    cards = [root / str(i) for i in range(4)]
    for i, card in enumerate(cards):
        card.mkdir()
        (card / "img.jpg").write_bytes(bytes([i]) * 4096)

    def ingest(card):
        return run("import", card, dest, "--backup", root / "backup", "--name", "{seq_stored:2}", env=env)
    with pool.ThreadPoolExecutor(4) as ex:
        copied = list(ex.map(ingest, cards))
    assert all(len(p.lines) == 1 for p in copied)
    assert {p.name for p in dest.iterdir()} == {"01.jpg", "02.jpg", "03.jpg", "04.jpg"}
    assert digest_names(dest) == digest_names(root / "backup")
    renamed = pathlib.Path(copied[0].lines[0])
    run("rename", renamed, "Renamed", env=env)
    assert str(dest / "Renamed.jpg") in run("history", env=env).out
    assert not ingest(cards[0]).lines
    assert len(list(dest.iterdir())) == 4


def test_sensor_only_dng():
    """A synthetic single-plane Bayer sensor with no preview or external samples."""
    root, env = workspace("sensor")
    y, x = np.mgrid[:180, :256]
    pixels = (128 + x * 8 + y * 5 + ((x // 20 + y // 20) % 2) * 800).astype("uint16")
    tags = [
        (271, "s", 0, "Shadowroom", False), (272, "s", 0, "Synthetic", False),
        (33421, "H", 2, (2, 2), False), (33422, "B", 4, (0, 1, 1, 2), False),
        (50706, "B", 4, (1, 4, 0, 0), False), (50707, "B", 4, (1, 1, 0, 0), False),
        (50708, "s", 0, "Shadowroom Synthetic", False), (50714, "H", 1, 0, False),
        (50717, "H", 1, 4095, False),
        (50721, "2i", 9, (1, 1, 0, 1, 0, 1, 0, 1, 1, 1, 0, 1, 0, 1, 0, 1, 1, 1), False),
        (50728, "2I", 3, (1, 1, 1, 1, 1, 1), False), (50778, "H", 1, 21, False),
    ]
    sensor = root / "sensor.dng"
    tifffile.imwrite(sensor, pixels, photometric=32803, metadata=None, extratags=tags)
    before = sensor.read_bytes()
    assert b"\xff\xd8\xff" not in before
    run("preview", sensor, root / "preview.png", 120, env=env)
    im = Image.open(root / "preview.png")
    assert im.size == (120, 84) and np.asarray(im.convert("L")).std() > 5
    info = dict(line.split("\t") for line in run("info", sensor, env=env).lines)
    assert (info["width"], info["height"], info["camera"]) == ("256", "180", "Synthetic")
    assert sensor.read_bytes() == before

    # Even a small camera JPEG wins over a decodable sensor at full zoom.
    # The original's dimensions and byte count still describe the DNG.
    camera = picture(192, 128, 5)
    sensor.write_bytes(before + jpeg(camera, quality=96))
    stored = sensor.read_bytes()
    info = dict(line.split("\t") for line in run("info", sensor, env=env).lines)
    assert (info["width"], info["height"], int(info["bytes"])) == ("256", "180", len(stored))
    run("preview", sensor, root / "zoom.png", 16384, env=env)
    with Image.open(root / "zoom.png") as shown:
        assert shown.size == camera.size
        near(shown.convert("RGB"), camera)
    assert sensor.read_bytes() == stored



def test_metadata_refresh_and_companions():
    root, env = workspace("metadata")
    folder = root / "photos"
    folder.mkdir()
    raw, jpg = folder / "Shot.NEF", folder / "shot.jpg"
    raw.write_bytes(b"synthetic RAW without sensor data")
    picture(480, 300).save(jpg, quality=92, exif=exif(1, "Test1"))
    (folder / "Shot.NEF.xmp").write_text('<x xmp:Rating="4" xmp:Label="Blue"/>')
    before = digest(folder)
    properties = dict(r.split("\t") for r in run("info", raw, env=env).lines)
    assert properties["companion"] == str(jpg)
    assert int(properties["bytes"]) == raw.stat().st_size
    assert int(properties["companion_bytes"]) == jpg.stat().st_size
    assert properties["sidecars"] == "1"
    assert int(properties["total_bytes"]) == sum(p.stat().st_size for p in folder.iterdir())
    assert properties["modified"].endswith(" UTC")
    assert (properties["width"], properties["height"], properties["dimensions_source"]) == ("480", "300", "companion")
    assert properties["taken"] == "2026-10-02 14:30:05"
    assert run("timeline", folder, env=env).lines[0].split("\t")[1:] == ["2026-10-02 14:30:05", str(raw)]
    plan = run("import", "--dry-run", folder, root / "library", "--name", "{camera}-{date}", env=env)
    assert len(plan.lines) == 3 and all("Test1-20261002." in row for row in plan.lines)
    run("preview", raw, root / "raw.png", 240, env=env)
    assert Image.open(root / "raw.png").size == (240, 150)
    info = dict(line.split("\t") for line in run("info", PHOTOS / "j.jxl", env=env).lines)
    assert (info["width"], info["height"]) == ("700", "500")
    assert "indexed\t2" in run("index", folder, env=env).lines
    assert "unchanged\t2" in run("index", folder, env=env).lines
    assert len(run("browse", folder, "--camera", "TEST1", env=env).lines) == 2
    assert len(run("cameras", folder, env=env).lines) == 2
    assert run("list", "--labels", folder, env=env).out.count("4\t0\tblue\t") == 2
    thumbs = run("thumbs", folder, root / "thumbs", 120, env=env).lines
    assert digest(folder) == before
    # Same length, exact same mtime, new inode and metadata. Both the JPEG
    # and the RAW depending on the companion must refresh.
    original = jpg.stat()
    replacement = root / "replacement.jpg"
    picture(480, 300).save(replacement, quality=92, exif=exif(1, "Test2"))
    assert replacement.stat().st_size == original.st_size
    os.utime(replacement, ns=(original.st_atime_ns, original.st_mtime_ns))
    replacement.replace(jpg)
    assert "indexed\t2" in run("index", folder, env=env).lines
    assert len(run("browse", folder, "--camera", "Test2", env=env).lines) == 2
    assert not run("browse", folder, "--camera", "Test1", env=env).lines
    assert set(thumbs).isdisjoint(run("thumbs", folder, root / "thumbs", 120, env=env).lines)
    # An unreadable companion should fall back to the embedded preview.
    raw.write_bytes((PHOTOS / "raw1.ARW").read_bytes())
    jpg.write_bytes(b"broken")
    run("preview", raw, root / "embedded.png", 200, env=env)
    assert Image.open(root / "embedded.png").size == (150, 200)


def test_video_groups_and_backup():
    root, env = workspace("video import")
    source, library, videos, backup = [root / name for name in ("card", "library", "videos", "backup")]
    source.mkdir()
    clip = source / "original.mp4"
    subprocess.run(["/usr/bin/ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                    "testsrc2=size=320x180:rate=10", "-t", "1", "-c:v", "mpeg4", "-threads", "1",
                    "-metadata", "creation_time=2025-05-10T12:13:14Z", str(clip)], check=True)
    shutil.copy(clip, source / "copy.MOV")
    (source / "original.LRV").write_bytes(b"video proxy")
    (source / "original.mp4.lrv").write_bytes(b"second proxy")
    picture(100, 80).save(source / "original.THM", "JPEG")
    picture(80, 40).save(source / "still.png")
    assert len(run("list", "--grouped", source, env=env).lines) == 3
    assert len(run("duplicates", source, env=env).lines) == 2
    for mode in ("time", "visual", "burst"):
        assert len(run("groups", source, mode, env=env).lines) == 2, mode
    before = digest(source)
    args = ("import", source, library, "--backup", backup, "--video-folder", videos,
            "--folder", "{YYYY}/{MM}", "--only", clip)
    assert len(run(*args, env=env).lines) == 4
    assert not library.exists()
    for name in ("original.mp4", "original.LRV", "original.mp4.lrv", "original.THM"):
        assert (videos / "2025/05" / name).read_bytes() == (source / name).read_bytes()
        assert (backup / "2025/05" / name).read_bytes() == (source / name).read_bytes()
    assert not run(*args, env=env).lines
    assert digest(source) == before
    run("import", source, library, "--skip-videos", env=env)
    assert [p.name for p in library.iterdir()] == ["still.png"]
    expected = {"original.mp4", "original.THM", "original.LRV", "original.mp4.lrv"}
    assert {pathlib.Path(r.split("\t")[1]).name for r in run("related", clip, env=env).lines} == expected
    exported = run("export", "--pairs", root / "export", clip, env=env)
    assert {pathlib.Path(r).name for r in exported.lines} == expected
    run("rename", clip, "Take", env=env)
    assert all((source / name.replace("original", "Take")).is_file() for name in expected)
    run("undo-move", "--expect", source / "Take.mp4", env=env)
    assert digest(source) == before
    # The camera-produced thumbnail works even if the clip cannot be decoded.
    clip.write_bytes(b"unavailable video codec")
    run("preview", clip, root / "thumbnail.png", 80, env=env)
    assert Image.open(root / "thumbnail.png").size == (80, 64)
    def thumb():
        rows = run("thumbs", source, root / "thumbs", 80, env=env).lines
        return next(pathlib.Path(r.split("\t")[0]) for r in rows if r.endswith("\t" + str(clip)))
    old_thumb = thumb()
    picture(80, 100).save(source / "original.THM", "JPEG")
    new_thumb = thumb()
    assert old_thumb != new_thumb and Image.open(new_thumb).size == (64, 80)
    run("thumbs", source, source / "bad-cache", 80, env=env, ok=False)
    assert not (source / "bad-cache").exists()
    other = root / "other.jpg"
    picture(96, 48).save(other)
    thm = source / "original.THM"
    thm.unlink()
    thm.symlink_to(other)
    run("preview", clip, root / "unexpected.png", 80, env=env, ok=False)
    assert not (root / "unexpected.png").exists()


def main():
    fixtures()
    before = digest(PHOTOS)
    tests = [(n, f) for n, f in globals().items() if n.startswith("test_")]
    if len(sys.argv) > 2:
        unknown = set(sys.argv[2:]) - {n for n, _ in tests}
        if unknown:
            sys.exit(f"Unknown tests {sorted(unknown)}")
        tests = [(n, f) for n, f in tests if n in sys.argv[2:]]
    failed = 0
    with pool.ThreadPoolExecutor(6) as ex:
        jobs = [(n, ex.submit(f)) for n, f in tests]
        for n, j in jobs:
            error = j.exception()
            if error is None:
                print("ok  ", n, flush=True)
            elif isinstance(error, SkipTest):
                print("skip", n, error, flush=True)
            else:
                failed += 1
                frame = traceback.extract_tb(error.__traceback__)[-1]
                print("FAIL", n, type(error).__name__, str(error)[:1500], "line", frame.lineno, frame.line, flush=True)
    if digest(PHOTOS) != before:
        failed += 1
        print("FAIL the photo folder changed")
    else:
        print("ok   the photo folder is untouched")
    sys.exit(1 if failed else 0)


try:
    main()
finally:
    shutil.rmtree(ROOT)
