"""Replay a mail patch and a technical diff without touching the base checkout."""
import contextlib
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch

REPLAY = runpy.run_path(str(Path(__file__).resolve().parents[1] / "upstream/verify.py"))


class PatchReplay(unittest.TestCase):
    def git(self, *args):
        return subprocess.check_output(["git", "-C", self.repo, "-c", "user.name=Test",
                                        "-c", "user.email=test@example.invalid",
                                        "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgSign=false",
                                        *args])

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.repo = self.root / "local" / "example"
        self.repo.mkdir(parents=True)
        self.git("init", "-q", "--template=")
        file = self.repo / "file"
        file.write_text("before\n")
        self.git("add", "file")
        self.git("commit", "-qm", "base")
        base = self.git("rev-parse", "HEAD").decode().strip()
        file.write_text("after\n")
        self.git("commit", "-qam", "topic")
        tree = self.git("rev-parse", "HEAD^{tree}").decode().strip()
        self.manifest = dict(base=base, tree=tree, patches=[dict(file="001.patch")])
        for group, diff in (("external", self.git("format-patch", "-1", "--stdout")),
                            ("downstream", self.git("diff", base, "HEAD"))):
            folder = self.root / group / "example"
            folder.mkdir(parents=True)
            (folder / "series.json").write_text(json.dumps(self.manifest))
            (folder / "001.patch").write_bytes(diff)
        file.write_text("unpublished\n")
        self.git("add", "file")

    def test_batch_does_not_use_callers_git_index(self):
        before = self.git("write-tree")
        head = self.git("rev-parse", "HEAD")
        output = io.StringIO()
        with patch.dict(os.environ, GIT_INDEX_FILE=str(self.repo / ".git/index")), \
                contextlib.redirect_stdout(output):
            REPLAY["verify_all"](self.root, self.root / "local", mail=True)
        self.assertIn("external: 1 series", output.getvalue())
        self.assertIn("downstream: 1 series", output.getvalue())
        self.assertEqual(self.git("write-tree"), before)
        self.assertEqual(self.git("rev-parse", "HEAD"), head)
        self.assertEqual((self.repo / "file").read_text(), "unpublished\n")

    def test_mail_mode_requires_mail_and_checks_tree(self):
        with self.assertRaisesRegex(ValueError, "expected a mail patch"):
            REPLAY["verify"](self.root / "downstream/example", self.repo, mail=True)
        folder = self.root / "external/example"
        self.manifest["tree"] = "0" * 40
        (folder / "series.json").write_text(json.dumps(self.manifest))
        with self.assertRaisesRegex(ValueError, "unexpected result tree"):
            REPLAY["verify"](folder, self.repo, mail=True)
