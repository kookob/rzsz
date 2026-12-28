"""Run with python3 tests/terminal_signals.py target/release/zz."""

import binascii
from concurrent.futures import ThreadPoolExecutor
import itertools
import os
import pty
import select
import signal
import subprocess
import sys
import tempfile
import termios
import time
import traceback
import unittest

binary = os.path.abspath(sys.argv.pop(1))

CANCEL = b"\x18" * 10 + b"\x08" * 10


def block(number, data):
    data = data.ljust(128, b"\0")
    return bytes([1, number, 255 - number]) + data + binascii.crc_hqx(data, 0).to_bytes(2, "big")


class TerminalSignals(unittest.TestCase):
    def test_restore(self):
        with tempfile.NamedTemporaryFile() as source, ThreadPoolExecutor(8) as pool:
            cases = itertools.product(
                (["rb", "-q"], ["sb", "-q", source.name]), (signal.SIGINT, signal.SIGTERM), (False, True)
            )
            for case, result in [(case, pool.submit(self.check_signal, *case)) for case in cases]:
                with self.subTest(cmd=case[0][0], signal=case[1], paused=case[2]):
                    result.result()

    def test_job_control(self):
        """On a controlling terminal, as a shell job."""
        for state in ("foreground", "stopped", "reclaimed"):
            with self.subTest(state=state):
                pid, master = pty.fork()
                if pid == 0:
                    status = 1
                    try:
                        self.act_as_shell(state)
                        status = 0
                    except BaseException:
                        traceback.print_exc()
                        sys.stderr.flush()
                    finally:
                        os._exit(status)
                output = b""
                try:
                    while True:
                        if not select.select([master], [], [], 0.05)[0]:
                            if state != "foreground":
                                os.write(master, b"x\n")  # the sender goes on
                            continue
                        data = os.read(master, 4096)
                        if not data:
                            break
                        output += data
                except OSError:  # Linux: EIO once the slave is closed
                    pass
                os.close(master)
                self.assertEqual(os.waitpid(pid, 0)[1], 0, output.decode(errors="replace"))

    def act_as_shell(self, state):
        signal.signal(signal.SIGTTOU, signal.SIG_IGN)

        def foreground_job():
            os.setpgid(0, 0)
            os.tcsetpgrp(0, os.getpid())
            signal.signal(signal.SIGTTOU, signal.SIG_DFL)

        expected = termios.tcgetattr(0)
        with subprocess.Popen(["rb", "-q"], executable=binary, preexec_fn=foreground_job) as job:
            try:
                self.wait_raw(0, job)
                if state == "stopped":
                    job.send_signal(signal.SIGSTOP)
                    os.waitpid(job.pid, os.WUNTRACED)
                if state == "reclaimed":
                    # E.g. the script that ran the job was killed with it.
                    job.send_signal(signal.SIGTERM)
                    time.sleep(0.3)
                if state != "foreground":
                    # The shell takes the terminal back with its own settings.
                    os.tcsetpgrp(0, os.getpgrp())
                    expected[3] &= ~termios.ECHO
                    termios.tcsetattr(0, termios.TCSANOW, expected)
                if state != "reclaimed":
                    job.send_signal(signal.SIGTERM)
                    job.send_signal(signal.SIGCONT)
                self.assertEqual(job.wait(timeout=5), -signal.SIGTERM)
                self.assert_attributes(0, expected)
            finally:
                if job.poll() is None:
                    job.kill()

    def test_killed_receiver_stops_sender(self):
        """The shell must not get the rest of the file as keystrokes."""
        def kill(master, child):
            child.send_signal(signal.SIGTERM)

        self.check_drained(["rz", "-q"], kill, -signal.SIGTERM)

    def test_failed_receiver_stops_sender(self):
        """Same if rb gives up by itself: here "file" is a directory."""
        def send_file(master, child):
            os.write(master, block(0, b"file\x003") + block(1, b"new"))

        self.check_drained(["rb", "-q"], send_file, 1)

    def check_drained(self, cmd, interrupt, status):
        master, slave = os.openpty()
        try:
            with tempfile.TemporaryDirectory() as cwd, subprocess.Popen(
                cmd, executable=binary, cwd=cwd, stdin=slave, stdout=slave, stderr=subprocess.DEVNULL
            ) as child:
                try:
                    os.mkdir(os.path.join(cwd, "file"))
                    self.wait_raw(slave, child)
                    interrupt(master, child)
                    output = b""
                    while CANCEL not in output:
                        self.assertTrue(select.select([master], [], [], 3)[0], "sender not cancelled")
                        output += os.read(master, 4096)
                    # Sent before the cancel arrived, over a slow link.
                    for _ in range(3):
                        time.sleep(0.7)
                        os.write(master, b"touch spilled\n" * 20)
                    self.assertEqual(child.wait(timeout=5), status)
                    self.assertTrue(termios.tcgetattr(slave)[3] & termios.ICANON)
                    self.assertFalse(select.select([slave], [], [], 0)[0], "input left for the shell")
                finally:
                    if child.poll() is None:
                        child.kill()
        finally:
            os.close(slave)
            os.close(master)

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
                    self.assertEqual(child.wait(timeout=5), -sig)
                    self.assert_attributes(slave, original)
                finally:
                    if child.poll() is None:
                        child.kill()
        finally:
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    unittest.main()
