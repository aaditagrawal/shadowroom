"""Release metadata is taken from the desktop and all components are pinned."""

import importlib.util
import shutil
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "metadata", ROOT / "scripts/release-metadata.py"
)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Could not load scripts/release-metadata.py")
metadata = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(metadata)


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)
        paths = list(metadata.LOCKS)
        for name in ("desktop", "engine", "remote", "mcp"):
            paths.extend([f"{name}-blood/package.blood", f"{name}-blood/build.sh"])
        for relative in paths:
            path = self.base / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / relative, path)

    def test_release_tag_and_archive(self):
        version = metadata.check_release(self.base)
        self.assertEqual(metadata.check_release(self.base, f"v{version}"), version)
        with self.assertRaisesRegex(SystemExit, "Release tag"):
            metadata.check_release(self.base, "v999.9.9")

    def test_changed_and_missing_locks(self):
        for name in metadata.LOCKS:
            with self.subTest(name=name):
                path = self.base / name
                path.write_bytes(path.read_bytes() + b"\n")
                with self.assertRaisesRegex(SystemExit, name):
                    metadata.check_release(self.base)
                path.unlink()
                with self.assertRaisesRegex(SystemExit, name):
                    metadata.check_release(self.base)
                shutil.copyfile(ROOT / name, path)

    def test_wrong_program(self):
        (self.base / "mcp-blood/package.blood").write_text('Package { entry: "bogus" }')
        with self.assertRaisesRegex(SystemExit, "mcp"):
            metadata.check_release(self.base)


if __name__ == "__main__":
    unittest.main()
