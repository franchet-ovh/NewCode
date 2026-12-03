"""Image selection must not break CI during bootstrap or on fork PRs."""
import contextlib
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from urllib.error import HTTPError, URLError

import image


class Response(io.BytesIO):
    def __init__(self, value, headers=None):
        super().__init__(value)
        self.headers = headers or {}


class ImageTests(unittest.TestCase):
    def recipe(self, root):
        for name in image.INPUTS:
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)

    def test_tags_are_normalized_and_change_with_every_image_input(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.recipe(root)
            original = image.image_tag('Owner/NewCode', root)
            self.assertRegex(original, r'^ghcr.io/owner/newcode-ci:v1-[0-9a-f]{20}$')
            self.assertEqual(original, image.image_tag('owner/newcode', root))
            for name in image.INPUTS:
                path = root / name
                path.write_text(name + 'changed')
                self.assertNotEqual(original, image.image_tag('Owner/NewCode', root))
                path.write_text(name)

    def test_repository_identifiers_cannot_inject_registry_paths_or_output_lines(self):
        for repository in ['', 'owner/repo/extra', 'owner/repo\nimage=evil', 'https://github.com/owner/repo']:
            with self.assertRaises(ValueError):
                image.image_tag(repository)

    def manifest(self, architectures=('amd64', 'arm64')):
        return json.dumps({'schemaVersion': 2, 'manifests': [
            {'platform': {'os': 'linux', 'architecture': arch}} for arch in architectures]}).encode()

    def opener(self, body, digest=None):
        calls = []
        digest = digest or 'sha256:' + hashlib.sha256(body).hexdigest()
        def open_request(request, timeout):
            calls.append(request)
            self.assertEqual(timeout, 15)
            if len(calls) == 1:
                self.assertEqual(request.host, 'ghcr.io')
                self.assertIn('repository%3Afranchet-ovh%2Fnewcode-ci%3Apull', request.full_url)
                self.assertIsNone(request.get_header('Authorization'))
                return Response(b'{"token":"anonymous-pull-token"}')
            self.assertEqual(request.get_header('Authorization'), 'Bearer anonymous-pull-token')
            self.assertEqual(request.get_header('Accept'), image.ACCEPT)
            return Response(body, {'Docker-Content-Digest': digest})
        return open_request, calls

    def test_both_architectures_resolve_to_one_immutable_digest(self):
        body = self.manifest()
        opener, calls = self.opener(body)
        selected = image.resolve('franchet-ovh/NewCode', opener=opener)
        self.assertEqual(selected, 'ghcr.io/franchet-ovh/newcode-ci@sha256:' + hashlib.sha256(body).hexdigest())
        self.assertEqual(len(calls), 2)
        self.assertIn('/manifests/v1-', calls[1].full_url)

    def test_missing_private_or_unreachable_images_use_normal_setup(self):
        for error in [HTTPError('https://ghcr.io/token', code, 'unavailable', {}, None)
                      for code in (401, 403, 404, 429, 500)] + [URLError('network unavailable'), TimeoutError()]:
            def unavailable(*args, **kwargs):
                raise error
            with contextlib.redirect_stderr(io.StringIO()) as notice:
                self.assertEqual(image.resolve('franchet-ovh/NewCode', opener=unavailable), '')
            self.assertIn('normal tool installation', notice.getvalue())
            self.assertNotIn('anonymous-pull-token', notice.getvalue())

    def test_incomplete_corrupt_and_oversized_manifests_are_not_used(self):
        for body, digest in [(self.manifest(('amd64',)), None),
                             (self.manifest(), 'sha256:' + '0' * 64),
                             (b'not-json', None), (b'{}', None),
                             (b'x' * (1024 * 1024 + 1), None)]:
            opener, _ = self.opener(body, digest)
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(image.resolve('franchet-ovh/NewCode', opener=opener), '')


if __name__ == '__main__':
    unittest.main()
