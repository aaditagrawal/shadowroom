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
