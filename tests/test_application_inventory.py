"""The full image and laptop should agree without following links outside the disk."""
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from application_inventory import TREES, inventory


class ApplicationInventory(unittest.TestCase):
    def test_digests_cover_names_contents_exec_and_link_targets(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in reversed(TREES):
                folder = root / name
                folder.mkdir(parents=True)
                (folder / "link").symlink_to("/not-in-this-image")
                (folder / "example").write_bytes(b"app")
            first = inventory(root)
            self.assertTrue(all(row["entries"] == 2 for row in first.values()))
            folder = root / "usr/bin"
            path = folder / "example"
            path.write_bytes(b"new")
            self.assertNotEqual(inventory(root), first)
            path.write_bytes(b"app")
            path.chmod(0o755)
            self.assertNotEqual(inventory(root), first)
            path.chmod(0o644)
            renamed = path.rename(folder / "other")
            self.assertNotEqual(inventory(root), first)
            renamed.rename(path)
            self.assertEqual(inventory(root), first)
            link = folder / "link"
            link.unlink()
            link.symlink_to("example")
            self.assertNotEqual(inventory(root), first)
            path.unlink()
            link.unlink()
            with self.assertRaises(ValueError):
                inventory(root)
