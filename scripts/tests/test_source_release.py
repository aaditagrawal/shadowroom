"""Release boundaries shared by the Linux desktop and the Fedora source packager."""

import hashlib
import re
import subprocess
import tarfile
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[2]
APP = "shadowroom"
BUILDER = ROOT / "scripts/blood-native/archive"


class SourceRelease(unittest.TestCase):
    def test_archive_round_trip(self):
        with TemporaryDirectory() as tmp:
            base = Path(tmp)
            first, second = base / "first.tar.xz", base / "second.tar.xz"
            subprocess.run([BUILDER, first], check=True, stdout=subprocess.PIPE)
            with tarfile.open(first) as bundle:
                names = set()
                for member in bundle.getmembers():
                    self.assertTrue(member.isdir() or member.isfile())
                    path = Path(member.name)
                    self.assertEqual(path.parts[0], APP + "-blood")
                    self.assertFalse(
                        set(path.parts)
                        & {
                            "..",
                            ".git",
                            "target",
                            ".local",
                            ".venv",
                            ".blood",
                            ".cargo",
                            "__pycache__",
                            "dist",
                        }
                    )
                    self.assertNotIn(path.name, {"Cargo.toml", "Cargo.lock"})
                    self.assertNotIn(
                        path.suffix, {".c", ".cc", ".cpp", ".rs", ".so", ".o", ".a", ".rpm", ".pyc"}
                    )
                    self.assertNotIn(member.name, names)
                    names.add(member.name)
                bundle.extractall(base, filter="data")
            root = base / (APP + "-blood")
            for doc in root.rglob("*.md"):
                for link in re.findall(r"\]\(([^) ]+)\)", doc.read_text()):
                    loc = urlsplit(link)
                    if loc.scheme or not loc.path:
                        continue
                    target = (doc.parent / unquote(loc.path)).resolve()
                    self.assertTrue(target.is_relative_to(root) and target.exists(), (doc, link))
            for rel in (
                "Makefile",
                "scripts/blood-native/linux-input.patch",
                "scripts/blood-native/desktop-input",
                "scripts/blood-native/desktop.lock",
                "scripts/blood-native/live",
                "scripts/blood-native/workflows",
                "scripts/blood-native/verify",
                "scripts/audit-blood.py",
                "scripts/benchmark-builds.py",
            ):
                self.assertTrue((root / rel).is_file(), rel)
            for part in ("desktop", "engine", "remote", "mcp"):
                self.assertTrue((root / (part + "-blood") / "package.blood").is_file())
            for rel in [
                "CHANGELOG.md",
                "docs/FEEDBACK.md",
                "docs/BLOOD.md",
                "docs/BUILD.md",
                "scripts/blood-native/launcher/main.blood",
                "scripts/blood-native/renderer/adapter/src/input_host.blood",
                "scripts/blood-native/renderer/adapter/src/adapter.blood",
                "engine-blood/sqlite/sqlite.blood",
                "engine-blood/codec_still.blood",
                "engine-blood/tests/jpeg/420-restart.jpg",
                "engine-blood/tests/jpeg/gray-progressive.jpg",
                "assets/icons/LICENSE",
                "assets/icons/shadowroom/undo.svg",
                "agent/main.blood",
                "assets/controls/creator-micro.shortcuts.json",
                "scripts/build-agent.sh",
                "scripts/blood-native/test-controller.py",
                "desktop-blood/tests/ui-workflows",
                "desktop-blood/tests/test_workflows.py",
            ]:
                original = ROOT / rel
                copy = root / rel
                self.assertEqual(copy.read_bytes(), original.read_bytes())
            subprocess.run(
                ["uv", "run", "--no-project", "python", "desktop-blood/gen_assets.py"],
                cwd=root,
                check=True,
            )
            self.assertEqual(
                (root / "desktop-blood/icons.blood").read_bytes(),
                (ROOT / "desktop-blood/icons.blood").read_bytes(),
            )
            # Verify a clean archive can reproduce itself even after a build.
            (root / "target").mkdir()
            (root / "target/test").write_bytes(b"not package data")
            subprocess.run(
                [root / "scripts/blood-native/archive", second],
                cwd=root,
                check=True,
                stdout=subprocess.PIPE,
            )
            self.assertEqual(
                hashlib.sha256(first.read_bytes()).digest(),
                hashlib.sha256(second.read_bytes()).digest(),
            )

    def test_no_existing_output_is_replaced(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "existing"
            path.write_bytes(b"original")
            link = path.with_suffix(".link")
            link.symlink_to(path)
            for output in (path, link):
                result = subprocess.run(
                    [BUILDER, output], check=False, capture_output=True
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(output.read_bytes(), b"original")
            self.assertTrue(link.is_symlink())
