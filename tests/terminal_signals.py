"""Run with python3 tests/terminal_signals.py target/release/zz."""

import os
import signal
import subprocess
import sys
import tempfile
import termios
import time
import unittest

binary = os.path.abspath(sys.argv.pop(1))


class TerminalSignals(unittest.TestCase):
    def test_restore(self):
        with tempfile.NamedTemporaryFile() as source:
            for cmd in (["rb", "-q"], ["sb", "-q", source.name]):
                for sig in (signal.SIGINT, signal.SIGTERM):
                    for paused in (False, True):
                        with self.subTest(cmd=cmd[0], signal=sig, paused=paused):
                            self.check_signal(cmd, sig, paused)

    def check_signal(self, cmd, sig, paused):
        master, slave = os.openpty()
        try:
            original = termios.tcgetattr(slave)
            with subprocess.Popen(cmd, executable=binary, stdin=slave, stdout=slave) as child:
                try:
                    deadline = time.monotonic() + 3
                    while termios.tcgetattr(slave)[3] & termios.ICANON:
                        self.assertIsNone(child.poll())
                        self.assertLess(time.monotonic(), deadline, "never entered raw mode")
                        time.sleep(0.01)
                    if paused:
                        termios.tcflow(slave, termios.TCOOFF)
                    child.send_signal(sig)
                    self.assertEqual(child.wait(timeout=2), -sig)
                    restored = termios.tcgetattr(slave)
                    if sys.platform == "darwin":
                        # Darwin sets PENDIN when canonical mode returns.
                        restored[3] &= ~termios.PENDIN
                        original[3] &= ~termios.PENDIN
                    self.assertEqual(restored, original)
                finally:
                    if child.poll() is None:
                        child.kill()
        finally:
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    unittest.main()
