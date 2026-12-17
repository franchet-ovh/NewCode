"""CI uses one immutable public image without custom image publication."""
import contextlib
import io
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import image


class ImageTests(unittest.TestCase):
    def test_configuration_emits_the_pin_for_jobs_and_reuse_evidence(self):
        self.assertRegex(image.IMAGE, r'^docker.io/joseluisq/rust-linux-darwin-builder:1\.89@sha256:[0-9a-f]{64}$')
        with tempfile.TemporaryDirectory() as directory:
            output, summary = Path(directory) / 'output', Path(directory) / 'summary'
            with patch.dict(os.environ, GITHUB_OUTPUT=str(output), GITHUB_STEP_SUMMARY=str(summary)), \
                 patch('sys.argv', ['image.py', 'resolve']), contextlib.redirect_stdout(io.StringIO()) as log:
                image.main()
            self.assertEqual(log.getvalue().strip(), image.IMAGE)
            self.assertEqual(output.read_text(), f'image={image.IMAGE}\n')
            self.assertIn('compile-only', summary.read_text())
            self.assertIn(image.RUST_VERSION, summary.read_text())


if __name__ == '__main__':
    unittest.main()
