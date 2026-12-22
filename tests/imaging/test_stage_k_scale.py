"""Focused checks of the K.1 evidence gate, without multi-terabyte I/O."""
import hashlib
from pathlib import Path
import tempfile
import unittest

import stage_k_scale as lab


class CompletedMapTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name)/"map"
        self.size = lab.SPAN + 4096
        self.body = ("# unearth image map v3\nsource source\noutput output\n"
                     f"start 0\nend {self.size}\npos {self.size}\n"
                     f"hash {'a'*64}\nhash {'b'*64}\n")

    def put(self, body):
        self.path.write_text(body+"checksum "+hashlib.sha256(body.encode()).hexdigest()+"\n")

    def test_complete_partial_final_span(self):
        self.put(self.body)
        self.assertEqual(lab.verify_checkpoint(self.path, self.size), 2)

    def test_reject_incomplete_or_unreadable_checkpoint(self):
        for body in (self.body.replace(f"pos {self.size}", "pos 0"),
                     self.body+"pos 0\n",
                     self.body.replace(f"hash {'b'*64}\n", ""),
                     self.body+"bad 0 4096\n",
                     self.body+"pending 0 ff\n",
                     self.body.replace("image map v3", "image map v2")):
            with self.subTest(body=body):
                self.put(body)
                with self.assertRaises(RuntimeError):
                    lab.verify_checkpoint(self.path, self.size)

    def test_reject_checksum_mismatch(self):
        self.put(self.body)
        self.path.write_text(self.path.read_text().replace("source source", "source other"))
        with self.assertRaisesRegex(RuntimeError, "checksum"):
            lab.verify_checkpoint(self.path, self.size)


if __name__ == "__main__":
    unittest.main()
