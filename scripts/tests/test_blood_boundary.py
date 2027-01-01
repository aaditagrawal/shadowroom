"""Guard the application language boundary without banning build tooling."""

import importlib.util
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "audit_blood", Path(__file__).resolve().parents[1] / "audit-blood.py"
)
audit = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(audit)


class BloodBoundary(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        for path in audit.INTEROP:
            self.put(path)
        for relative in audit.PARTS.values():
            self.put(f"{relative}/main.blood")
            manifest = Path(relative) / "package.blood"
            self.put(manifest, (audit.ROOT / manifest).read_text())

    def put(self, name, data=""):
        path = self.root / name
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_text(data)
        return path

    def test_tooling_and_private_sqlite_input(self):
        for path in audit.SUPPORT:
            self.put(path)
        packages = audit.source_report(self.root)
        for name, package in packages.items():
            expected = [audit.SQLITE] if name in {"engine", "inspector"} else []
            self.assertEqual(package["external_c_sources"], expected)

    def test_no_new_runtime_scripts_native_objects_or_legacy_sources(self):
        for name in (
            "engine-blood/runtime.py",
            "desktop-blood/host.sh",
            "desktop-blood/host.c",
            "remote-blood/picture/plugin.so",
            "src/legacy.rs",
            "src/legacy.jpg",
            "engine-blood/tests/jpeg/unexpected.jpg",
            "scripts/blood-native/renderer/bridge.cpp",
            "scripts/blood-native/input.patch",
        ):
            with self.subTest(name=name):
                path = self.put(name)
                with self.assertRaisesRegex(SystemExit, "Unexpected"):
                    audit.source_report(self.root)
                path.unlink()

    def test_no_additional_sources_in_manifests(self):
        self.put("agent/package.blood", 'Package { ffi: Ffi { c_sources: ["helper.c"] } }')
        with self.assertRaisesRegex(SystemExit, "Unexpected native sources"):
            audit.source_report(self.root)
