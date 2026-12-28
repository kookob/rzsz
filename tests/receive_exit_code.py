"""rz must not report success for an interrupted transfer.

Run with python3 tests/receive_exit_code.py RZ SZ (e.g. target/release/zz twice).
"""

import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import tempfile
import time
import unittest

receiver, sender = (str(Path(sys.argv.pop(1)).resolve()) for _ in range(2))

CANCEL = b"\x18" * 10 + b"\x08" * 10
ZFIN = b"**\x18B0800000000022d\r\x8a"
SIZE = 3_000_000


class ExitCode(unittest.TestCase):
    def setUp(self):
        for name in ("source", "dest"):
            directory = tempfile.TemporaryDirectory()
            self.addCleanup(directory.cleanup)
            setattr(self, name, Path(directory.name))
        (self.source / "first").write_bytes(b"first")
        (self.source / "big").write_bytes(os.urandom(SIZE))

    def transfer(self, interrupt=None):
        """Relay sz to rz. `interrupt` gets rz's end of the line mid-file."""
        ours_sz, theirs_sz = socket.socketpair()
        ours_rz, theirs_rz = socket.socketpair()
        with ours_sz, ours_rz, tempfile.TemporaryFile() as log:
            sz = subprocess.Popen(["sz", "-q", "first", "big"], executable=sender, cwd=self.source,
                                  stdin=theirs_sz, stdout=theirs_sz, stderr=subprocess.DEVNULL)
            rz = subprocess.Popen(["rz"], executable=receiver, cwd=self.dest,
                                  stdin=theirs_rz, stdout=theirs_rz, stderr=log)
            theirs_sz.close()
            theirs_rz.close()
            try:
                relayed = 0
                deadline = time.monotonic() + 20
                while rz.poll() is None and time.monotonic() < deadline:
                    for source in select.select([ours_sz, ours_rz], [], [], 0.1)[0]:
                        target = ours_rz if source is ours_sz else ours_sz
                        try:
                            data = source.recv(4096)
                            target.sendall(data)
                        except OSError:
                            data = b""
                        if source is ours_sz:
                            relayed += len(data)
                    if interrupt and relayed > SIZE // 3:
                        interrupt(ours_rz)
                        break
                status = rz.wait(timeout=20)
            finally:
                for process in (sz, rz):
                    process.kill()
                    process.wait()
            log.seek(0)
            return status, log.read()

    def test_complete(self):
        status, err = self.transfer()
        self.assertEqual(status, 0, err)
        for name in ("first", "big"):
            self.assertEqual((self.dest / name).read_bytes(), (self.source / name).read_bytes())

    def test_connection_closed(self):
        status, err = self.transfer(lambda line: line.close())
        self.assertEqual(status, 1, err)
        self.assertIn(b"error receiving big", err)
        self.assertLess((self.dest / "big").stat().st_size, SIZE)

    def test_cancelled(self):
        status, err = self.transfer(lambda line: line.sendall(CANCEL))
        self.assertEqual(status, 1, err)
        self.assertIn(b"error receiving big", err)

    def receive(self, data, close_output=False):
        with subprocess.Popen(["rz"], executable=receiver, cwd=self.dest, bufsize=0, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as rz:
            try:
                greeting = b""
                while greeting.count(b"**\x18B01") < 6:  # burst of 5, then tryz's own
                    chunk = rz.stdout.read(4096)
                    self.assertTrue(chunk, greeting)
                    greeting += chunk
                if close_output:
                    rz.stdout.close()
                rz.stdin.write(data)
                rz.stdin.close()
                return rz.wait(timeout=20), rz.stderr.read()
            finally:
                rz.kill()

    def test_cancelled_before_first_file(self):
        """E.g. the user dismissed the terminal's file dialog."""
        status, err = self.receive(CANCEL)
        self.assertEqual(status, 1, err)

    def test_sender_gone_after_zfin(self):
        """All files are in: a sender that does not wait for our ZFIN is fine."""
        status, err = self.receive(ZFIN, close_output=True)
        self.assertEqual(status, 0, err)


if __name__ == "__main__":
    unittest.main()
