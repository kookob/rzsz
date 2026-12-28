"""Run with python3 tests/terminal_signals.py target/release/zz."""

import os
import pty
import signal
import subprocess
import sys
import tempfile
import termios
import time
import traceback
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

    def test_job_control(self):
        """On a controlling terminal, as a shell job: foreground, then stopped."""
        for stopped in (False, True):
            with self.subTest(stopped=stopped):
                pid, master = pty.fork()
                if pid == 0:
                    status = 1
                    try:
                        self.act_as_shell(stopped)
                        status = 0
                    except BaseException:
                        traceback.print_exc()
                        sys.stderr.flush()
                    finally:
                        os._exit(status)
                output = b""
                try:
                    while data := os.read(master, 4096):
                        output += data
                except OSError:  # Linux: EIO once the slave is closed
                    pass
                os.close(master)
                self.assertEqual(os.waitpid(pid, 0)[1], 0, output.decode(errors="replace"))

    def act_as_shell(self, stopped):
        signal.signal(signal.SIGTTOU, signal.SIG_IGN)

        def foreground_job():
            os.setpgid(0, 0)
            os.tcsetpgrp(0, os.getpid())
            signal.signal(signal.SIGTTOU, signal.SIG_DFL)

        expected = termios.tcgetattr(0)
        with subprocess.Popen(["rb", "-q"], executable=binary, preexec_fn=foreground_job) as job:
            try:
                self.wait_raw(0, job)
                if stopped:
                    # The shell takes the terminal back with its own settings.
                    job.send_signal(signal.SIGSTOP)
                    os.waitpid(job.pid, os.WUNTRACED)
                    os.tcsetpgrp(0, os.getpgrp())
                    expected[3] &= ~termios.ECHO
                    termios.tcsetattr(0, termios.TCSANOW, expected)
                job.send_signal(signal.SIGTERM)
                job.send_signal(signal.SIGCONT)
                self.assertEqual(job.wait(timeout=2), -signal.SIGTERM)
                self.assert_attributes(0, expected)
            finally:
                if job.poll() is None:
                    job.kill()

    def wait_raw(self, tty, child):
        deadline = time.monotonic() + 3
        while termios.tcgetattr(tty)[3] & termios.ICANON:
            self.assertIsNone(child.poll())
            self.assertLess(time.monotonic(), deadline, "never entered raw mode")
            time.sleep(0.01)

    def assert_attributes(self, tty, expected):
        actual = termios.tcgetattr(tty)
        if sys.platform == "darwin":
            # Darwin sets PENDIN when canonical mode returns.
            actual[3] &= ~termios.PENDIN
            expected[3] &= ~termios.PENDIN
        self.assertEqual(actual, expected)

    def check_signal(self, cmd, sig, paused):
        master, slave = os.openpty()
        try:
            original = termios.tcgetattr(slave)
            with subprocess.Popen(cmd, executable=binary, stdin=slave, stdout=slave) as child:
                try:
                    self.wait_raw(slave, child)
                    if paused:
                        termios.tcflow(slave, termios.TCOOFF)
                    child.send_signal(sig)
                    self.assertEqual(child.wait(timeout=2), -sig)
                    self.assert_attributes(slave, original)
                finally:
                    if child.poll() is None:
                        child.kill()
        finally:
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    unittest.main()
