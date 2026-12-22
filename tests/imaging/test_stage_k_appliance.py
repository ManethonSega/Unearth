"""Focused fixture and command-plan tests; never boot a VM."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
import stage_k_appliance as lab


class AppliancePlanTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.folder = self.root/"lab"
        self.iso = self.root/"dummy.iso"
        self.iso.write_bytes(b"not an ISO")
        with contextlib.redirect_stdout(io.StringIO()):
            lab.prepare(self.folder)

    def test_capacity_identity_and_source(self):
        manifest = json.loads((self.folder/"manifest.json").read_text())
        self.assertEqual(len(manifest["members"]), 11)
        self.assertEqual(len({d["wwn"] for d in manifest["members"]}), 11)
        for d in manifest["members"]:
            file = self.folder/d["path"]
            self.assertEqual(file.stat().st_size, lab.MEMBER)
            self.assertLessEqual(file.stat().st_blocks*512, lab.MIB)
        with contextlib.redirect_stdout(io.StringIO()):
            lab.verify_source(self.folder)
        source = self.folder/"source.raw"
        source.chmod(0o600)
        with source.open("r+b") as handle:
            handle.write(b"changed")
        with self.assertRaises(RuntimeError):
            lab.verify_source(self.folder)

    def test_commands_are_isolated_and_source_read_only(self):
        # Generation only; CLI refuses the dummy ISO before emitting commands.
        with contextlib.redirect_stderr(io.StringIO()):
            result = lab.commands(self.folder, self.iso)
        install, appliance = result["install"], result["appliance"]
        self.assertEqual(install.count("-drive"), 2)
        self.assertEqual(appliance.count("-drive"), 13)
        self.assertFalse(any("member" in a or "source.raw" in a for a in install))
        self.assertEqual(sum("source.raw" in a and "readonly=on" in a for a in appliance), 1)
        self.assertIn("restrict=on", " ".join(appliance))
        self.assertIn("-enable-kvm", appliance)
        # A symlink in place of a data member must not be used by QEMU.
        member = self.folder/"member01.raw"
        member.unlink()
        member.symlink_to(self.folder/"member02.raw")
        with self.assertRaises(ValueError), contextlib.redirect_stderr(io.StringIO()):
            lab.commands(self.folder, self.iso)

    def test_invalid_iso_blocks_preflight(self):
        with contextlib.redirect_stdout(io.StringIO()) as log:
            self.assertFalse(lab.check_host(self.root, self.iso))
        self.assertIn("installation ISO does not match pinned official SHA-256",
                      json.loads(log.getvalue())["blocked"])


if __name__ == "__main__":
    unittest.main()
