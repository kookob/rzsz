"""What rz says around a transfer, on a terminal of its own.

Run with python3 tests/receive_messages.py RZ SZ (e.g. target/release/zz twice).
"""

import os
from pathlib import Path
import pty
import re
import select
import socket
import subprocess
import sys
import tempfile
import time
import unittest

receiver, sender = (str(Path(sys.argv.pop(1)).resolve()) for _ in range(2))

ZSKIP = b"**\x18B05"
ZRPOS = b"**\x18B09"


def screen(output):
    """The lines a terminal without ZModem shows: it prints our headers."""
    lines, column = [""], 0
    for token in re.findall(rb"\x1b\[K|[^\x00-\x09\x0b\x0c\x0e-\x1f]", output, re.S):
        if token == b"\x1b[K":
            lines[-1] = lines[-1][:column]
        elif token == b"\r":
            column = 0
        elif token == b"\n":
            lines.append("")
        else:
            lines[-1] = lines[-1][:column] + token.decode("latin-1") + lines[-1][column + 1:]
            column += 1
    return lines


class Messages(unittest.TestCase):
    def setUp(self):
        for name in ("source", "dest"):
            directory = tempfile.TemporaryDirectory()
            self.addCleanup(directory.cleanup)
            setattr(self, name, Path(directory.name))
        for name, size in (("small", 3), ("big", 200_000), ("new", 5000)):
            (self.source / name).write_bytes(os.urandom(size))

    def rz(self, *options):
        """Start rz on a new terminal; its master side."""
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        with os.fdopen(slave, "rb", buffering=0) as line:
            process = subprocess.Popen(["rz", *options], executable=receiver, cwd=self.dest,
                                       stdin=line, stdout=line, stderr=line, start_new_session=True)
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        return process, master

    def read(self, master, until=None):
        """What rz prints, until it is gone."""
        output, deadline = b"", time.monotonic() + 20
        while not (until and until in output):
            self.assertLess(time.monotonic(), deadline, output)
            if select.select([master], [], [], 0.1)[0]:
                try:
                    data = os.read(master, 65536)
                except OSError:
                    break
                if not data:
                    break
                output += data
        return output

    def transfer(self, send, receive=()):
        """`sz SEND` to `rz RECEIVE`: what rz put on the line, and both statuses."""
        process, master = self.rz(*receive)
        ours, theirs = socket.socketpair()
        with ours:
            with theirs:
                sz = subprocess.Popen(["sz", *send], executable=sender, cwd=self.source,
                                      stdin=theirs, stdout=theirs, stderr=subprocess.DEVNULL)
            self.addCleanup(sz.wait)
            self.addCleanup(sz.kill)
            output, deadline, open_ends = b"", time.monotonic() + 20, [master, ours]
            while master in open_ends:
                self.assertLess(time.monotonic(), deadline, output[-300:])
                for source in select.select(open_ends, [], [], 0.1)[0]:
                    try:
                        data = os.read(master, 65536) if source is master else ours.recv(1024)
                    except OSError:
                        data = b""
                    if not data:
                        open_ends.remove(source)
                    elif source is master:
                        output += data
                        try:
                            ours.sendall(data)
                        except OSError:
                            pass  # sz is done: these are rz's last words
                    else:
                        while data:
                            data = data[os.write(master, data):]
            return output, process.wait(timeout=20), sz.wait(timeout=20)

    def test_greeting(self):
        """iTerm2's usual trigger is `rz waiting to receive.\\*\\*B0100`, on one line."""
        process, master = self.rz()
        greeting = b"rz waiting to receive.**\x18B0100"
        output = self.read(master, until=b"B0100")
        self.assertTrue(output.startswith(greeting), output)

    def test_no_leftovers_on_the_line(self):
        """Ctrl+C in a terminal without ZModem, where all of it shows."""
        process, master = self.rz()
        output = self.read(master, until=b"B0100")
        time.sleep(0.3)
        os.write(master, b"\x03")
        lines = screen(output + self.read(master))
        self.assertEqual(lines[0], "rz: interrupted by user", lines)
        self.assertNotEqual(process.wait(timeout=20), 0)

    def test_protect(self):
        """Files we have are turned down before the sender starts on them."""
        for have in (["small"], ["big"], ["small", "big"], ["small", "big", "new"]):
            with self.subTest(have=have):
                for name in ("small", "big", "new"):
                    (self.dest / name).unlink(missing_ok=True)
                for name in have:
                    (self.dest / name).write_bytes(b"old")
                output, rz, sz = self.transfer(["small", "big", "new"], ["-p"])
                self.assertEqual((rz, sz), (0, 0), output[-300:])
                missing = [name for name in ("small", "big", "new") if name not in have]
                self.assertEqual((output.count(ZSKIP), output.count(ZRPOS)), (len(have), len(missing)))
                for name in have:
                    self.assertEqual((self.dest / name).read_bytes(), b"old")
                for name in missing:
                    self.assertEqual((self.dest / name).read_bytes(), (self.source / name).read_bytes())
                # During the session the terminal would swallow it.
                end = output.rindex(b"**\x18B")
                self.assertNotIn(b"skipped", output[:end])
                report = output[end:].decode("latin-1")
                for name in ("small", "big", "new"):
                    self.assertEqual(f"skipped (already exists): {name}\r\n" in report, name in have, report)
                    self.assertEqual(f"received: {name}\r\n" in report, name in missing, report)
                self.assertIn(f"Total {len(missing)} file(s): ", report)

    def test_option_values(self):
        """The value of an option we ignore is not a file to send."""
        for send in (["new", "--escape", "--binary", "--bufsize", "4096"], ["-t", "60", "new"],
                     ["-vt60", "new"], ["-w", "1024", "--", "new"]):
            with self.subTest(send=send):
                output, rz, sz = self.transfer(send, ["--timeout", "60", "-O", "-p"])
                self.assertEqual((rz, sz), (0, 0), output[-300:])
                self.assertEqual((self.dest / "new").read_bytes(), (self.source / "new").read_bytes())
                (self.dest / "new").unlink()


if __name__ == "__main__":
    unittest.main()
