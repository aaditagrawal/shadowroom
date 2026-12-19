"""Check the links people use to navigate the illustrated guide."""

import importlib.util
import io
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "check_docs", Path(__file__).resolve().parents[1] / "check-docs.py"
)
docs = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(docs)


class GuideLinks(unittest.TestCase):
    def test_stale_guide_and_broken_offline_links(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            guide = root / "docs" / "guide"
            guide.mkdir(parents=True)
            (root / "scripts").mkdir()
            (root / "packaging").mkdir()
            for path in (
                "README.md",
                "CONTRIBUTING.md",
                "THIRD_PARTY_NOTICES.md",
                "scripts/build-guide.ts",
                "scripts/guide.ts",
                "scripts/guide-template.html",
                "scripts/guide-exercises.html",
                "packaging/shadowroom.svg",
            ):
                (root / path).touch()
            (guide / "import.md").write_text("# Import")
            (guide / "index.html").write_text(
                f"<!-- Input SHA-256 {docs.guide_digest(root)} -->\n"
                '<a href="#import">Import</a><div id="import"></div>'
            )
            errors = io.StringIO()
            with (
                patch.object(docs, "__file__", str(root / "scripts" / "check-docs.py")),
                redirect_stdout(io.StringIO()),
                redirect_stderr(errors),
            ):
                self.assertFalse(docs.main())
                (guide / "import.md").write_text("# Copy")
                with (guide / "index.html").open("a") as page:
                    page.write('\n<a href="#removed">Broken</a>')
                self.assertTrue(docs.main())
            self.assertIn("Stale offline guide", errors.getvalue())
            self.assertIn("missing heading: #removed", errors.getvalue())

    def test_fragments_in_the_current_page_and_in_another_guide(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            guide = root / "docs" / "guide"
            guide.mkdir(parents=True)
            (root / "THIRD_PARTY_NOTICES.md").touch()
            (root / "CONTRIBUTING.md").touch()
            (root / "README.md").write_text(
                "[Restore](docs/guide/cleanup.md#restore-1)"
            )
            (guide / "cleanup.md").write_text(
                "[Jump](#2-choose-two-keepers)\n## 2. Choose two keepers\n"
                "### Restore\n### Restore\n[Missing](#not-a-heading)\n"
            )
            errors = io.StringIO()
            with (
                patch.object(docs, "__file__", str(root / "scripts" / "check-docs.py")),
                redirect_stdout(io.StringIO()),
                redirect_stderr(errors),
            ):
                self.assertTrue(docs.main())
            self.assertEqual(
                errors.getvalue().splitlines(),
                ["docs/guide/cleanup.md:5: missing heading: #not-a-heading"],
            )
