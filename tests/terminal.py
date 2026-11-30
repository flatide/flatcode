"""Drive the built flatcode binary on a Unix PTY. Uses only Python's standard library."""

import fcntl
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time


class Terminal:
    def __init__(self, binary, directory, *args):
        self.master, self.slave = pty.openpty()
        self.resize(24, 96)
        self.original = termios.tcgetattr(self.slave)
        self.pending = b""
        self.process = subprocess.Popen(
            [binary, *args], cwd=directory, stdin=self.slave, stdout=self.slave,
            stderr=self.slave, start_new_session=True,
            env={**os.environ, "TERM": "xterm-256color", "NO_COLOR": ""},
        )

    def resize(self, rows, cols):
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def expect(self, text):
        marker = text.encode()
        deadline = time.monotonic() + 5
        while marker not in self.pending:
            timeout = max(0, deadline - time.monotonic())
            if not select.select([self.master], [], [], timeout)[0]:
                raise AssertionError(f"missing {text!r} in {self.pending[-1500:]!r}")
            data = os.read(self.master, 65536)
            if not data:
                raise AssertionError(f"terminal closed before {text!r}")
            self.pending += data
        _, _, self.pending = self.pending.partition(marker)

    def send(self, keys):
        os.write(self.master, keys.encode())

    def paste(self, text):
        self.send("\x1b[200~" + text + "\x1b[201~")

    def exited(self):
        self.expect("\x1b[?1049l")
        assert self.process.wait(timeout=5) == 0
        assert termios.tcgetattr(self.slave) == self.original, "terminal attributes changed"

    def __enter__(self):
        return self

    def __exit__(self, *_):
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait()
        os.close(self.slave)
        os.close(self.master)


def standard_session(binary, directory):
    with Terminal(binary, directory, "--standard", "standard.tee") as t:
        t.expect("F1 Help")
        t.paste("if true then\r\nPRI")
        t.expect("Ln 2  Col 4")
        t.send("\t")
        t.expect("1/2  PRINT")
        t.send("\r")
        t.expect("Ln 2  Col 6")
        t.paste('("한글")\nend\n')
        t.expect("Ln 4  Col 1")
        t.send("\x0b")  # Ctrl+K checks the unsaved buffer
        t.expect("Syntax OK")
        t.send("\x1bOS")  # F4
        t.expect("Formatted")
        t.send("\x1a")  # undo formatting
        t.expect("F1 Help")
        t.send("\x19")  # redo formatting
        t.expect("F1 Help")
        t.send("\x11")  # quit with edits
        t.expect("Unsaved changes")
        t.send("\x1b")
        t.expect("F1 Help")
        t.resize(12, 72)
        t.process.send_signal(signal.SIGWINCH)
        t.expect("F1 Help")
        t.send("\x13")
        t.expect("Saved standard.tee")
        t.send("\x11")
        t.exited()
    assert (directory / "standard.tee").read_bytes() == 'if true then\n    PRINT("한글")\nend\n'.encode()


def vi_session(binary, directory):
    path = directory / "vi.tee"
    path.write_bytes('first="한글"\r\nname=2'.encode())
    with Terminal(binary, directory, "--vi", path.name) as t:
        t.expect("VI NORMAL")
        t.send("GA")
        t.expect("VI INSERT")
        t.send("+3")
        t.expect("Ln 2  Col 9")
        t.send(")")
        t.send("\x1b")
        t.expect("VI NORMAL")
        t.send("gg:check\r")
        t.expect("Ln 2  Col 9")
        t.expect("syntax error at 2:9")
        t.send("x:check\r")
        t.expect("Syntax OK")
        t.send(":wq\r")
        t.exited()
    assert path.read_bytes() == 'first="한글"\r\nname=2+3'.encode()


def debug_session(binary, directory):
    path = directory / "debug.tee"
    original = b'return 99\n'
    path.write_bytes(original)
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("F1 Help")
        t.send("\x01")  # select all, replace in memory only
        t.paste("x=4\nfunction twice(n) do\n    doubled=n*2\n    return doubled\nend\nresult=twice(x)\nPRINT(result)\nreturn result")
        t.expect("Ln 8")
        t.send("\x1b[18~")  # F7
        t.expect("Run finished | Output")
        t.expect("Result: 8")
        t.send("\x1b[19~")  # F8
        t.expect("line 1:1 (entry)")
        t.send("\x1b[B" * 5)
        t.expect("Ln 6  Col 1")
        t.send("\x1b[20~")  # F9, set a breakpoint while paused
        t.expect("6* ")
        t.send("c")
        t.expect("6*>")
        t.expect("line 6:1 (breakpoint)")
        t.send("\x1b[23~")  # F11, step into
        t.expect("line 3:5 (step)")
        t.expect("n = 4")
        t.send("\x1b[21~")  # F10, step over
        t.expect("line 4:5 (step)")
        t.expect("doubled = 8")
        t.send("o")
        t.expect("line 7:1 (step)")
        t.send("\t")
        t.expect("Debug paused | Output")
        t.send("c")
        t.expect("Debug finished | Output")
        t.expect("Debug session finished")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    assert path.read_bytes() == original


def stop_session(binary, directory):
    with Terminal(binary, directory, "--vi") as t:
        t.expect("VI NORMAL")
        t.send("i")
        t.expect("VI INSERT")
        t.paste('PRINT("wait" + "ing")\nSLEEP(60000)')
        t.expect("Ln 2")
        t.send("\x1b")
        t.expect("VI NORMAL")
        t.send(":run\r")
        t.expect("Run running | Output")
        t.expect("waiting")
        t.resize(10, 54)
        t.process.send_signal(signal.SIGWINCH)
        t.send("\x1b[24~")  # F12
        t.expect("Run stopped | Output")
        t.expect("Execution stopped")
        t.send("\x1b")
        t.expect("VI NORMAL")
        t.send(":q!\r")
        t.exited()


if __name__ == "__main__":
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/flatcode").resolve()
    with tempfile.TemporaryDirectory() as temp:
        standard_session(binary, Path(temp))
        vi_session(binary, Path(temp))
        debug_session(binary, Path(temp))
        stop_session(binary, Path(temp))
    print("Standard, vi, run/debug and stop terminal sessions passed.")
