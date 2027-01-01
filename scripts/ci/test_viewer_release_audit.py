#!/usr/bin/env python3
"""Regression checks for the viewer release audit. Run with python3 -I."""

from contextlib import redirect_stdout
import hashlib
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import viewer_release_audit as viewer  # noqa: E402


class ViewerReleaseAudit(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.attribution = b"Icon source: crates/viewport/src/app_icon.rs\n"
        (self.root / "ATTRIBUTION.md").write_bytes(self.attribution)

    def failures(self, data):
        with redirect_stdout(io.StringIO()):
            found = viewer.audit(data, str(self.root), "/home/build", "/tmp/viewer-target")
        return {name: count for name, count, _ in found}

    def test_only_one_complete_document_accounts_for_its_own_paths(self):
        self.assertEqual(self.failures(b"PE\0" + self.attribution), {})
        self.assertEqual(self.failures(self.attribution * 2), {"crates_rs": 1})
        self.assertEqual(self.failures(self.attribution[1:]), {"crates_rs": 1})
        self.assertEqual(self.failures(self.attribution + b"crates/viewport/src/app_icon.rs"), {"crates_rs": 1})

    def test_punctuation_crate_prefix_and_long_paths_are_not_exceptions(self):
        for prefix in (b"(", b":", b"\x60", b""):
            path = prefix + b"crates\\cadmpeg-codec-extra\\src\\" + b"subdir/" * 20 + b"code.rs"
            self.assertEqual(self.failures(path), {"crates_rs": 1})

    def test_registry_requires_the_exact_digest(self):
        doc = viewer.DIALECTS_START + b"\n# crates/cadmpeg-asm/src/sat.rs:115-118).\n"
        with patch.object(viewer, "DIALECTS_SIZE", len(doc)), patch.object(
            viewer, "DIALECTS_SHA256", hashlib.sha256(doc).hexdigest()
        ):
            self.assertEqual(self.failures(b"PE" + doc + self.attribution), {})
            self.assertEqual(self.failures(viewer.DIALECTS_START + b"truncated\0" + doc), {})
            self.assertEqual(self.failures(doc + doc), {"crates_rs": 1})
            self.assertEqual(self.failures(doc[:-1] + b"!"), {"crates_rs": 1})
            self.assertEqual(self.failures(doc + b"crates/cadmpeg-asm/src/sat.rs"), {"crates_rs": 1})

    def test_other_markers_are_checked_even_in_documentation(self):
        payload = self.attribution + b"/home/build /tmp/viewer-target apps/bom-viewer/src/ BomDesktop sop_STUDIO"
        (self.root / "ATTRIBUTION.md").write_bytes(payload)
        self.assertEqual(self.failures(payload), {
            "home_dir": 1, "target_dir": 1, "bom_viewer_src": 1, "obf_app_id": 1, "sop_studio": 1,
        })


if __name__ == "__main__":
    unittest.main()
