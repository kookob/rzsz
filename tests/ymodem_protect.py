"""Run with python3 tests/ymodem_protect.py target/release/zz."""

import binascii
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import unittest

binary = str(Path(sys.argv.pop(1)).resolve())


def block(number, data):
    data = data.ljust(128, b"\0")
    crc = binascii.crc_hqx(data, 0)
    return bytes([1, number, 255 - number]) + data + crc.to_bytes(2, "big")


header = block(0, b"file\x003")
transfer = header + block(1, b"new") + b"\x04"
end = block(0, b"")


class Protect(unittest.TestCase):
    def receive(self, flags, data=transfer + end):
        return subprocess.run(["rb", *flags], executable=binary, cwd=self.file.parent,
                              input=data, capture_output=True, timeout=3)

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.file = Path(directory.name) / "file"

    def test_collision(self):
        for flags in (["-p"], ["--protect"], ["-qp"], ["-y", "-p"],
                      ["-O", "-p"], ["--timesync", "-p"], ["-D", "-p"]):
            with self.subTest(flags=flags):
                self.file.write_bytes(b"original")
                result = self.receive(flags)
                self.assertEqual(self.file.read_bytes(), b"original")
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, b"C\x18\x18")
                self.assertIn(b"file", result.stderr)

    def test_overwrite(self):
        for flags in ([], ["-y"], ["-p", "--overwrite"]):
            with self.subTest(flags=flags):
                self.file.write_bytes(b"original")
                result = self.receive(flags)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.file.read_bytes(), b"new")

    def test_create(self):
        result = self.receive(["-p"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, b"C\x06C\x06\x06C\x06")
        self.assertEqual(self.file.read_bytes(), b"new")

    def test_name_replaced_after_header(self):
        with subprocess.Popen(["rb", "-p"], executable=binary, cwd=self.file.parent,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, bufsize=0) as child:
            try:
                child.stdin.write(header)
                for byte in b"C\x06C":
                    self.assertTrue(select.select([child.stdout], [], [], 3)[0])
                    self.assertEqual(child.stdout.read(1), bytes([byte]))
                self.assertTrue(self.file.exists(), "header accepted before reservation")
                reserved = self.file.rename(self.file.with_name("reserved"))
                self.file.write_bytes(b"replacement")
                _, err = child.communicate(block(1, b"new") + b"\x04" + end, timeout=3)
                self.assertEqual(child.returncode, 0, err)
                self.assertEqual(reserved.read_bytes(), b"new")
                self.assertEqual(self.file.read_bytes(), b"replacement")
            finally:
                if child.poll() is None:
                    child.kill()

    def test_duplicate_in_batch(self):
        result = self.receive(["-p"], transfer + header + block(1, b"bad") + b"\x04" + end)
        self.assertEqual(self.file.read_bytes(), b"new")
        self.assertEqual(result.returncode, 1)
        self.assertTrue(result.stdout.endswith(b"C\x18\x18"))

    def test_dangling_symlink(self):
        target = self.file.with_name("missing")
        self.file.symlink_to(target)
        result = self.receive(["-p"])
        self.assertFalse(target.exists())
        self.assertEqual(result.returncode, 1)


if __name__ == "__main__":
    unittest.main()
