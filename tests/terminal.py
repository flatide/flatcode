"""Drive the built flatcode binary on a Unix PTY. Uses only Python's standard library."""

import fcntl
import os
from pathlib import Path
import pty
import select
import shlex
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time


class Terminal:
    def __init__(self, binary, directory, *args, env=None):
        self.master, self.slave = pty.openpty()
        self.resize(24, 96)
        self.original = termios.tcgetattr(self.slave)
        self.pending = b""
        self.process = subprocess.Popen(
            [binary, *args], cwd=directory, stdin=self.slave, stdout=self.slave,
            stderr=self.slave, start_new_session=True,
            env={**os.environ, "TERM": "xterm-256color", "NO_COLOR": "", **(env or {})},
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
        before, _, self.pending = self.pending.partition(marker)
        return before

    def send(self, keys):
        os.write(self.master, keys.encode())

    def paste(self, text):
        self.send("\x1b[200~" + text + "\x1b[201~")

    def wheel(self, direction, column, row, modifiers=0):
        """Send a wheel report with one-based outer terminal coordinates."""
        button = {"up": 64, "down": 65}[direction] | modifiers
        self.send(f"\x1b[<{button};{column};{row}M")

    def exited(self):
        cleanup = self.expect("\x1b[?1049l")
        assert b"\x1b[?1000l" in cleanup and b"\x1b[?1006l" in cleanup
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
        setup = t.expect("F1 Help")
        assert b"\x1b[?1000h" in setup and b"\x1b[?1006h" in setup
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


def vi_count_session(binary, directory):
    path = directory / "vi-counts.tee"
    lines = [f"v{n:02} = {n}".encode() for n in range(1, 46)]
    path.write_bytes(b"\r\n".join(lines))
    with Terminal(binary, directory, "--vi", path.name) as t:
        t.expect("VI NORMAL")
        t.send("12\r")
        t.expect("Ln 12  Col 1")
        t.send("30G")
        t.expect("Ln 30  Col 1")
        t.send("12dd")
        t.expect("v42")
        t.expect("Cut")
        t.send("u")
        t.expect("v30")
        t.send("\x12")  # Ctrl+R reapplies the whole deletion
        t.expect("v42")
        t.send("1G")
        t.expect("Ln 1  Col 1")
        t.send(":wq\r")
        t.exited()
    assert path.read_bytes() == b"\r\n".join(lines[:29] + lines[41:])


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


SHELL_ENV = {"SHELL": "/bin/sh", "ENV": "/dev/null", "PS1": "flat-test$ "}


def shell_session(binary, directory):
    scripts = directory / "scripts"
    nested = scripts / "작업 폴더"
    nested.mkdir(parents=True)
    (nested / "sample.tee").write_text("return 2")
    script = scripts / "current.tee"
    script.write_text("return 4")
    with Terminal(binary, directory, "--standard", "scripts/current.tee", env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send("\x1b[F")  # End
        t.paste("+2")
        t.expect("Ln 1  Col 11")
        t.send("\x14")  # Ctrl+T
        t.expect("Ctrl+T Hide terminal")
        t.send("test -t 0 && test -t 1 && test -t 2 && printf 'start-%s\\n' \"${PWD##*/}\"\r")
        t.expect("start-scripts")
        t.send("cd '작업 폴더' && export KEPT=yes && ls *.tee\r")
        t.expect("sample.tee")
        t.send("stty size\r")
        t.expect("10 96")
        t.resize(18, 72)
        t.process.send_signal(signal.SIGWINCH)
        t.send("stty size\r")
        t.expect("7 72")
        t.send("i=0; while [ \"$i\" -lt 32 ]; do echo \"$i\"; i=$((i+1)); done; printf 'list-%s\\n' done\r")
        t.expect("list-done")
        t.wheel("up", 8, 10)
        t.expect("Terminal  (3 rows back)")
        t.wheel("up", 8, 13)
        t.expect("Terminal  (6 rows back)")
        t.wheel("down", 8, 16)
        t.expect("Terminal  (3 rows back)")
        t.send("\x1b[5;2~")  # Shift+PgUp
        t.expect("Terminal  (10 rows back)")
        t.send("\x1b[6;2~")
        t.expect("Terminal  (3 rows back)")
        t.wheel("down", 8, 12)
        t.expect("list-done")
        t.send("printf 'sleep-%s\\n' started; sleep 30\r")
        t.expect("sleep-started")
        t.send("\x03")  # Ctrl+C interrupts the foreground job
        t.send("printf 'job-%s\\n' interrupted\r")
        t.expect("job-interrupted")
        t.send("\x14")
        t.expect("F1 Help")
        t.send("\x1b[18~")  # F7 runs the original dirty buffer
        t.expect("Result: 6")
        t.send("\x1b[19~")
        t.expect("line 1:1 (entry)")
        t.send("\x14")
        t.expect("Ctrl+T Hide terminal")
        t.send("printf 'resume-%s-%s\\n' \"${PWD##*/}\" \"$KEPT\"\r")
        t.expect("resume-작업 폴더-yes")
        t.send("\x14")
        t.expect("line 1:1 (entry)")
        t.send("c")
        t.expect("Debug session finished")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x1bOQ")  # F2
        t.expect("VI NORMAL")
        t.send(":terminal\r")
        t.expect("Ctrl+T Hide terminal")
        t.send("exit\r")
        t.expect("Terminal closed")
        t.send("\x14")
        t.expect("Ctrl+T Hide terminal")
        t.send("printf 'fresh-%s\\n' \"${PWD##*/}\"\r")
        t.expect("fresh-scripts")
        t.send("\x04")  # Ctrl+D at an empty prompt closes the new shell
        t.expect("Terminal closed")
        t.send(":q!\r")
        t.exited()
    assert script.read_text() == "return 4"


def shell_application_session(binary, directory):
    # Run a terminal application with a raw tty, cursor query, alternate screen,
    # application arrows and bracketed paste. It then waits for a terminal hangup.
    app = directory / "terminal_app.py"
    app.write_text(r"""
import os, signal, termios, tty
from pathlib import Path

def hangup(*_):
    Path("job.closed").touch()
    raise SystemExit(0)

def expect_input(expected):
    data = b""
    while len(data) < len(expected):
        data += os.read(0, 4096)
    assert data == expected, repr(data)

signal.signal(signal.SIGHUP, hangup)
saved = termios.tcgetattr(0)
tty.setraw(0)
try:
    os.write(1, b"\x1b]0;inner-title\x07")
    os.write(1, b"\x1b[?1049h\x1b[2J\x1b[?1h\x1b[?2004h\x1b[HAPP-READY\x1b[4;7H\x1b[6n")
    expect_input(b"\x1b[4;7R\x1bOA\x1b[200~" + "한글".encode() + b"\x1b[201~"
                 + b"\x1bOB" * 3 + b"\x1bOA" * 3)
    os.write(1, b"\x1b[?1000h\x1b[?1006h\r\nMOUSE-READY")
    expect_input(b"\x1b[<64;7;1M\x1b[<81;11;10M")
finally:
    os.write(1, b"\x1b[?1006l\x1b[?1000l\x1b[?2004l\x1b[?1l\x1b[?1049l")
    termios.tcsetattr(0, termios.TCSANOW, saved)
print("INPUT-PASSED", flush=True)
signal.pause()
""", encoding="utf-8")
    with Terminal(binary, directory, env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send("\x14")
        t.expect("Ctrl+T Hide terminal")
        t.send(f"{shlex.quote(sys.executable)} {app.name}\r")
        before = t.expect("APP-READY")
        assert b"\x1b]0;inner-title" not in before and b"\x1b[2J" not in before
        t.send("\x1b[A")
        t.paste("한글")
        t.wheel("down", 3, 13)
        t.wheel("up", 23, 22)
        t.expect("MOUSE-READY")
        t.wheel("up", 5, 7)      # source
        t.wheel("up", 7, 12)     # pane header
        t.wheel("down", 6, 23)   # status bar
        t.wheel("up", 7, 13)     # first application row
        t.wheel("down", 11, 22, modifiers=16)  # Ctrl over the last application row
        t.expect("INPUT-PASSED")
        t.send("\x14")
        t.expect("F1 Help")
        t.send("\x11")
        t.exited()
    deadline = time.monotonic() + 2
    while not (directory / "job.closed").exists():
        assert time.monotonic() < deadline, "foreground job did not receive a hangup"
        time.sleep(0.01)


def wheel_session(binary, directory):
    path = directory / "wheel.tee"
    source = "".join(f'PRINT("row" + "{n:03}")\n' for n in range(1, 41)) + "return 99"
    path.write_text(source)
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("F1 Help")
        t.send("\x1b[1;2C")  # select the first P with Shift+Right
        t.expect("F1 Help")
        t.wheel("down", 6, 4)
        frame = t.expect("F1 Help")
        assert b'"004"' in frame and b'"001"' not in frame and b"Ln 1  Col 2" in frame
        t.send("P")  # replace the selection at the original cursor
        frame = t.expect("F1 Help")
        assert b'"001"' in frame and b"Ln 1  Col 2" in frame

        t.send("\x1b[18~")  # F7
        t.expect("Run finished | Output")
        t.expect("Result: 99")
        t.expect("Esc Edit")
        t.wheel("up", 6, 18)
        frame = t.expect("Esc Edit")
        assert b"row029" in frame and b"row039" not in frame
        t.wheel("down", 6, 2)
        frame = t.expect("Esc Edit")
        assert b"row029" in frame and b'"001"' not in frame and b"Ln 1  Col 2" in frame
        t.wheel("down", 6, 18)
        frame = t.expect("Esc Edit")
        assert b"Result: 99" in frame and b'"001"' not in frame
        t.send("\x11")
        t.exited()
    assert path.read_text() == source


if __name__ == "__main__":
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/flatcode").resolve()
    with tempfile.TemporaryDirectory() as temp:
        standard_session(binary, Path(temp))
        vi_session(binary, Path(temp))
        vi_count_session(binary, Path(temp))
        debug_session(binary, Path(temp))
        stop_session(binary, Path(temp))
        shell_session(binary, Path(temp))
        shell_application_session(binary, Path(temp))
        wheel_session(binary, Path(temp))
    print("Standard, vi, vi counts, run/debug, stop, shell, terminal application and wheel sessions passed.")
