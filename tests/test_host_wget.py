"""Exercise the Fedora host wrapper without external transfers."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

WRAPPER = Path(__file__).resolve().parents[1] / "scripts/host-bin/wget"
URL = "https://example.invalid/releases/a.tar.xz"


class HostWget(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.base = Path(directory.name)
        self.output = self.base / "path with spaces" / "source.tar.tmp"
        self.output.parent.mkdir()
        self.output.write_bytes(b"partial")
        self.name = str(self.base / "other" / ".." / self.output.parent.name / self.output.name)
        self.args = [URL, "--continue", "-O", self.name]
        self.wrapper = self.tool("wrapper", WRAPPER.read_text().replace("/usr/bin/wget", "fake-wget"))
        self.tool("fake-wget", """#!/bin/sh
printf '%s\\n' "$@" > wget.args
exit "$WGET_RESULT"
""")
        self.tool("curl", """#!/bin/sh
printf '%s\\n' "$@" > curl.args
while [ "$1" != --output ]; do shift || exit 99; done
if [ "$CURL_RESULT" != empty ]; then printf replacement > "$2"; else exit 0; fi
exit "$CURL_RESULT"
""")

    def tool(self, name, text):
        path = self.base / name
        path.write_text(text)
        path.chmod(0o755)
        return path

    def invoke(self, wget, curl=0, args=None):
        env = dict(os.environ, PATH=f"{self.base}:/usr/bin:/bin",
                   WGET_RESULT=str(wget), CURL_RESULT=str(curl))
        result = subprocess.run([self.wrapper, *(args or self.args)], cwd=self.base,
                                env=env, capture_output=True)
        self.assertEqual(list(self.output.parent.iterdir()), [self.output])
        return result.returncode

    def test_only_network_errors_on_cookbook_https_downloads(self):
        for code in [0, 1, 2, 3, 6, 7, 8]:
            self.assertEqual(self.invoke(code), code)
        for args in [[URL], ["http://example.invalid", *self.args[1:]],
                     [*self.args, "--quiet"], [URL, "-O", self.name]]:
            self.assertEqual(self.invoke(5, args=args), 5)
        self.assertFalse((self.base / "curl.args").exists())
        self.assertEqual(self.output.read_bytes(), b"partial")

    def test_network_and_tls_failures_replace_partial_after_success(self):
        for code in (4, 5):
            self.assertEqual(self.invoke(code), 0)
            self.assertEqual((self.base / "wget.args").read_text().splitlines(),
                             self.args[:-1] + [str(self.output)])
            args = (self.base / "curl.args").read_text().splitlines()
            self.assertEqual(args[:5], ["--disable", "--proto", "=https", "--proto-redir", "=https"])
            self.assertEqual(args[-2:], ["--", URL])
            self.assertNotIn("-k", args)
            self.assertIn("--retry-all-errors", args)
            self.assertEqual(self.output.read_bytes(), b"replacement")

    def test_success_without_an_archive_retries_the_same_url(self):
        for initial in (None, b""):
            with self.subTest(initial=initial):
                if initial is None:
                    self.output.unlink()
                else:
                    self.output.write_bytes(initial)
                self.assertEqual(self.invoke(0), 0)
                self.assertEqual(self.output.read_bytes(), b"replacement")
                self.assertEqual((self.base / "curl.args").read_text().splitlines()[-1], URL)

    def test_empty_fallback_cannot_replace_a_partial_download(self):
        self.assertEqual(self.invoke(4, "empty"), 4)
        self.assertEqual(self.output.read_bytes(), b"partial")

    def test_failed_fallback_retains_the_original_partial_file(self):
        self.assertEqual(self.invoke(5, 35), 35)
        self.assertEqual(self.output.read_bytes(), b"partial")

