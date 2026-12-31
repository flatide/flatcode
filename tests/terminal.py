"""Drive the built flatcode binary on a Unix PTY. Uses only Python's standard library."""

import base64
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unicodedata


class Terminal:
    def __init__(self, binary, directory, *args, env=None, columns=96):
        self.master, self.slave = pty.openpty()
        self.resize(24, columns)
        self.original = termios.tcgetattr(self.slave)
        self.pending = b""
        # Isolate session state unless a restart test supplies a shared directory.
        self.state = tempfile.TemporaryDirectory()
        self.process = subprocess.Popen(
            [binary, "--bundled", *args], cwd=directory, stdin=self.slave, stdout=self.slave,
            stderr=self.slave, start_new_session=True,
            # Keep copies off the runner's real desktop unless a test supplies a display.
            env={**os.environ, "TERM": "xterm-256color", "NO_COLOR": "", "SSH_TTY": "/dev/pts/test",
                 "DISPLAY": "", "WAYLAND_DISPLAY": "", "XDG_SESSION_TYPE": "",
                 "XDG_STATE_HOME": self.state.name,
                 **(env or {})},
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

    def left(self, action, column, row, modifiers=0):
        button = (32 if action == "drag" else 0) | modifiers
        suffix = "m" if action == "up" else "M"
        self.send(f"\x1b[<{button};{column};{row}{suffix}")

    def click(self, column, row, count=1):
        for _ in range(count):
            self.left("down", column, row)
            self.left("up", column, row)

    def expect_clipboard(self, text):
        encoded = base64.b64encode(text.encode()).decode()
        return self.expect(f"\x1b]52;c;{encoded}\x1b\\")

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
        self.state.cleanup()


def standard_session(binary, directory):
    with Terminal(binary, directory, "--standard", "standard.tee", env={"PROPERTEE2_EDIT_MODE": "vi"}) as t:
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


def key_repeat_session(binary, directory):
    path = directory / "repeat.tee"
    lines = [f'PRINT("테스트 {i}", {i} + 1)\n' for i in range(120)]
    path.write_text("".join(lines))
    with Terminal(binary, directory, "--standard", path.name) as t:
        initial = t.expect("\x1b[?25h")
        t.send("\x1b[B")
        moved = t.expect("Ln 2  Col 1")
        assert b"PRINT" in initial and len(moved) < len(initial) // 2
        t.expect("\x1b[?25h")
        t.send("한")
        edited = t.expect("Ln 2  Col 3")
        assert b"PRINT" in edited and len(edited) < len(initial) // 2
        t.expect("\x1b[?25h")
        t.send("\x7f")
        t.expect("Ln 2  Col 1")
        t.expect("\x1b[?25h")
        # A single write simulates a backlog followed immediately by a
        # direction change, repeated edits, a save and a quit.
        mixed = "aBc1_한글" * 12
        t.send("\x1b[B" * 90 + "\x1b[A" * 3 + "x" * 70 + "\x7f" * 6
               + mixed + "\x1b[D\x1b[D\x1b[C!\x13\x11")
        frames = t.expect("Saved repeat.tee")
        assert frames.count(b"\x1b[?25l") < 40
        t.exited()
    lines[88] = "x" * 64 + mixed[:-1] + "!" + mixed[-1] + lines[88]
    assert path.read_text() == "".join(lines)


def help_shortcut_session(binary, directory):
    version_line = subprocess.check_output([binary, "--version"], text=True).splitlines()[0]
    name, version = version_line.split()
    assert name == "flatcode"
    assert subprocess.check_output([binary, "--help"], text=True).startswith(version_line + " ")
    title = f"Flatcode {version} Help"
    path = directory / "help.tee"
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("Alt+? or F1 Help")
        t.send("?")
        t.expect("Ln 1  Col 2")
        for keys in ("\x1b?", "\x1bOP"):  # legacy Alt+? and F1
            t.send(keys)
            t.expect(title)
            t.expect("Press any key to return")
            t.send("\x1b")
            t.expect("Alt+? or F1 Help")
        t.send("\x13\x1bOQ")  # save and switch to vi
        t.expect("VI NORMAL")
        t.send("?")
        t.expect("Find backward: ")
        t.send("\x1b")
        t.expect("Alt+? or F1 Help")
        for keys in ("\x1b[47;4u", ":help\r"):  # CSI-u Alt+Shift+/ and the vi command
            t.send(keys)
            t.expect(title)
            t.send("\x1b")
            t.expect("Alt+? or F1 Help")
        t.send("\x11")
        t.exited()
    assert path.read_text() == "?"


def vi_session(binary, directory):
    path = directory / "vi.tee"
    path.write_bytes('first="한글"\r\nname=2'.encode())
    with Terminal(binary, directory, path.name, env={"PROPERTEE2_EDIT_MODE": " ViM "}) as t:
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


def file_browser_session(binary, directory):
    base = directory / "browser"
    scripts = base / "scripts"
    scripts.mkdir(parents=True)
    original = base / "start.tee"
    original.write_text("return 0")
    for number in range(1, 26):
        (scripts / f"{number:02}.tee").write_text(f"return {number}")
    with Terminal(binary, directory, "--standard", str(original.relative_to(directory)), env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send("\x14")
        t.expect("Shell focused")
        t.expect("flat-test$ ")  # finish shell startup before switching away
        t.send("\x07")
        t.expect("Editor focused")
        t.send("\x0f")
        t.expect("Open file  ")
        frame = t.expect("Open: ")
        assert b"scripts/" in frame and b"> start.tee" in frame and b"Editor focused" not in frame
        t.send("\x1b")
        t.expect("Editor focused")
        t.send("\x14")
        t.expect("F1 Help")
        t.send("\x0f\x1b[A\r")  # select scripts/ above the current file and enter it
        t.expect("> 01.tee")
        t.wheel("down", 6, 5)
        t.expect("> 04.tee")
        t.resize(8, 120)
        t.process.send_signal(signal.SIGWINCH)
        t.expect("> 04.tee")
        t.expect("Open: ")
        t.left("down", 6, 5)  # 05.tee in the five-row list after the resize
        t.left("up", 6, 5)
        chosen = scripts / "05.tee"
        t.expect(f"Opened {chosen.resolve()}")
        t.send("\x01")
        t.paste("return 50")
        t.send("\x13")
        t.expect(f"Saved {chosen.resolve()}")
        t.send("\x11")
        t.exited()
    assert chosen.read_text() == "return 50"
    assert original.read_text() == "return 0"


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


def file_syntax_session(binary, directory):
    source = 'PRINT("한글", 7) // note'
    with Terminal(binary, directory, "--standard", env={"NO_COLOR": ""}) as t:
        def save_as(name):
            t.expect("Save as: ")
            t.paste(name)
            t.send("\r")

        t.expect("F1 Help")
        t.paste(source)
        t.expect("\x1b[38;5;15m" + source)  # the whole unnamed line is white
        t.send("\x0b")
        t.expect("File type for syntax check")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x13")
        save_as("colored.TEE")
        t.expect("\x1b[38;5;14mPRINT")
        t.expect('\x1b[38;5;10m"한글"')
        t.expect("Saved colored.TEE")
        t.send("\x1b[17~")  # F6, same text under another extension
        save_as("colored.JsOn")
        t.expect("Saved colored.JsOn")
        t.send("\x0b")
        t.expect("Syntax OK")  # .json keeps the existing ProperTee checker
        t.send("\x1b[17~")
        save_as("plain.log")
        t.expect("\x1b[38;5;15m" + source)
        t.expect("Saved plain.log")
        t.send("\x0b")
        t.expect("File type for syntax check")
        t.send("7")  # explicitly retain Plain Text
        t.expect("Syntax checking is off for plain text")
        t.send("\x01")
        t.paste('setenv NAME "한글 $USER" # note')
        t.send("\x1b[17~")
        save_as("env.TcSh")
        t.expect("\x1b[38;5;14msetenv")
        t.expect('\x1b[38;5;10m"한글 ')
        t.expect("\x1b[38;5;12m$USER")
        t.expect("\x1b[38;5;8m# note")
        t.expect("Saved env.TcSh")
        if shutil.which("tcsh"):
            t.send("\x0b")
            t.expect("Syntax OK (tcsh)")
        t.send("\x11")
        t.exited()
    assert (directory / "plain.log").read_text() == source


def drag_file_tab_session(binary, directory):
    env = {"XDG_STATE_HOME": str(directory / "drag-tabs-state"), "NO_COLOR": "1"}
    names = ("first.txt", "second.txt", "third.txt")
    for name, text in zip(names, ("alpha", "bravo", "charlie")):
        (directory / name).write_text(text)
    with Terminal(binary, directory, "--standard", *names, env=env) as t:
        t.expect("F1 Help")
        # Move the inactive third tab to the first slot, shifting the other two.
        t.left("down", 56, 1)
        t.left("drag", 4, 1)
        t.left("up", 4, 1)
        t.send("\x1b[1;3C")  # Alt+Right from the moved tab
        frame = t.expect("EDIT  first.txt").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"1 third.txt" in frame and b"\x1b[7m2 first.txt" in frame
        assert b"3 second.txt" in frame and b"alpha" in frame
        t.send("\x1b[1;3D")  # Alt+Left returns to the moved document.
        assert b"charlie" in t.expect("EDIT  third.txt")
        t.send("\x11")
        t.exited()
    with Terminal(binary, directory, "--standard", env=env) as t:
        frame = t.expect("F1 Help")
        assert b"\x1b[7m1 third.txt" in frame and b"charlie" in frame
        assert b"2 first.txt" in frame and b"3 second.txt" in frame
        t.send("\x11")
        t.exited()


def reopen_tabs_session(binary, directory):
    root = directory / "restore"
    root.mkdir()
    state = directory / "restore-state"
    env = {"XDG_STATE_HOME": str(state), "NO_COLOR": "1"}
    a, b, c = (root / name for name in ("one.tee", "두 번째.txt", "closed.tee"))
    a.write_text("original")
    b.write_text("old\nabc")
    c.write_text("closed")
    next_tab = "\x1b[1;3C"
    with Terminal(binary, root, "--standard", a.name, b.name, c.name, env=env) as t:
        t.expect("F1 Help")
        t.send("X" + next_tab + next_tab + "\x17")
        t.expect("EDIT  " + b.name)
        t.send("\x1b[B\x1b[C")
        t.expect("Ln 2  Col 2")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    session = state / "flatcode/session"
    saved = session.read_bytes()
    assert a.read_text() == "original"
    with Terminal(binary, directory, "--no-session", env=env) as t:
        t.expect("[untitled]")
        t.send("\x11")
        t.exited()
    assert session.read_bytes() == saved
    b.write_text("changed on disk\nxyz")
    with Terminal(binary, directory, "--standard", env=env, columns=180) as t:
        frame = t.expect("Ln 2  Col 2")
        assert b"1 one.tee" in frame and "\x1b[7m2 두 번째.txt".encode() in frame
        assert b"closed.tee" not in frame and b"changed on disk" in frame
        t.send(next_tab)
        t.expect("original")
        t.send("\x11")
        t.exited()
    with Terminal(binary, root, "--standard", c.name, env=env) as t:
        frame = t.expect("F1 Help")
        assert b"EDIT  closed.tee" in frame and b"one.tee" not in frame
        t.send("\x11")
        t.exited()


def reopen_layout_session(binary, directory):
    env = {"XDG_STATE_HOME": str(directory / "layout-state"), "NO_COLOR": "1"}
    a, b = (directory / name for name in ("left.txt", "right.txt"))
    a.write_text("left file")
    b.write_text("\n".join(f"row-{number:02}" for number in range(1, 41)))
    with Terminal(binary, directory, "--standard", "--split", a.name, b.name,
                  env=env, columns=81) as t:
        t.expect("EDIT [Pane 1/2]")
        t.left("down", 41, 1)
        t.left("drag", 28, 1)
        t.left("up", 28, 1)
        t.send("\x0c")
        t.expect("EDIT [Pane 2/2]")
        t.send("\x11")
        t.exited()
    with Terminal(binary, directory, "--standard", env=env, columns=81) as t:
        frame = t.expect("EDIT [Pane 2/2]")
        assert b"left file" in frame and b"row-01" in frame
        assert "\x1b[2;28H│".encode() in frame
        t.send("\x10\x1c")  # Switch from separate files to two views of the right file.
        t.expect("EDIT [Split Right]")
        t.send("\x1b[1;5F")
        t.expect("Ln 40  Col 7")
        t.send("\x0c")
        t.expect("EDIT [Split Left]")
        t.send("\x11")
        t.exited()
    with Terminal(binary, directory, "--standard", env=env, columns=81) as t:
        frame = t.expect("EDIT [Split Left]")
        assert b"row-01" in frame and b"row-40" in frame
        t.expect("Ln 1  Col 1")
        t.send("\x0c")
        t.expect("EDIT [Split Right]")
        t.expect("Ln 40  Col 7")
        t.send("\x11")
        t.exited()


def file_tabs_session(binary, directory):
    root = directory / "tabs"
    root.mkdir()
    a, b, c = (root / name for name in ("a.tee", "b.tee", "세 번째.tee"))
    for number, path in enumerate((a, b, c), 1):
        path.write_text(f"return {number}")
    with Terminal(binary, root, "--standard", a.name, b.name) as t:
        t.expect("\x1b[1;1H\x1b[0m\x1b[2K\x1b[7m1 a.tee")
        t.expect("2 b.tee")
        t.expect("F1 Help")
        t.left("down", 6, 2)  # first source row below the tabs
        t.left("up", 6, 2)
        t.expect("Ln 1  Col 3")
        t.wheel("down", 4, 1)
        t.expect("EDIT  b.tee")
        t.wheel("up", 4, 1)
        t.expect("EDIT  a.tee")
        t.click(29, 1, count=2)  # Double-click the second file tab.
        t.expect("EDIT [Pane 2/2]")
        t.click(3, 1, count=2)  # Return to tabs from the first pane's title.
        t.expect("EDIT  a.tee")
        t.send("\x01")
        t.paste("return 10")
        t.expect("1* a.tee")
        t.send("\x1b[1;3C")  # Alt+Right
        t.expect("EDIT  b.tee")
        t.left("down", 3, 1)
        t.left("up", 3, 1)
        t.expect("EDIT [+]  a.tee")
        t.send("\x1b[18~")
        t.expect("Result: 10")
        t.send("\x1b[1;3C\x0f")
        t.expect("Open: ")
        t.send("\x1b[A\t")  # mark a.tee, which already has an unsaved tab
        t.expect("a.tee [x]")
        t.left("down", 6, 5, modifiers=16)  # Ctrl+click the third file
        t.left("up", 6, 5, modifiers=16)
        t.expect("세 번째.tee [x]")
        t.expect("Open: ")
        t.left("down", 6, 5, modifiers=8)  # Option/Alt-click also toggles the mark.
        t.left("up", 6, 5)
        assert "세 번째.tee [x]".encode() not in t.expect("Open: ")
        t.left("down", 6, 5, modifiers=8)
        t.left("up", 6, 5)
        t.expect("세 번째.tee [x]")
        t.send("\r")
        t.expect("3 세 번째.tee")
        assert b"[Output]" in t.expect("Run finished")
        t.send("\x1b[1;3D")  # wrap from the first tab to the last
        t.expect("F1 Help")
        t.send("\x01")
        t.paste("return 30")
        t.send("\x13")
        t.expect("Saved ")
        t.send("\x17")  # Ctrl+W closes only the saved third tab
        t.expect("EDIT  b.tee")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("s")
        t.exited()
    assert (a.read_text(), b.read_text(), c.read_text()) == ("return 10", "return 2", "return 30")


def vi_visual_session(binary, directory):
    path = directory / "vi-visual.tee"
    path.write_bytes(b"value=12\r\nreturn value")
    with Terminal(binary, directory, "--vi", path.name) as t:
        t.expect("VI NORMAL")
        t.send("dw")
        t.expect("Cut")
        t.send("uf1v")
        t.expect("VI VISUAL")
        t.send("lc")
        t.expect("VI INSERT")
        t.send("7")
        t.send("\x1b")
        t.expect("VI NORMAL")
        t.send("\x1b[18~")
        t.expect("Result: 7")
        t.send("\x1b[19~")
        t.expect("line 1:1 (entry)")
        t.send("c")
        t.expect("Debug session finished")
        t.send("\x1b")
        frame = t.expect("F1 Help").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"[Output]" in frame and b"Debug finished" in frame and b"Debug session finished" in frame
        t.send(":wq\r")
        t.exited()
    assert path.read_bytes() == b"value=7\r\nreturn value"


def current_file_split_session(binary, directory):
    path = directory / "shared-view.tee"
    source = "\r\n".join([f"// row-{i:02}" for i in range(1, 41)] + ["return 1"])
    path.write_bytes(source.encode())
    with Terminal(binary, directory, "--standard", "--split", path.name, env={"NO_COLOR": "1"}) as t:
        frame = t.expect("EDIT [Split Right]")
        assert frame.count(b"row-01") == 2
        t.send("\x1b[1;5F")  # Ctrl+End in the right pane
        frame = t.expect("Ln 41  Col 9")
        assert b"row-01" in frame and b"return 1" in frame
        t.send("\x0c")
        t.expect("EDIT [Split Left]")
        t.expect("Ln 1  Col 1")
        t.paste("// 추가\n")
        t.expect("Ln 2  Col 1")
        t.send("\x0c")
        t.expect("EDIT [+] [Split Right]")
        t.expect("Ln 42  Col 9")
        t.send("\x13")
        t.expect(f"Saved {path.name}")
        t.send("\x1c")  # Legacy Ctrl+backslash
        t.expect(f"EDIT  {path.name}")
        t.expect("Ln 42  Col 9")
        t.send("\x11")
        t.exited()
    assert path.read_bytes() == ("// 추가\r\n" + source).encode()


def multi_file_split_session(binary, directory):
    paths = [directory / f"pane-{n}.tee" for n in (1, 2, 3)]
    for n, path in enumerate(paths, 1):
        path.write_text(f"return {n * 10}")
    with Terminal(binary, directory, "--standard", "--split", *(p.name for p in paths),
                  env={"NO_COLOR": "1"}) as t:
        frame = t.expect("EDIT [Pane 1/3]")
        assert all(p.name.encode() in frame for p in paths)
        assert all(f"return {n}".encode() in frame for n in (10, 20, 30))
        t.send("\x01")
        t.paste("return 101")
        t.send("\x13")
        t.expect("Saved pane-1.tee")
        t.send("\x0c\x01")  # Cycle to the second file and select its text.
        t.paste("return 202")
        t.expect("EDIT [+] [Pane 2/3]")
        t.left("down", 70, 2)
        t.left("up", 70, 2)
        t.expect("EDIT [Pane 3/3]")
        t.send("\x01")
        t.paste("return 303")
        t.send("\x13\x1b[18~")  # Save and run the third file.
        t.expect("Result: 303")
        t.left("down", 40, 1)  # Header of second pane
        t.expect("EDIT [+] [Pane 2/3]")
        t.send("\x04")  # Diff is still a separate read-only view.
        t.expect("Left 2*")
        t.send("\x1b")
        t.expect("EDIT [+] [Pane 2/3]")
        t.send("\x1a")  # Undo affects the second file only.
        t.expect("EDIT [Pane 2/3]")
        t.send("\x10")
        t.expect("EDIT  pane-2.tee")
        t.send("\x10")
        t.expect("EDIT [Pane 2/3]")
        t.send("\x1b[19~")  # Debug the second file while the third keeps its result.
        t.expect("line 1:1 (entry)")
        t.send("\x0c")
        assert b"[Output]" in t.expect("Run finished")
        t.send("\x1b[1;3D")
        t.expect("line 1:1 (entry)")
        t.send("c")
        t.expect("Debug session finished")
        t.send("\x17\x11")
        t.exited()
    assert [p.read_text() for p in paths] == ["return 101", "return 20", "return 303"]

    # An explicit vi split reuses an unsaved tab and accepts spaces in a path.
    sibling = directory / "split sibling.txt"
    sibling.write_text("other")
    with Terminal(binary, directory, "--vi", paths[0].name, columns=52) as t:
        t.expect("VI NORMAL")
        t.send(f":vs {sibling.name}\r")
        frame = t.expect("VI NORMAL [Pane 2/2]")
        assert b"\x1b[38;5;15mother" in frame  # plain text beside highlighted ProperTee
        t.send("A!\x1b")
        t.expect("VI NORMAL [+] [Pane 2/2]")
        t.send("\x0c")
        t.expect("VI NORMAL [Pane 1/2]")
        t.send(f":vsplit {sibling.name}\r")
        t.expect("VI NORMAL [+] [Pane 2/2]")
        t.send(":only\r")
        t.expect("VI NORMAL [+]  split sibling.txt")
        t.send(":wq\r")
        t.expect(f"VI NORMAL  {paths[0].name}")
        t.send("\x11")
        t.exited()
    assert sibling.read_text() == "other!"


def split_debug_session(binary, directory):
    path = directory / "split-debug.tee"
    path.write_text("x=1\nPRINT(x)\nreturn x")
    with Terminal(binary, directory, "--vi", path.name, env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send(":vsplit\r3G")
        t.expect("VI NORMAL [Split Right]")
        t.expect("Ln 3  Col 1")
        t.send("\x1b[19~")  # F8
        t.expect("line 1:1 (entry)")
        t.send("\x14")
        t.expect("Shell focused")
        t.send("\x0c")  # Ctrl+L belongs to the focused shell.
        t.expect("Debug [Split Right]")
        t.send("\x07")
        t.expect("Editor focused")
        t.send("\x0c")
        t.expect("Debug [Split Left]")
        t.send("\x14")
        t.expect("line 1:1 (entry)")
        t.send("c")
        t.expect("Debug session finished")
        t.send("\x1b")
        t.expect("Ctrl+L Switch pane")
        t.send(":only\r")
        t.expect(f"VI NORMAL  {path.name}")
        t.send("\x11")
        t.exited()


def diff_session(binary, directory):
    left = directory / "diff-left.tee"
    right = directory / "diff-right.tee"
    original = [f"// row-{i:02}" for i in range(60)] + ["return 1"]
    revised = original.copy()
    revised[1] = "// new first comment"
    revised.insert(20, "// right only")
    revised[-1] = "return 2"
    left.write_text("\n".join(original) + "\n")
    right.write_text("\n".join(revised) + "\n")
    with Terminal(binary, directory, "--standard", "--diff", left.name, right.name, env={"NO_COLOR": "1"}) as t:
        frame = t.expect("Diff   Change 1/3")
        assert b"Left 1  diff-left.tee" in frame and b"Right 2  diff-right.tee" in frame
        assert b"- // row-01" in frame and b"+ // new first comment" in frame
        assert b"\x1b[38;" not in frame
        t.send("n")
        assert b"+ // right only" in t.expect("Diff   Change 2/3")
        t.wheel("down", 75, 10)
        t.expect("Diff   3 changes")
        t.send("n")
        frame = t.expect("Diff   Change 3/3")
        assert b"- return 1" in frame and b"+ return 2" in frame
        t.resize(8, 64)
        t.process.send_signal(signal.SIGWINCH)
        t.expect("Diff   Change 3/3")
        t.send("N")
        t.expect("Diff   Change 2/3")
        t.send("\x1b")
        t.expect("F1 Help")
        t.paste("// unsaved\n")
        t.send("\x04")
        t.expect("Left 1*")
        t.expect("- // unsaved")
        t.send("\x13\x1b")  # Save is ignored inside the read-only comparison.
        t.expect("F1 Help")
        t.resize(24, 96)
        t.process.send_signal(signal.SIGWINCH)
        t.send("\x1b[19~")
        t.expect("(entry)")
        t.send("\x04")
        t.expect("Diff   Change")
        t.send("\x1b")
        t.expect("(entry)")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    assert left.read_text() == "\n".join(original) + "\n"
    assert right.read_text() == "\n".join(revised) + "\n"


def diff_browser_session(binary, directory):
    root = directory / "compare"
    root.mkdir()
    a, b = root / "before.tee", root / "after.tee"
    a.write_bytes("return 1\r\n".encode())
    b.write_bytes(b"return 1")
    with Terminal(binary, root, "--vi", a.name) as t:
        t.expect("F1 Help")
        t.send(":diff\r")
        t.expect("Compare with")
        t.expect("Compare: ")
        t.paste(b.name)
        t.send("\r")
        frame = t.expect("Diff   Change 1/1")
        assert b"\x1b[38;5;9m1 - return 1  [CRLF]" in frame
        assert b"\x1b[38;5;10m1 + return 1  [no EOL]" in frame
        t.send("q")
        t.expect("VI NORMAL  before.tee")
        t.send(":diff before.tee\r")
        t.expect("Diff   No differences")
        t.send("\x11")
        t.exited()


def debug_session(binary, directory):
    path = directory / "debug.tee"
    original = b'return 99\n'
    path.write_bytes(original)
    with Terminal(binary, directory, "--standard", path.name, env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send("\x01")  # select all, replace in memory only
        t.paste("x=4\nfunction twice(n) do\n    doubled=n*2\n    return doubled\nend\nresult=twice(x)\nPRINT(result)\nreturn result")
        t.expect("Ln 8")
        t.send("\x1b[18~")  # F7
        assert b"[Output]" in t.expect("Run finished")
        t.expect("Result: 8")
        t.send("\x1b[19~")  # F8
        assert b"[Variables]" in t.expect("line 1:1 (entry)")
        t.click(22, 12, count=2)  # dock Variables on the right
        assert b"[Output] Terminal" in t.expect("\x1b[7mVariables")
        t.left("down", 65, 2)  # first word in the Variables pane (96 columns)
        t.left("drag", 70, 2)
        t.expect("\x1b[7mLocals")
        t.left("up", 70, 2)
        t.expect_clipboard("Locals")
        t.expect("Variables selection copied")
        t.left("down", 4, 1)
        t.left("drag", 7, 1)
        t.send("\x03")  # copy the source during a drag at a breakpoint
        t.expect_clipboard("x=4")
        t.expect("Debug paused")
        t.left("up", 7, 1)
        t.send("\x03")  # the source selection is still active after release
        t.expect_clipboard("x=4")
        t.expect("Debug paused")
        t.left("down", 7, 6)
        t.left("up", 7, 6)
        t.expect("Ln 6  Col 4")
        t.left("down", 80, 5)  # clicking the variables pane leaves the source caret in place
        t.left("up", 80, 5)
        t.send("\x1b[20~")  # F9, set a breakpoint while paused
        t.expect("6* ")
        t.send("c")
        t.expect("6*>")
        t.expect("line 6:1 (breakpoint)")
        t.send("\x1b[23~")  # F11, step into
        t.expect("line 3:5 (step)")
        t.expect("n = 4")
        t.click(12, 12)
        frame = t.expect("Ctrl+T Hide terminal").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"n = 4" in frame and b"[Terminal]" in frame  # right inspector stays visible
        t.send("\x14")
        t.expect("[Output]")
        t.send("\x1b[21~")  # F10, step over
        t.expect("line 4:5 (step)")
        t.expect("doubled = 8")
        t.send("o")
        t.expect("line 7:1 (step)")
        t.click(68, 1, count=2)  # move the inspector back into the bottom row
        t.expect(" Output  Terminal [Variables]")
        t.expect("Locals")
        t.left("down", 1, 13)
        t.left("up", 6, 13)
        t.expect_clipboard("Locals")
        t.expect("Variables selection copied")
        t.send("\t")  # switch the bottom pane by keyboard
        t.expect("[Output] Terminal  Variables")
        t.expect("Debug paused")
        t.send("c")
        assert b"[Output]" in t.expect("Debug finished")
        t.expect("Debug session finished")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    assert path.read_bytes() == original


def argument_history_sessions(binary, directory):
    script = directory / "args.tee"
    script.write_text('PRINT("passed", LEN(_ARGS), JOIN(_ARGS, "|"))\nreturn LEN(_ARGS)')
    state = directory / ".local/state"
    history = state / "flatcode/run-args.history"
    run, debug = "\x1b[18;5~", "\x1b[19;5~"
    up, down = "\x1b[A", "\x1b[B"
    raw = '''--input "검사 결과.png" '' one\\ two '$HOME' '*' '''
    output = "passed 6 --input|검사 결과.png||one two|$HOME|*"
    edited = raw + "extra"
    with Terminal(binary, directory, "--standard", script.name, env={"XDG_STATE_HOME": str(state)}) as t:
        t.expect("F1 Help")
        t.send(run)
        t.expect("Run args: ")
        t.paste(raw)
        t.send("\r")
        t.expect(output)
        t.expect("Result: 6")
        assert history.read_text().splitlines() == [raw]

        t.send(debug)  # from a finished run, using the same history
        t.expect("Debug args: ")
        t.paste("draft")
        t.send(up)
        t.expect("Debug args: " + raw)
        t.send(down)
        t.expect("Debug args: draft")
        t.send(up)
        t.paste("extra")
        t.send("\r")
        t.expect("line 1:1 (entry)")
        t.send(run)  # opening or canceling a prompt must leave the debug session paused
        t.expect("Enter Restart current session")
        t.paste('"incomplete')
        t.send("\r")
        t.expect("Unclosed quote or trailing backslash")
        t.expect('Run args: "incomplete')
        t.send("\x1b")
        t.expect("Debug paused")
        t.send("\x1b[19~")  # unmodified F8 continues the same session and arguments
        t.expect("passed 7 --input|검사 결과.png||one two|$HOME|*|extra")
        t.expect("Debug session finished")
        t.send("\x1b[18~")
        t.expect("Result: 0")
        t.send("\x11")
        t.exited()
    assert history.read_text().splitlines() == [raw, edited]

    # A fresh editor uses the default HOME-based path, and a different script sees both entries.
    other = directory / "other-args.tee"
    other.write_text('if JOIN(_ARGS, "") == "wait" then\n'
                     '    PRINT("waiting" + "-for-restart")\n    SLEEP(60000)\nend\n' + script.read_text())
    with Terminal(binary, directory, "--vi", other.name, env={"HOME": str(directory), "XDG_STATE_HOME": ""}) as t:
        t.expect("VI NORMAL")
        t.send(debug)
        t.expect("Debug args: ")
        t.send("\r")  # confirm empty input without adding it to history
        t.expect("line 1:1 (entry)")
        t.send(run)
        t.expect("Enter Restart current session")
        t.expect("Run args: ")
        t.left("down", 5, 21)  # older of the two visible history entries
        t.left("up", 5, 21)
        t.expect("Run args: " + raw)
        t.send("\r")
        t.expect(output)
        t.expect("Result: 6")
        assert history.read_text().splitlines() == [edited, raw]
        t.send(run)
        t.expect("Run args: ")
        t.paste("one\ttwo\nthree\\")
        t.send("\r")
        t.expect("Unclosed quote or trailing backslash")
        t.paste(" four")
        t.send("\r")
        t.expect("passed 3 one|two|three four")
        t.expect("Result: 3")
        t.send(run)
        t.expect("Run args: ")
        t.paste("wait")
        t.send("\r")
        t.expect("waiting-for-restart")
        t.send(debug)
        t.expect("Enter Restart current session")
        t.send("\r")  # cancel the sleeping worker before starting the debugger
        t.expect("line 1:1 (entry)")
        t.send("\x1b[19~")
        t.expect("passed 0")
        t.expect("Debug session finished")
        t.send("\x11")
        t.exited()
    assert history.read_text().splitlines() == [edited, raw, r"one two three\ four", "wait"]


def runtime_option_sessions(binary, directory):
    script = directory / "options.tee"
    gate = directory / "finish-options-shell"
    shell = ("echo live-out; echo live-err >&2; i=0; "
             "while [ ! -e finish-options-shell ] && [ $i -lt 100 ]; do sleep .05; i=$((i+1)); done; "
             "printf tail")
    script.write_text('PRINT("ordinary" + "-message")\n'
                      f'r = SHELL({json.dumps(shell)})\n'
                      'return {"props": _PROPS, "args": _ARGS, "ok": r.ok}')
    state = directory / "options-state"
    history = state / "flatcode/run-args.history"
    history.parent.mkdir(parents=True)
    legacy = "--result-only -p --show-shell"
    history.write_text(legacy + "\n")
    props = '{"label":"한 글","n":2}'
    result = json.dumps({"props": json.loads(props), "args": legacy.split(), "ok": True},
                        ensure_ascii=False, separators=(",", ":"))
    run, debug = "\x1b[18;5~", "\x1b[19;5~"
    env = {"XDG_STATE_HOME": str(state)}

    with Terminal(binary, directory, "--standard", script.name, env=env) as t:
        t.expect("F1 Help")
        t.resize(24, 150)
        t.process.send_signal(signal.SIGWINCH)
        t.send(run)
        t.expect("[ ] --show-shell")
        t.expect("[ ] --result-only")
        t.expect("Run args: ")
        t.send("\x1b[A")
        t.expect("Run args: " + legacy)
        t.send("\t \t \t")
        t.expect("> -p JSON: ")
        t.paste("[]")
        t.send("\r")
        t.expect("-p value must be a JSON object")
        assert history.read_text().splitlines() == [legacy]
        t.send("\x7f\x7f")
        t.paste(props)
        t.send("\r")
        # Both streams must arrive in Output before the shell can exit.
        t.expect("[stderr] live-out")
        t.expect("[stderr] live-err")
        gate.touch()
        assert b"[Output]" in t.expect("Run finished")
        frame = t.expect(result)
        assert b"[stderr] tail" in frame and b"ordinary-message" not in frame and b"Result: " not in frame
        t.send("\x11")
        t.exited()

    with Terminal(binary, directory, "--vi", script.name, env=env) as t:
        t.expect("VI NORMAL")
        t.resize(24, 150)
        t.process.send_signal(signal.SIGWINCH)
        t.send(debug)
        t.expect("Debug args: ")
        t.send("\x1b[A")
        t.expect("[x] --show-shell")
        t.expect("[x] --result-only")
        t.expect("-p JSON: " + props)
        t.expect("Debug args: " + legacy)
        t.send("\r")
        t.expect("line 1:1 (entry)")
        t.send(run)
        t.expect("Enter Restart current session")
        t.send("\x1b[Z")  # Shift+Tab from the args field to -p
        t.paste('{"n":1e999}')
        t.send("\r")
        t.expect("too large to represent")
        t.send("\x1b")
        t.expect("Debug paused")
        t.send("\x1b[19~")
        assert b"[Output]" in t.expect("Debug finished")
        frame = t.expect(result)
        assert b"[stderr] live-err" in frame and b"ordinary-message" not in frame
        assert len(history.read_text().splitlines()) == 2

        t.send(run)
        t.expect("Run args: ")
        t.left("down", 7, 19)  # second option above two history entries, at 24 rows
        t.left("up", 7, 19)
        t.expect("> [x] --result-only")
        t.send("\r")
        assert b"[Output]" in t.expect("Run finished")
        frame = t.expect('{"props":{},"args":[],"ok":true}')
        assert b"[stderr]" not in frame and b"ordinary-message" not in frame
        assert len(history.read_text().splitlines()) == 3  # options-only launches are recalled, too
        t.send("\x1b[18~")
        assert b"[Output]" in t.expect("Run finished")
        frame = t.expect('Result: {"props":{},"args":[],"ok":true}')
        assert b"ordinary-message" in frame and b"[stderr]" not in frame
        t.send("\x11")
        t.exited()


def output_selection_session(binary, directory):
    path = directory / "copy-output.tee"
    lines = ["01234567.한e\u0301\tZ", "", "01234567END", *(f"more-{n:02}" for n in range(1, 15))]
    script = [f'PRINT("{line}")' for line in lines] + ["return 73"]
    path.write_bytes("\r\n".join(script).encode())
    with Terminal(binary, directory, "--standard", path.name, env={"SSH_TTY": "test", "NO_COLOR": "1"}) as t:
        t.expect("F1 Help")
        t.send("\x1b[18~")
        assert b"[Output]" in t.expect("Run finished")
        t.expect("Result: 73")
        t.send("\x1b[H")  # top of the history
        t.expect(".한e\u0301    Z")
        t.left("down", 10, 15)
        t.expect("Release to copy")
        t.left("drag", 11, 13)  # trailing cell of 한, backwards across an empty row
        frame = t.expect("Release to copy")
        assert "\x1b[7m한e\u0301    Z".encode() in frame
        t.left("up", 11, 13)
        t.expect_clipboard("한e\u0301\tZ\n\n01234567EN")
        t.expect("Output selection copied")

        t.left("down", 14, 13)
        t.left("up", 15, 13)  # release-only motion within an expanded tab
        t.expect_clipboard("\t")
        t.expect("Output selection copied")
        t.send("\x1b[D")
        t.expect("Esc Edit")
        t.left("down", 1, 13)
        t.expect("Release to copy")
        t.wheel("down", 7, 22)
        t.expect("Release to copy")
        t.left("up", 7, 22)
        selected = "\n".join(lines[:13])
        t.expect_clipboard(selected)
        t.expect("Output selection copied")

        t.left("down", 1, 12)  # header
        t.left("up", 6, 13)  # release resizes the header down one row
        t.left("down", 1, 14)
        t.left("up", 1, 14)  # plain click on the first output row
        assert b"\x1b]52;" not in t.expect("Esc Edit")
        t.send("\x1b")
        frame = t.expect("F1 Help").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"[Output]" in frame and b"Run finished" in frame
        t.send("\x01\x16\x13")  # paste the same selection into a CRLF document
        frame = t.expect(f"Saved {path.name}").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"[Output]" in frame and b"Run finished" in frame
        t.send("\x1bo")
        t.expect("Esc Edit")
        t.send("\x1b[24~")  # F12 explicitly closes completed output
        frame = t.expect("F1 Help").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"[Output]" not in frame and b"Run finished" not in frame
        t.send("\x11")
        t.exited()
    assert path.read_bytes() == selected.replace("\n", "\r\n").encode()


def wrapped_output_session(binary, directory):
    script = directory / "wrap-output.tee"
    line = "a" * 31 + "한e\u0301\t끝"
    image = "/tmp/" + "p" * 38 + ".png"
    script.write_text(f'PRINT({json.dumps(line, ensure_ascii=False)})\nPRINT("{image}")\nreturn 1')
    with Terminal(binary, directory, "--standard", script.name, columns=32) as t:
        t.expect("F1 Help")
        t.send("\x1b[18~")
        t.expect("[Output]")  # the status may not fit next to the tabs at 32 cells
        t.expect("a" * 31)
        t.expect("한e\u0301 끝")  # wide grapheme moved intact; tab stops restart each screen row
        t.expect(image[:32])
        t.expect(image[32:])
        t.expect("Result: 1")
        t.left("down", 1, 15)
        t.left("drag", 30, 13)
        t.left("up", 30, 13)
        t.expect_clipboard(line[29:] + "\n/")  # only PRINT's newline is copied
        t.left("down", 1, 15)
        t.left("drag", len(image) - 32, 16)
        t.left("up", len(image) - 32, 16)
        t.expect_clipboard(image)
        t.expect("Enter Open image")
        t.resize(24, 64)
        t.process.send_signal(signal.SIGWINCH)
        assert b"[Output]" in t.expect("Run finished")
        t.expect(image)
        t.expect("Result: 1")
        t.send("\x11")
        t.exited()


def debug_output_selection_session(binary, directory):
    path = directory / "live-output.tee"
    path.write_text('PRINT("old-" + "frame")\nloop FILE_EXISTS("advance-output") == false infinite do\n'
                    '    SLEEP(10)\nend\nloop i in [1..1010] infinite do\n    PRINT(i)\nend\ndebug\nreturn 0')
    with Terminal(binary, directory, "--vi", path.name, env={"SSH_TTY": "test"}) as t:
        t.expect("VI NORMAL")
        t.send("\x1b[19~")
        t.expect("line 1:1 (entry)")
        t.send("c")
        t.expect("old-frame")
        t.left("down", 1, 13)
        t.left("drag", 9, 13)
        t.expect("\x1b[7mold-frame")
        (directory / "advance-output").touch()  # evict the selected line and hit a debug statement
        t.expect("Debug paused")
        assert b"\x1b[7mold-frame" in t.expect("Release to copy")
        t.left("up", 9, 13)
        t.expect_clipboard("old-frame")
        t.expect("Debug paused")
        t.expect("Output selection copied")

        # Switching to Variables and back keeps the live output scroll position.
        t.click(22, 12)
        t.expect("[Variables]")
        t.click(3, 12)
        t.expect("[Output]")
        t.left("down", 1, 22)
        t.left("drag", 4, 22)
        t.expect("\x1b[7m1010")
        t.send("\x1b")
        assert b"\x1b]52;" not in t.expect("s Into")  # cancel just the capture
        t.left("up", 4, 22)
        t.left("down", 1, 22)
        t.left("drag", 4, 22)
        t.send("\x03")
        t.expect_clipboard("1010")
        t.expect("Debug paused")
        t.expect("Output selection copied")
        t.left("up", 4, 22)
        t.send("\x03")  # Ctrl+C without a selection still stops debugging
        assert b"[Output]" in t.expect("Debug stopped")
        t.send("\x11")
        t.exited()


def output_image_session(binary, directory):
    viewer_dir = directory / "image-viewer-bin"
    viewer_dir.mkdir()
    viewer = viewer_dir / "flateyes"
    viewer.write_text(f"#!{sys.executable}\n" + """
import json, os, sys, time
from pathlib import Path
with open("viewer-calls", "a") as log:
    print(json.dumps([sys.argv[1:], os.environ["DISPLAY"], os.environ["XAUTHORITY"]]), file=log)
print("viewer stdout is private", flush=True)
if Path(sys.argv[-1]).name == "broken.png":
    sys.exit("image decoder failed")
if "--multi" not in sys.argv and sys.argv[-1].endswith(".PNG"):
    end = time.monotonic() + 6
    while not Path("close-viewer").exists() and time.monotonic() < end:
        time.sleep(.02)
""")
    viewer.chmod(0o755)
    launcher = viewer_dir / "portable viewer"
    launcher.symlink_to(viewer)
    display, auth = "localhost:23.0", str(directory / "test-xauthority")
    env = {"PATH": str(viewer_dir), "DISPLAY": display, "XAUTHORITY": auth,
           "FLATCODE_IMAGE_VIEWER": str(launcher)}
    calls = directory / "viewer-calls"
    expected = []

    def expect_call(*args):
        expected.append([[str(arg) for arg in args], display, auth])
        deadline = time.monotonic() + 4
        records = []
        while time.monotonic() < deadline:
            records = calls.read_text().splitlines() if calls.exists() else []
            if len(records) >= len(expected):
                break
            time.sleep(.02)
        assert [json.loads(row) for row in records] == expected

    def cells(value):
        return sum(2 if unicodedata.east_asian_width(ch) in "WF" else 1 for ch in value)

    first = directory / "첫 그림 $rev;1.PNG"
    second = directory / "다음.webp"
    broken = directory / "broken.png"
    missing = directory / "missing.png"
    for path in (first, second, broken):
        path.touch()
    prefix = f'결과=({first}), 다음="'
    lines = [prefix + str(second) + '".', str(first), str(broken), str(missing)]
    script = directory / "open-images.tee"
    script.write_text("".join(f"PRINT({json.dumps(line, ensure_ascii=False)})\n" for line in lines) + "return 7")
    with Terminal(binary, directory, "--standard", script.name, env=env, columns=cells(lines[0]) + 20) as t:
        t.expect("F1 Help")
        t.send("\x1b[18~")
        assert b"[Output]" in t.expect("Run finished")
        t.expect("Result: 7")
        t.left("down", 1, 14)
        t.left("up", cells(str(first)), 14)
        t.expect_clipboard(str(first))
        t.expect("Enter Open image")
        assert not calls.exists()
        t.send("\r")
        t.expect("Opening image")
        expect_call(first)
        # The first viewer is still open. A Ctrl+drag copies, and m requests an independent window.
        t.left("down", cells(str(first)), 14, 16)
        t.left("drag", 1, 14, 16)
        t.left("up", 1, 14)
        t.expect_clipboard(str(first))
        t.expect("m New window")
        t.send("m")
        t.expect("Opening image")
        expect_call("--multi", first)
        (directory / "close-viewer").touch()
        path_prefix_width = cells(prefix + str(second.parent) + "/")
        t.resize(24, path_prefix_width)
        t.process.send_signal(signal.SIGWINCH)
        t.expect(f"\x1b[14;1H\x1b[0m\x1b[2K{second.name}")
        t.expect("Result: 7")
        t.left("down", 2, 14, 16)  # second cell of 다 on the continuation row
        t.expect("Release on image to open")
        t.left("up", 2, 14)  # some terminals omit the modifier on release
        t.expect(f"Opening image {second}")
        expect_call(second)
        t.resize(24, cells(lines[0]) + 20)
        t.process.send_signal(signal.SIGWINCH)
        t.expect(lines[0])
        t.expect("Result: 7")
        t.left("down", 5, 16, 16)
        t.left("up", 5, 16)
        t.expect("Cannot open image:")
        assert b"viewer stdout is private" not in t.expect("missing.png")
        t.left("down", 5, 15, 16)
        t.left("up", 5, 15)
        t.expect("Cannot open image: image decoder failed")
        expect_call(broken)
        launcher.unlink()
        col = path_prefix_width + 2
        t.left("down", col, 13, 16)
        t.left("up", col, 13)
        t.expect("Cannot open image: viewer ")
        t.send("\x11")
        t.exited()

    # Use PATH's flateyes. Evict the original output and pause at a breakpoint during the drag.
    env["FLATCODE_IMAGE_VIEWER"] = ""
    advance = directory / "advance-images"
    script.write_text(f'PRINT({json.dumps(str(second.parent) + "/", ensure_ascii=False)} + '
                      f'{json.dumps(second.name, ensure_ascii=False)})\n'
                      'loop FILE_EXISTS("advance-images") == false infinite do\n    SLEEP(10)\nend\n'
                      'loop i in [1..1010] infinite do\n    PRINT(i)\nend\ndebug\nreturn 9')
    with Terminal(binary, directory, "--vi", script.name, env=env, columns=cells(str(second)) + 70) as t:
        t.expect("VI NORMAL")
        t.send("\x1b[19~")
        t.expect("line 1:1 (entry)")
        t.send("c")
        assert b"[Output]" in t.expect("Debug running")
        t.expect(str(second))
        t.left("down", 1, 13)
        t.left("drag", cells(str(second)), 13)
        t.expect("Release to copy")
        advance.touch()
        t.expect("Debug paused")
        t.left("up", cells(str(second)), 13)
        t.expect_clipboard(str(second))
        t.expect("Enter Open image")
        t.send("\r")
        t.expect("Opening image")
        expect_call(second)
        t.send("c")
        t.expect("Debug session finished")
        t.send("\x11")
        t.exited()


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
        assert b"[Output]" in t.expect("Run running")
        t.expect("waiting")
        t.expect("Esc Back to editor")
        t.send("\x1b")
        frame = t.expect("VI NORMAL").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"Run running" in frame and b"F12 Stop" in frame
        t.send("ix")
        t.expect("VI INSERT")
        t.send("\x1b")
        t.expect("VI NORMAL")
        t.send("x\x1bo")  # vi delete, then Alt+O to refocus the same run
        frame = t.expect("Esc Back to editor").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"Run running" in frame and b"waiting" in frame
        t.resize(10, 54)
        t.process.send_signal(signal.SIGWINCH)
        t.send("\x1b[24~")  # F12
        assert b"[Output]" in t.expect("Run stopped")
        t.expect("Execution stopped")
        t.send("\x1b")
        frame = t.expect("VI NORMAL").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"[Output]" in frame and b"Run stopped" in frame
        t.send(":q!\r")
        t.exited()


SHELL_ENV = {"SHELL": "/bin/sh", "ENV": "/dev/null", "PS1": "flat-test$ "}


def debug_shell_focus_session(binary, directory):
    script = directory / "debug-shell-focus.tee"
    script.write_text('value=42\nPRINT("waiting-" + "for-shell")\n'
                      'loop FILE_EXISTS("debug-shell-ready") == false infinite do\n'
                      '    SLEEP(10)\nend\ndebug\nreturn value')
    with Terminal(binary, directory, "--standard", script.name, env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send("\x1b[19~")  # F8
        t.expect("line 1:1 (entry)")
        t.send("n")
        t.expect("line 2:1 (step)")
        t.expect("value = 42")
        t.click(12, 12)  # open a shell directly from the tab strip
        t.expect(" Output [Terminal] Variables")
        t.expect("Shell focused")
        t.expect("flat-test$ ")
        t.expect("\x1b[?25h")
        for send, key, prompt in [(t.send, "a", "flat-test$ a"), (t.paste, "b", "flat-test$ ab")]:
            send(key)
            frame = t.expect(prompt) + t.expect("\x1b[?25h")
            cleared = re.findall(rb"\x1b\[(\d+);1H\x1b\[0m\x1b\[2K", frame)
            assert cleared == [b"13"], cleared  # only the shell prompt row
        t.send("\x15kept=alive\r")  # discard the test command; remember the shell session
        t.expect("flat-test$ ")
        t.send("\x14")  # Ctrl+T restores the previous debugger tab
        t.expect("[Variables]")
        t.expect("value = 42")
        t.send("c")
        t.expect("[Output]")
        t.expect("waiting-for-shell")
        t.click(12, 12)
        t.expect("[Terminal]")
        frame = t.expect("Ctrl+T Hide terminal")
        assert b"flat-test$ " in frame and b"waiting-for-shell" not in frame
        t.send("printf 'still-%s\\n' \"$kept\"\r")
        t.expect("still-alive")
        t.send("touch debug-shell-ready\r")
        assert b"[Terminal]" in t.expect("line 6:1 (debug)")
        t.expect("Shell focused")  # a breakpoint must not take input away from the shell

        t.click(22, 12)
        t.expect("[Variables]")
        t.expect("line 6:1 (debug)")
        frame = t.expect("c Continue")
        assert b"value = 42" in frame and b"waiting-for-shell" not in frame
        t.click(3, 12)
        t.expect("[Output] Terminal  Variables")
        frame = t.expect("c Continue")
        assert b"waiting-for-shell" in frame and b"value = 42" not in frame
        t.send("c")
        t.expect("Debug session finished")
        t.send("\x11")
        t.exited()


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
        t.send("\x01\x03")  # copy the unsaved editor text without a desktop clipboard
        t.expect_clipboard("return 4+2")
        t.send("\x14")  # Ctrl+T
        t.expect("Shell focused")
        t.expect("flat-test$ ")
        t.send("\x16")
        t.expect("flat-test$ return 4+2")
        t.send("\x15")  # discard the pasted command without running it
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


def shell_focus_session(binary, directory):
    path = directory / "focus.tee"
    tail = "\n" + "// line\n" * 25
    path.write_text("return 1" + tail)
    env = {**SHELL_ENV, "SSH_TTY": "/dev/pts/test"}
    with Terminal(binary, directory, "--standard", path.name, env=env) as t:
        t.expect("F1 Help")
        t.send("\x1b[F\x14")  # End, open terminal
        t.expect("Shell focused")
        t.send("kept=yes; printf 'job-%s\\n' ready; "
               "while [ ! -f focus.resume ]; do sleep 0.03; done; "
               "printf 'job-%s\\n' finished\r")
        t.expect("job-ready")
        t.send("\x07")  # Ctrl+G, while the shell's foreground job is running
        t.expect("Editor focused")
        t.expect("Ln 1  Col 9")
        t.expect("\x1b[1;13H\x1b[6 q")  # editor caret after the four-cell gutter
        t.send("+")
        t.paste("2")
        t.send("\x13")
        t.expect("Saved focus.tee")
        assert path.read_text() == "return 1+2" + tail
        (directory / "focus.resume").touch()
        frame = t.expect("job-finished")
        assert b"Saved focus.tee" not in frame and b"Ln 1  Col" not in frame
        t.expect("\x1b8")  # restore the editor cursor after painting background shell output

        # Page by the source pane height; a search prompt keeps keyboard focus.
        t.send("\x1b[6~")
        t.expect("Ln 12")
        t.send("\x06")
        t.expect("Find: ")
        t.left("down", 3, 13)
        t.left("up", 3, 13)
        t.send("\x07")
        t.paste("return")
        t.expect("Find: return")
        t.send("\r\x1b[F")
        t.expect("Ln 1  Col 11")

        t.send("\x1b[H\x07")  # leave the source caret at the start of the line
        t.expect("Shell focused")
        t.send("printf '\\033[2J\\033[Hkeep-%s\\nanswer=%s%s\\n' \"$kept\" + 3\r")
        t.expect("keep-yes")
        t.expect("answer=+3")
        t.left("down", 15, 1)  # click after return 1+2 in the source
        t.left("up", 15, 1)
        t.expect("Editor focused")
        t.left("down", 8, 14)
        t.left("drag", 9, 14)
        t.left("up", 9, 14)
        t.expect_clipboard("+3")
        t.expect("Editor focused")
        t.send("\x16\x13")  # paste straight from the background terminal and save
        t.expect("Saved focus.tee")
        assert path.read_text() == "return 1+2+3" + tail

        # F7 switches to Output. The shell stays alive behind its tab.
        t.send("\x1b[18~")
        t.expect("Result: 6")
        assert b"answer=+3" not in t.expect("Esc Edit")
        t.send("\x14")
        t.expect("Shell focused")
        t.send("\x07")  # keep Terminal visible, return keyboard input to the editor
        assert b"[Terminal]" in t.expect("Editor focused")
        t.send("\x1bo")  # Alt+O restores both the output and its keyboard shortcuts
        t.expect("[Output]")
        assert b"Result: 6" in t.expect("Esc Edit")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x1bOQ")  # F2, vi normal
        t.expect("VI NORMAL")
        t.send("12")  # a pending count ends when the editor loses focus
        t.click(12, 12)
        t.expect("Shell focused")
        t.expect("answer=+3")
        t.send("printf 'click-%s\\n' \"$kept\"\r")
        t.expect("click-yes")
        t.send("\x07j")
        t.expect("Ln 2 ")
        t.send("i")
        t.expect("VI INSERT")
        t.send("\x07\x07")
        t.expect("Editor focused")
        t.expect("VI INSERT")
        t.send("\x14")  # hide from editor focus; reopen the same session
        t.expect("F1 Help")
        t.send("\x14")
        t.expect("Shell focused")
        t.send("exit\r")
        t.expect("Terminal closed")
        t.send("\x11")
        t.exited()


def output_resize_session(binary, directory):
    script = directory / "resize-output.tee"
    script.write_text('x = 40 + 2\nPRINT(x)')
    with Terminal(binary, directory, "--standard", script.name, env=SHELL_ENV) as t:
        def header(row, tab, title):
            t.expect(f"\x1b[{row};1H\x1b[0m\x1b[2K\x1b[7m{tab}")
            t.expect(title)

        t.expect("F1 Help")
        t.send("\x1b[18~")
        header(12, "[Output]", "Run finished")
        t.left("down", 3, 12)
        t.left("drag", 3, 8)
        header(8, "[Output]", "Run finished")
        t.send("\x1b")  # cancel the drag and keep Output open
        header(12, "[Output]", "Run finished")
        t.left("up", 3, 8)
        t.send("\x1b[1;3A")
        header(11, "[Output]", "Run finished")
        t.left("down", 3, 11)
        t.left("up", 3, 17)
        header(17, "[Output]", "Run finished")

        t.send("\x1b[19~")  # the next session inherits the six-row preference
        header(17, " Output  Terminal [Variables]", "Debug paused")
        t.send("\x14")
        header(17, " Output [Terminal]", "Shell focused")
        t.send("\x1b[1;4A")  # Alt+Shift+Up resizes the shared pane
        header(16, " Output [Terminal]", "Shell focused")
        t.click(3, 16)
        header(16, "[Output]", "Debug paused")
        t.click(22, 16)
        header(16, " Output  Terminal [Variables]", "Debug paused")
        t.left("down", 12, 16)
        t.left("up", 12, 24)  # vertical drag on a tab resizes instead of switching
        header(21, " Output  Terminal [Variables]", "Debug paused")
        t.send("c")
        header(21, "[Output]", "Debug finished")
        t.expect("Debug session finished")
        t.send("\x14")
        header(21, " Output [Terminal]", "Shell focused")
        t.send("\x14\x11")
        t.exited()


def shell_resize_session(binary, directory):
    script = directory / "resize.tee"
    script.write_text("n=1\nPRINT(n)")
    # A fullscreen foreground process reports the kernel's PTY size on each SIGWINCH.
    watcher = directory / "watch_size.py"
    watcher.write_text(r"""
import os, signal, sys
def report(*_):
    cols, rows = os.get_terminal_size(1)
    os.write(1, f"\x1b[2J\x1b[HPTY-{rows}x{cols}".encode())
signal.signal(signal.SIGWINCH, report)
signal.signal(signal.SIGINT, lambda *_: sys.exit(0))
report()
while True:
    signal.pause()
""")
    with Terminal(binary, directory, "--standard", script.name, env=SHELL_ENV) as t:
        def expect_size(rows, focus, height=24, cols=96, tabbed=False):
            # Match the painted divider, who has input, and the actual child size.
            header = height - 2 - rows
            title = " Output [Terminal]" if tabbed else "Terminal"
            t.expect(f"\x1b[{header};1H\x1b[0m\x1b[2K\x1b[7m{title}")
            t.expect(focus + " focused")
            t.expect(f"PTY-{rows}x{cols}")

        def resize_window(height, cols):
            t.resize(height, cols)
            t.process.send_signal(signal.SIGWINCH)

        t.expect("F1 Help")
        t.send("\x14")
        t.expect("Shell focused")
        t.send(f"{shlex.quote(sys.executable)} {watcher.name}\r")
        t.expect("PTY-10x96")
        t.left("down", 8, 12)
        t.left("drag", 8, 9)
        expect_size(13, "Shell")  # already resized with the button down
        t.send("\x1b")
        expect_size(10, "Shell")
        t.left("up", 8, 9)
        # Exercise a resize without a separate SIGWINCH after the idle mouse release.
        t.resize(30, 80)
        expect_size(13, "Shell", 30, 80)  # Esc restored automatic half-height
        resize_window(24, 96)
        expect_size(10, "Shell")

        t.send("\x1b[1;3A")  # Alt+Up, from the shell
        expect_size(11, "Shell")
        t.send("\x07")
        expect_size(11, "Editor")
        t.left("down", 8, 11)
        t.left("drag", 8, 8)
        expect_size(14, "Editor")
        t.left("up", 8, 8)
        t.send("\x1b[1;3B")  # Alt+Down, from the editor
        expect_size(13, "Editor")
        t.send("\x14")  # hide and reopen at the chosen height
        t.expect("F1 Help")
        t.send("\x14")
        expect_size(13, "Shell")
        resize_window(12, 72)
        expect_size(6, "Shell", 12, 72)
        resize_window(30, 80)
        expect_size(13, "Shell", 30, 80)

        # The divider accepts release-only gestures, and clamps at either edge.
        t.left("down", 8, 15)
        t.left("up", 8, 1)
        expect_size(24, "Shell", 30, 80)
        t.send("\x07\x1b[19~")  # return to editor, F8
        t.expect("line 1:1 (entry)")
        t.send("\x1b[1;3B")
        t.send("\x14")
        expect_size(23, "Shell", 30, 80, tabbed=True)
        t.send("\x14")
        t.send("\x1b[21~")  # F10 still steps in the debugger
        t.expect("line 2:1 (step)")
        t.left("down", 8, 5)
        t.left("drag", 8, 30)
        t.left("up", 8, 30)
        t.send("\x14")
        expect_size(1, "Shell", 30, 80, tabbed=True)
        t.send("\x14")
        t.send("\x1b[24~")  # F12
        assert b"[Output]" in t.expect("Debug stopped")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x14\x03")  # interrupt the watcher in the shell
        t.expect("flat-test$ ")
        t.send("exit\r")
        t.expect("Terminal closed")
        t.send("\x14")
        t.expect("Shell focused")
        t.send(f"{shlex.quote(sys.executable)} {watcher.name}\r")
        t.expect("PTY-1x80")  # a new shell inherits the same preference
        t.send("\x07\x11")
        t.exited()


def shell_wrap_session(binary, directory):
    prefix = "0123456789abcdefghijklm"  # One column remains in a 24-column pane.
    alphabet = "ABCDEFGHIJKLMNOPQRSTUV"
    line = prefix + "한" + alphabet + "마침"
    (directory / "wrap.txt").write_text("\x1b[2J\x1b[2;1H" + line + "\nNEXT\n", encoding="utf-8")
    with Terminal(binary, directory, "--standard", env={**SHELL_ENV, "PS1": "$ "}) as t:
        def resize(cols):
            t.resize(24, cols)
            t.process.send_signal(signal.SIGWINCH)

        t.expect("F1 Help")
        resize(24)
        t.send("\x14")
        t.expect("$ ")
        t.send(": abcdefghijklmnopqrstUVWXYZ0123456789")
        t.expect("$ : abcdefghijklmnopqrst")
        t.expect("UVWXYZ0123456789")  # continuation while still editing the command
        t.send("\r")
        t.expect("$ ")
        resize(42)
        t.expect("$ : abcdefghijklmnopqrstUVWXYZ0123456789")  # reflow completed
        t.send("cat wrap.txt\r")
        t.expect(prefix + "한" + alphabet[:17])
        t.expect(alphabet[17:] + "마침")
        t.expect("NEXT")

        resize(24)
        t.expect(prefix)
        t.expect("한" + alphabet)
        t.expect("마침")
        t.expect("NEXT")
        t.left("down", 1, 13)
        t.left("drag", 4, 16)
        t.left("up", 4, 16)
        t.expect_clipboard(line + "\nNEXT")

        resize(64)
        t.expect(line)
        t.expect("NEXT")
        t.send("exit\r")
        t.expect("Terminal closed")
        t.send("\x11")
        t.exited()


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
    os.write(1, b"\x1b[?1049h\x1b[2J\x1b[?1h\x1b[?2004h\x1b[HAPP-READY"
                b"\x1b[4;7H\x1b[6n\x1b[?6n\x1b[6;9H\x1b[?6n")
    expect_input(b"\x1b[4;7R\x1b[?4;7R\x1b[?6;9R\x1bOA\x1b[200~" + "한글".encode() + b"\x1b[201~"
                 + b"\x1b[200~" + "복사한 값".encode() + b"\x1b[201~"
                 + b"\x1bOB" * 3 + b"\x1bOA" * 3)
    os.write(1, b"\x1b[?1000h\x1b[?1006h\r\nMOUSE-READY")
    expect_input(b"\x1b[<64;7;1M\x1b[<81;11;10M")
finally:
    os.write(1, b"\x1b[?1006l\x1b[?1000l\x1b[?2004l\x1b[?1l\x1b[?1049l")
    termios.tcsetattr(0, termios.TCSANOW, saved)
print("INPUT-PASSED", flush=True)
signal.pause()
""", encoding="utf-8")
    source = directory / "terminal-copy.txt"
    source.write_text("복사한 값")
    with Terminal(binary, directory, "--standard", source.name, env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send("\x01\x03")
        t.expect_clipboard("복사한 값")
        t.send("\x14")
        t.expect("Ctrl+T Hide terminal")
        t.send(f"{shlex.quote(sys.executable)} {app.name}\r")
        before = t.expect("APP-READY")
        assert b"\x1b]0;inner-title" not in before and b"\x1b[2J" not in before
        t.send("\x1b[A")
        t.paste("한글")
        t.send("\x16")  # Ctrl+V must use the application's bracketed paste mode too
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


def terminal_selection_session(binary, directory):
    path = directory / "capture.tee"
    path.write_bytes(b"\r\n")
    env = {**SHELL_ENV, "SSH_TTY": "/dev/pts/test", "NO_COLOR": "1"}
    with Terminal(binary, directory, "--standard", env=env) as t:
        t.expect("F1 Help")
        t.send("\x14")
        t.expect("Drag to copy")
        t.send("i=1; while [ \"$i\" -le 21 ]; do printf 'row-%02d\\n' \"$i\"; i=$((i+1)); done\r")
        t.expect("row-21")
        t.expect("flat-test$ ")
        t.wheel("up", 5, 14)
        t.expect("3 rows back")
        t.expect("row-10")
        t.left("down", 1, 13)
        t.left("drag", 6, 13)
        t.left("up", 6, 13)
        t.expect_clipboard("row-10")
        t.expect("Terminal selection copied")

        # Change the shell's display during a backwards drag. The copied text
        # should come from the highlighted frame, including the whole wide glyph.
        t.send("printf '\\033[2J\\033[H\\033[31m.%s.\\033[m\\n%s\\n' '한e\u0301' NEXT; "
               "while [ ! -f reveal ]; do sleep 0.03; done; "
               "printf '\\033[2J\\033[Hnew-%s\\n' frame\r")
        t.expect(".한e\u0301.")
        t.left("down", 3, 14)
        t.expect("Release to copy")
        t.left("drag", 3, 13)
        frame = t.expect("Release to copy")
        assert "\x1b[7m한e\u0301.".encode() in frame
        (directory / "reveal").touch()
        frame = t.expect("Release to copy")
        assert b"new-frame" not in frame
        t.left("up", 3, 13)
        selected = "한e\u0301.\nNEX"
        t.expect_clipboard(selected)
        t.expect("new-frame")
        t.expect("Terminal selection copied")

        # A click, resizing from the header, and an Esc-canceled text drag
        # must all leave the previously captured text available.
        t.left("down", 1, 13)
        t.left("up", 1, 13)
        assert b"\x1b]52;" not in t.expect("Drag to copy")
        t.left("down", 1, 12)
        t.left("up", 4, 13)
        t.left("down", 1, 14)  # the first content row moved with the divider
        assert b"\x1b]52;" not in t.expect("Release to copy")
        t.left("drag", 4, 14)
        t.expect("Release to copy")
        t.send("\x1b")
        assert b"\x1b]52;" not in t.expect("Drag to copy")
        t.left("up", 4, 14)
        t.send("\x14")
        before = t.expect("F1 Help")
        assert b"\x1b]52;" not in before
        t.send("\x0f")
        t.expect("Open: ")
        t.paste(path.name)
        t.send("\r")
        t.expect(f"Opened {path.resolve()}")
        t.send("\x01\x16\x13")  # select all, paste internally, save
        t.expect(f"Saved {path.resolve()}")
        t.send("\x11")
        t.exited()
    assert path.read_bytes() == selected.replace("\n", "\r\n").encode()


def local_clipboard_session(binary, directory):
    # Isolate the helper from both the test runner's GUI clipboard and SSH session.
    helper_dir = directory / "clipboard-bin"
    helper_dir.mkdir()
    name = "pbcopy" if sys.platform == "darwin" else "wl-copy"
    helper = helper_dir / name
    helper.write_text("#!/bin/sh\n/bin/cat > clipboard.txt\n")
    helper.chmod(0o755)
    env = {**SHELL_ENV, "PATH": str(helper_dir), "WAYLAND_DISPLAY": "test-display",
           "SSH_TTY": "", "SSH_CLIENT": "", "SSH_CONNECTION": ""}
    source = directory / "plain-copy.tee"
    label = 'PRINT("한e\u0301")\r\n\t// '
    literal = r'// \x1b[32m'
    source.write_bytes((label + "\x1b[31mred\x1b[0m "
                        "\x1b]8;;https://example.invalid\x1b\\link\x1b]8;;\x1b\\\r\n" + literal).encode())
    expected = (label + "red link\r\n" + literal).encode()
    with Terminal(binary, directory, "--vi", "--split", source.name, env=env) as t:
        assert b"\x1b[38;" in t.expect("F1 Help")  # syntax colors are enabled
        t.left("down", 52, 1)  # first source cell in the right split
        t.left("up", 90, 3)
        t.send("\x03")
        t.expect("Copied")
        assert (directory / "clipboard.txt").read_bytes() == expected
        t.send("p\x13")  # replace the still-selected source with the editor's copy
        t.expect(f"Saved {source.name}")
        assert source.read_bytes() == expected
        t.send("\x14")
        t.expect("Drag to copy")
        t.send("printf '\\033[2J\\033[H%s-%s\\n' local '복사'\r")
        t.expect("local-복사")
        t.left("down", 1, 13)
        t.left("up", 9, 13)  # terminals may send only press and release
        before = t.expect("Terminal selection copied")
        assert b"\x1b]52;" not in before
        helper.write_text("#!/bin/sh\nexit 1\n")
        t.left("down", 10, 13)
        t.left("up", 7, 12)  # past the upper edge of the shell
        t.expect_clipboard("복사")
        t.expect("Terminal selection copied")
        t.send("\x14\x11")
        t.exited()
    assert (directory / "clipboard.txt").read_text() == "local-복사"

    paste = helper_dir / ("pbpaste" if sys.platform == "darwin" else "wl-paste")
    paste.write_text("#!/bin/sh\n/bin/cat clipboard.txt\n")
    paste.chmod(0o755)
    clipboard = directory / "clipboard.txt"
    with Terminal(binary, directory, "--standard", source.name, env=env) as t:
        t.expect("F1 Help")
        for external in ["first\t외부\n", "changed\r\n다시\rthird\n"]:
            clipboard.write_bytes(external.encode())
            t.send("\x01\x16\x13")  # use the latest desktop text, replacing the whole buffer
            t.expect(f"Saved {source.name}")
            assert source.read_bytes() == external.replace("\r\n", "\n").replace("\r", "\n").replace("\n", "\r\n").encode()
        t.send("\x1a\x13")
        t.expect(f"Saved {source.name}")
        assert source.read_bytes() == "first\t외부\r\n".encode()
        clipboard.write_bytes(b"")
        t.send("\x01\x16")
        t.expect("System clipboard contains no text")
        t.send("\x03")  # leave a different, nonempty register for the timeout case
        t.expect_clipboard("first\t외부\r\n")
        t.send("\x14")
        t.expect("flat-test$ ")
        t.send("\x16")
        t.expect("System clipboard contains no text")
        clipboard.write_text("newer-desktop-copy")
        t.send("\x16")  # prefer the desktop over the older editor copy in the shell
        t.expect("flat-test$ newer-desktop-copy")
        t.send("\x14")
        t.expect("F1 Help")
        paste.write_text("#!/bin/sh\nexec /bin/sleep 30\n")
        t.send("\x16")
        t.expect("Could not read system clipboard")
        t.send("Z\x13\x11")  # empty and stalled clipboards both kept the selection
        t.expect(f"Saved {source.name}")
        t.exited()
    assert source.read_bytes() == b"Z"


def terminal_copy_menu_session(binary, directory):
    path = directory / "menu.txt"
    path.write_text("pick me")
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("F1 Help")
        t.send("\x1bm")
        frame = t.expect("Drag to select, then right-click Copy")
        assert b"\x1b[?1006l" in frame and b"\x1b[?1000l" in frame
        t.left("down", 7, 1)  # even a stray input report should leave the frame alone
        t.send("x")
        t.send("\x1b")
        frame = t.expect("F1 Help")
        assert b"\x1b[?1006h" in frame and b"\x1b[?1000h" in frame
        assert b"Esc Resume editing" not in frame and b"\x1b]52;" not in frame
        t.left("down", 4, 1)
        t.left("up", 8, 1)
        t.send("\x03")
        t.expect_clipboard("pick")
        t.send("\x13\x11")
        t.exited()
    assert path.read_text() == "pick me"


def forwarded_x11_clipboard_session(binary, directory):
    helpers = directory / "x11-bin"
    helpers.mkdir()
    for name in ("xclip", "xsel", "wl-copy", "pbcopy"):
        tool = helpers / name
        tool.write_text('#!/bin/sh\nprintf "%s\\n" "${0##*/}" "$DISPLAY" "$@" > called\n'
                        '/bin/cat > selection\n')
        tool.chmod(0o755)
    display = "localhost:invalid"  # Force native connection failure without touching a real display.
    env = {"PATH": str(helpers), "DISPLAY": display, "WAYLAND_DISPLAY": "some-other-session",
           "SSH_CONNECTION": "192.0.2.1 45678 192.0.2.2 22"}
    path = directory / "forwarded.tee"
    path.write_bytes("첫째\r\n\t\x1b[31m둘째\x1b[0m".encode())
    expected = "첫째\r\n\t둘째"
    selection = directory / "selection"
    selection.write_text("previous clipboard contents")
    with Terminal(binary, directory, "--standard", path.name, env=env) as t:
        t.expect("F1 Help")
        t.left("down", 4, 1)
        t.left("drag", 52, 2)
        t.left("up", 52, 2)
        t.send("\x03")
        for tool, args in (("xclip", ["-selection", "clipboard", "-in"]),
                           ("xsel", ["--clipboard", "--input"])):
            before = t.expect("Copied (X11 clipboard)")
            assert b"\x1b]52;" not in before
            assert (directory / "called").read_text().splitlines() == [tool, display, *args]
            assert selection.read_bytes() == expected.encode()
            (helpers / tool).write_text("#!/bin/sh\nexit 1\n")
            t.send("\x03")  # retry with the next backend
        t.expect_clipboard(expected)
        t.expect("Copied in Flatcode (OSC 52 requested, check DISPLAY and XAUTHORITY)")
        t.send("\x01\x16\x13")  # the editor register still contains the same plain text
        t.expect("Saved")
        t.send("\x11")
        t.exited()
    assert path.read_bytes() == expected.encode()


def x11_clipboard_roundtrip(binary, directory):
    """Run on a disposable X display, e.g. under xvfb-run -a."""
    display = os.environ.get("DISPLAY")
    if not display:
        raise SystemExit("Run the X11 clipboard test under xvfb-run -a")
    targets = ["UTF8_STRING", "TEXT", "text/plain;charset=utf-8"]
    if shutil.which("xclip"):
        selection = ["xclip", "-selection", "clipboard"]
        readers = [[*selection, "-out", "-target", target] for target in targets]
        write = [*selection, "-in"]
    elif shutil.which("xsel"):
        readers = [["xsel", "--clipboard", "--output"]]
        write = ["xsel", "--clipboard", "--input"]
    else:
        reader = directory / "x11-paste"
        flags = ["-I/opt/X11/include", "-L/opt/X11/lib"] if sys.platform == "darwin" else []
        subprocess.run(["cc", str(Path(__file__).with_name("x11_paste.c")), *flags,
                        "-lXt", "-lX11", "-o", str(reader)], check=True)
        readers = [[str(reader), target] for target in [*targets, "--multiple"]]
        write = None
    if write:
        subprocess.run(write, input=b"previous clipboard contents", stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, check=True, timeout=5)
    path = directory / "x11.tee"
    path.write_bytes("ETX 복사\r\n\t\x1b[31mred\x1b[0m".encode())
    expected = "ETX 복사\r\n\tred".encode()
    # The editor must own CLIPBOARD itself. Only the independent reader has xclip/xsel.
    env = {**SHELL_ENV, "DISPLAY": display, "PATH": str(directory / "no-helpers"), "XDG_SESSION_TYPE": "x11"}
    with Terminal(binary, directory, "--standard", path.name, env=env) as t:
        t.expect("F1 Help")
        # Drag up from the start of line 2 into line 1's number.
        t.left("down", 4, 2)
        t.left("drag", 1, 1)
        t.left("up", 1, 1)
        t.send("\x03")
        t.expect("Copied (X11 clipboard)")
        assert subprocess.check_output(readers[0], timeout=5) == "ETX 복사\r\n".encode()
        t.send("\x14")
        t.expect("flat-test$ ")
        t.send("\x16")  # paste the X11 selection into the embedded shell
        t.expect("flat-test$ ETX 복사")
        t.send("\x15\x14")  # discard the input and hide the shell
        t.expect("F1 Help")
        for action, col, row in [("down", 4, 1), ("drag", 40, 2), ("up", 40, 2)]:
            t.left(action, col, row)
            t.expect("F1 Help")  # Wait for the redraw before querying the previous owner.
        assert subprocess.check_output(readers[0], timeout=5) == "ETX 복사\r\n".encode()
        t.send("\x03")
        frame = t.expect("Copied (X11 clipboard)")
        assert b"\x1b]52;" not in frame
        for read in readers:
            copied = subprocess.check_output(read, timeout=5)
            assert copied == expected
        t.send("\x01\x16\x13\x11")
        t.expect("Saved")
        t.exited()
    assert path.read_bytes() == expected
    assert subprocess.check_output(readers[0], timeout=5) == expected

    # Replace the old owner and exercise X11 incremental transfers from a second process.
    large = ("ETX 한글\t" * 8 + "\n").encode() * 2400
    path.write_bytes(large)
    with Terminal(binary, directory, "--standard", path.name, env=env) as t:
        t.expect("F1 Help")
        t.send("\x01\x03")
        t.expect("Copied (X11 clipboard)")
        assert subprocess.check_output(readers[0], timeout=5) == large
        t.send("\x11")
        t.exited()
    assert subprocess.check_output(readers[0], timeout=5) == large
    # A fresh editor has an empty internal register. Ctrl+V must receive the
    # previous process's large selection over X11 INCR without xclip or xsel.
    incoming = directory / "incoming.txt"
    with Terminal(binary, directory, "--standard", incoming.name, env=env) as t:
        t.expect("F1 Help")
        t.send("\x16\x13")
        t.expect(f"Saved {incoming.name}")
        assert incoming.read_bytes() == large
        if write:
            subprocess.run(write, input=b"next owner", stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, check=True, timeout=5)
            t.send("\x01\x16\x13")
            t.expect(f"Saved {incoming.name}")
            assert incoming.read_bytes() == b"next owner"
        else:
            # An independent Xt owner offers just one type. An image must not
            # replace a selection with stale text, even with a populated register.
            for target, value in [("STRING", b"caf\xe9"), ("image/png", b"image")]:
                t.send("\x01\x03")
                t.expect("Copied (X11 clipboard)")
                owner = subprocess.Popen([reader, "--own", target, value], stdout=subprocess.PIPE)
                try:
                    assert select.select([owner.stdout], [], [], 5)[0]
                    assert owner.stdout.readline().strip() == b"ready"
                    t.send("\x16")
                    if target == "image/png":
                        t.expect("System clipboard contains no text")
                    t.send("\x13")
                    t.expect(f"Saved {incoming.name}")
                    assert incoming.read_bytes() == "café".encode()
                finally:
                    owner.terminate()
                    owner.wait(timeout=5)
        t.send("\x11")
        t.exited()


def private_x11_clipboard_roundtrip(binary, directory):
    authority = directory / "Xauthority"
    # A wildcard Xauthority entry works with the free display number Xvfb chooses.
    fields = [b"", b"", b"MIT-MAGIC-COOKIE-1", os.urandom(16)]
    authority.write_bytes(b"\xff\xff" + b"".join(struct.pack("!H", len(f)) + f for f in fields))
    with tempfile.TemporaryFile() as log:
        server = subprocess.Popen(["Xvfb", "-displayfd", "1", "-nolisten", "tcp", "-noreset",
                                   "-screen", "0", "640x480x24", "-auth", str(authority)],
                                  stdout=subprocess.PIPE, stderr=log)
        try:
            if not select.select([server.stdout], [], [], 10)[0]:
                raise AssertionError("Xvfb startup timed out")
            number = server.stdout.readline().strip()
            if not number.isdigit():
                log.seek(max(0, log.tell() - 512))
                raise AssertionError("Xvfb could not open a display: " + log.read().decode(errors="replace"))
            env = {**os.environ, "DISPLAY": f":{int(number)}", "XAUTHORITY": str(authority)}
            subprocess.run([sys.executable, "-B", __file__, str(binary), "--x11"], env=env,
                           check=True, timeout=45)
        finally:
            server.terminate()
            server.wait(timeout=5)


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
        assert b"[Output]" in t.expect("Run finished")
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


def editor_mouse_session(binary, directory):
    path = directory / "mouse.tee"
    path.write_bytes("A\t한e\u0301Z\r\nbeta\r\ntail".encode())
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("F1 Help")
        for _ in range(2):
            t.left("down", 9, 1)
            t.left("up", 9, 1)
        assert b"\x1b]52;" not in t.expect("Ln 1  Col 8")
        t.send("\x03")
        t.expect_clipboard("한e\u0301Z")
        t.expect("Copied")
        t.send("\x1b[C")
        t.expect("Ln 1  Col 9")
        # Drag backwards across a CRLF, ending in the second screen cell of 한.
        t.left("down", 6, 2)
        t.left("drag", 9, 1)
        assert "\x1b[7m한".encode() in t.expect("Ln 1  Col 5")
        t.left("up", 9, 1)
        selected = "한e\u0301Z\r\nbe"
        assert b"\x1b]52;" not in t.expect("Ln 1  Col 5")
        t.send("\x03")
        t.expect_clipboard(selected)
        t.expect("Copied")
        t.left("down", 4, 3)
        t.left("drag", 6, 3)
        assert b"\x1b]52;" not in t.expect("Ln 3  Col 3")
        t.send("\x1b")
        assert b"\x1b]52;" not in t.expect("Ln 3  Col 1")
        t.left("up", 6, 3)
        t.left("down", 60, 3)
        t.left("up", 60, 3)
        t.send("\x16\x13")
        assert b"\x1b]52;" not in t.expect("Saved mouse.tee")
        assert path.read_bytes() == "A\t한e\u0301Z\r\nbeta\r\ntail한e\u0301Z\r\nbe".encode()

        # Start inside a tab, then extend to the caret before the combining cluster.
        t.left("down", 6, 1)
        t.left("up", 6, 1)
        t.expect("Ln 1  Col 2")
        t.left("down", 10, 1, modifiers=4)
        t.left("up", 10, 1, modifiers=4)
        t.expect("Ln 1  Col 7")
        t.send("\x18")
        t.expect("Cut")
        t.left("down", 4, 2)
        t.left("up", 8, 2)  # terminals may deliver only the release at the endpoint
        t.paste("OK")
        t.send("\x13")
        t.expect("Saved mouse.tee")
        t.send("\x11")
        t.exited()
    assert path.read_bytes() == "Ae\u0301Z\r\nOK\r\ntail한e\u0301Z\r\nbe".encode()


def extend_drag_session(binary, directory):
    path = directory / "extend-drag.txt"
    lines = [f"line{i:02}" for i in range(30)]
    path.write_bytes("\r\n".join(lines).encode())
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("F1 Help")
        t.left("down", 7, 2)  # offset 2 of line01
        t.left("drag", 10, 2)
        t.left("up", 10, 2)
        t.wheel("down", 6, 3)
        t.left("down", 8, 3, modifiers=4)  # Shift+click with the anchor offscreen
        t.left("up", 8, 3)  # release Shift first
        assert b"\x1b]52;" not in t.expect("Ln 6  Col 4")
        t.send("\x03")
        t.expect_clipboard("\r\n".join([lines[1][2:], *lines[2:5], lines[5][:3]]))
        t.expect("Copied")
        t.left("down", 6, 1, modifiers=24)  # Ctrl+Alt shrinks the same range
        t.left("up", 6, 1, modifiers=24)
        t.send("X\x13\x11")
        t.expect("Saved extend-drag.txt")
        t.exited()
    assert path.read_bytes() == "\r\n".join([lines[0], "liXine03", *lines[4:]]).encode()


def drag_scroll_session(binary, directory):
    path = directory / "drag-scroll.txt"
    lines = [f"row-{i:02}" for i in range(1, 26)]
    path.write_bytes("\r\n".join(lines).encode())
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("F1 Help")
        t.left("down", 5, 2)
        t.left("drag", 32, 22)  # hold still at the bottom of the editor
        t.expect("Ln 25  Col 7")  # the timer runs even with no shell or debugger
        t.left("up", 32, 22)
        t.send("\x03")
        t.expect_clipboard("\r\n".join(lines[1:]))
        t.send("\x11")
        t.exited()

    with Terminal(binary, directory, "--standard", path.name, env=SHELL_ENV) as t:
        t.expect("F1 Help")
        t.send("\x14")
        t.expect("flat-test$ ")
        t.send(r"printf '\033[2J\033[3J\033[H'; i=1; while [ $i -le 12 ]; do printf 'line%02d\n' $i; i=$((i+1)); done" + "\r")
        t.expect("line12")
        t.expect("flat-test$ ")
        t.left("down", 6, 21)  # last digit of line12, just above the prompt
        t.left("drag", 1, 13)  # first terminal text row
        t.expect("(3 rows back)")
        t.left("up", 1, 13)
        t.expect_clipboard("\n".join(f"line{i:02}" for i in range(1, 13)))
        t.send("exit\r")
        t.expect("Terminal closed")
        t.send("\x11")
        t.exited()


def line_comment_session(binary, directory):
    path = directory / "comments.tee"
    original = 'n=7\r\n  broken = )\r\n\t// 설명\r\n\tBAD(\r\nreturn n'.encode()
    commented = 'n=7\r\n  // broken = )\r\n\t// // 설명\r\n\t// BAD(\r\nreturn n'.encode()
    path.write_bytes(original)
    with Terminal(binary, directory, "--standard", path.name) as t:
        t.expect("F1 Help")
        t.left("down", 4, 5)  # beginning of the return line, excluded from the selection
        t.left("drag", 6, 2)
        t.left("up", 6, 2)
        t.send("\x1f\x13")  # Ctrl+/ on a legacy terminal, then save
        t.expect("Saved comments.tee")
        assert path.read_bytes() == commented
        t.send("\x0b")
        t.expect("Syntax OK")
        t.send("\x1b[47;5u\x13")  # Ctrl+/ via CSI-u, same selection
        t.expect("Saved comments.tee")
        assert path.read_bytes() == original

        t.send("\x1a\x1b[18~")  # one undo restores all comments, then F7 runs
        t.expect("Result: 7")
        t.expect("Esc Edit")
        t.send("\x1f\x1b")  # the execution pane owns the keyboard until Esc
        t.expect("F1 Help")
        t.send("\x13\x11")
        t.expect("Saved comments.tee")
        t.exited()
    assert path.read_bytes() == commented


def import_session(binary, directory, *options):
    project = directory / "module project"
    project.mkdir()
    (project / "module").mkdir()
    (project / "module" / "test.tee").write_text(
        'function hello(n) do\n    return n + 1\nend\nfunction help() do end')
    (project / "main.tee").write_text("import module.test as test\na = test::")
    with Terminal(binary, project, "--standard", *options, "main.tee", columns=160,
                  env={"NO_COLOR": "1"}) as t:
        t.expect("F1 Help")
        t.send("\x1b[B\x1b[F\t")  # End of the call, then Tab
        t.expect("1/2  hello")
        t.send("\r(")
        t.expect("test::hello(\x1b[7mn\x1b[27m)")
        t.paste("41)\nPRINT(a)")
        t.send("\x1b[19~")
        t.expect("line 2:1 (entry)")
        t.send("\x1b[23~")  # F11
        frame = t.expect("line 2:5 (step)")
        assert b"test.tee" in frame and b"return n + 1" in frame and b"[Variables]" in frame, frame[-1500:]
        t.expect("n = 41")
        t.expect("e Evaluate")
        t.send("e")
        t.expect("Evaluate: ")
        t.send("n + )\r")
        t.expect("Eval error:")
        t.send("n + 1\r")
        assert b"line 2:5 (step)" in t.expect("=> 42")
        t.paste("n = 49")
        t.send("\r")
        assert b"[Output]" in t.expect("=> OK")
        t.send("\x1b")
        t.expect("e Evaluate")
        t.send("\t")  # inspect the updated frame after evaluation routed us to Output
        t.expect("[Variables]")
        t.expect("n = 49")
        t.send("o")
        assert b"PRINT(a)" in t.expect("line 3:1 (step)")
        t.send("c")
        assert b"[Output]" in t.expect("Debug finished")
        t.expect("50")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()


def final_evaluate_session(binary, directory, *options):
    script = directory / "final.tee"
    (directory / "finalmath.tee").write_text("function inc(n) do\n    return n + 1\nend")
    source = ('import finalmath as m\ncount = 0\n'
              'function tick() do\n    ::count = ::count + 1\n    return ::count + 40\nend\n'
              'if true then\n    return tick()\nend\ncount = 900')
    script.write_text(source)
    with Terminal(binary, directory, "--standard", *options, script.name, columns=120) as t:
        t.expect("F1 Help")
        for debug in (False, True):
            if debug:
                t.send("\x1b[19~")
                t.expect("line 2:1 (entry)")
                t.send("c")
                assert b"[Output]" in t.expect("Debug finished")
            else:
                t.send("\x1b[18~")
                assert b"[Output]" in t.expect("Run finished")
                t.expect("41")
            t.expect("e Evaluate")
            t.send("e")
            frame = t.expect("Evaluate: ")
            if b"count = 1" not in frame:
                frame = t.expect("count = 1")
            assert b"Globals" in frame, frame[-1500:]
            t.send("m::inc(count)\r")
            t.expect("=> 2")
            t.send("tick()\r")
            t.expect("=> 42")
            t.send("\x1b")
            t.expect("Esc Edit")
            t.send("\x1b")
            t.expect("F1 Help")
            t.send("\x1bo")
            t.expect("e Evaluate")
            t.send("ecount\r")
            t.expect("=> 2")
            t.send("\x1b[24~")
            t.expect("F1 Help")
        t.send("\x11")
        t.exited()
    assert script.read_text() == source


def external_shell_session(binary, directory, runtime, dap_shell):
    script = directory / "shell.tee"
    gate = directory / "finish-shell"
    command = ("echo live-out; echo live-err >&2; i=0; "
               "while [ ! -f finish-shell ] && [ $i -lt 150 ]; do sleep .05; i=$((i+1)); done; "
               "printf tail")
    script.write_text(f'x = 41\nr = SHELL({json.dumps(command)})\nreturn {{"value":x}}')
    with Terminal(binary, directory, "--standard", "--runtime", runtime, script.name, columns=180) as t:
        t.expect("F1 Help")
        for debug in (False, True):
            if debug:
                t.send("\x1b[19;5~\x1b[A\r")  # recall --show-shell from the run
                if not dap_shell:
                    t.expect("does not advertise --show-shell")
                    break
                t.expect("line 1:1 (entry)")
                t.send("c")
            else:
                t.send("\x1b[18;5~\t \r")  # Ctrl+F7, check --show-shell
            # The command cannot finish until both streams reach Output.
            t.expect("[stderr] live-out")
            t.expect("[stderr] live-err")
            gate.touch()
            assert b"[Output]" in t.expect(("Debug" if debug else "Run") + " finished")
            t.expect("[stderr] tail")
            if not debug:
                t.expect('{"value":41}')  # keep a single JSON encoding on newer adapters
            gate.unlink()
            if dap_shell:
                t.expect("e Evaluate")
                t.send("ex + 1\r")
                t.expect("=> 42")
                t.send("\x1b")
                t.expect("Esc Edit")
        t.send("\x11")
        t.exited()


def external_runtime_session(binary, directory, runtime):
    final_evaluate_session(binary, directory, "--runtime", runtime)
    import_session(binary, directory, "--runtime", runtime)
    project = directory / "source files"
    project.mkdir()
    script = project / "main.tee"
    script.write_text('PRINT("on disk")')
    (project / "math.tee").write_text("function inc(n) do\n    return n + 1\nend")
    marker = directory / "script-ran"
    source = (f'import math as m\nx = m::inc(41)\nWRITE_FILE({json.dumps(str(marker))}, "ran")\n'
              'PRINT("external-" + x)')
    # A broken environment override must not take precedence over the explicit executable.
    with Terminal(binary, directory, "--standard", "--runtime", runtime, str(script),
                  env={"FLATCODE_RUNTIME": "/no/such/runtime"}) as t:
        t.expect("F1 Help")
        t.send("\x01")
        t.paste(source)
        t.send("\x0b")
        help_text = subprocess.check_output([runtime, "--help"], text=True)
        external_check = any(line.strip().startswith("--check ") for line in help_text.splitlines())
        dap_shell = "--show-shell and --show-result apply" in help_text
        t.expect("Syntax OK (external runtime)" if external_check else "Syntax OK (bundled parser)")
        assert not marker.exists()
        t.send("\x1b[18~")
        assert b"[Output]" in t.expect("Run finished")
        t.expect("external-42")
        assert marker.read_text() == "ran"
        marker.unlink()
        t.send("ex + 1\r")
        t.expect("=> 43")
        assert not marker.exists()  # evaluation must not repeat the script
        t.send("\x1b")
        t.expect("Esc Edit")
        t.send("\x1b[19~")
        t.expect("line 2:1 (entry)")
        t.send("\x1b[21~")  # step over the imported function
        assert b"[Variables]" in t.expect("line 3:1 (step)")
        t.expect("x = 42")
        t.send("\x1b[B\x1b[20~c")  # set a live breakpoint on line 4, then continue
        t.expect("line 4:1 (breakpoint)")
        t.send("c")
        assert b"[Output]" in t.expect("Debug finished")
        t.expect("external-42")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x01")
        t.paste('PRINT("wait" + "ing")\nSLEEP(60000)')
        t.send("\x1b[18~")
        t.expect("waiting")
        t.send("\x1b")
        assert b"Run running" in t.expect("Alt+O Focus   F12 Stop")
        t.send("\x1b[24~")  # stop the running process
        t.expect("Execution stopped")
        t.send("\x1b[19~")
        t.expect("line 1:1 (entry)")
        t.send("\x1b[24~")  # stop while the adapter is paused
        t.expect("Execution stopped")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    assert script.read_text() == 'PRINT("on disk")'

    # Exercise module breakpoints configured before launch and added to a paused session.
    script.write_text("import math as m\na = 1\nx = m::inc(a)\nreturn m::inc(x)")
    next_tab = "\x1b[1;3C"
    f8, f9 = "\x1b[19~", "\x1b[20~"
    for before_launch in (True, False):
        with Terminal(binary, project, "--standard", "--runtime", runtime, script.name,
                      "math.tee", columns=240, env={"NO_COLOR": "1"}) as t:
            t.expect("F1 Help")
            if not before_launch:
                t.send(f8)
                t.expect("line 2:1 (entry)")
            t.send(next_tab + "\x1b[B" + f9)
            t.expect("Breakpoint set at line 2")
            t.send(next_tab + f8)
            if before_launch:
                t.expect("line 2:1 (entry)")
                t.send(f8)
            frame = t.expect("line 2:5 (breakpoint)")
            assert b"2*>" in frame and b"return n + 1" in frame, frame[-1500:]
            t.expect("math.tee")
            t.send(f9)  # Continue has already focused the paused module.
            t.expect("Breakpoint removed at line 2")
            t.send(f8)
            assert b"[Output]" in t.expect("Debug finished")
            t.send("\x11")
            t.exited()

    # Recalled options and quoted arguments must survive both argv and DAP serialization.
    state = directory / "state"
    history = state / "flatcode/run-args.history"
    history.parent.mkdir(parents=True)
    history.write_text('--show-shell\t--result-only\t{"label":"한 글"}\t"two words"\n')
    script.write_text('PRINT("value-", ::label, _ARGS.1)\nr = SHELL("echo shell-log")\n'
                      'return {"prop": ::label, "arg": _ARGS.1}')
    with Terminal(binary, directory, "--standard", "--runtime", runtime, str(script),
                  env={"XDG_STATE_HOME": str(state)}) as t:
        t.expect("F1 Help")
        t.send("\x1b[18;5~\x1b[A\r")
        assert b"[Output]" in t.expect("Run finished")
        t.expect('[stderr] shell-log')
        t.expect('{"prop":"한 글","arg":"two words"}')
        t.send("\x1b[19;5~\x1b[A\r")
        t.expect("External debugger: turn off")
        # The prompt focuses --result-only. Only older adapters also need --show-shell off.
        t.send(" \r" if dap_shell else " \x1b[Z \r")
        t.expect("line 1:1 (entry)")
        t.send("c")
        assert b"[Output]" in t.expect("Debug finished")
        t.expect("value- 한 글 two words")
        if dap_shell:
            t.expect("[stderr] shell-log")
        t.send("\x11")
        t.exited()

    external_shell_session(binary, directory, runtime, dap_shell)

    if external_check:
        script.write_text("import missing as m\nreturn m::value()")
        with Terminal(binary, directory, "--runtime", runtime, str(script)) as t:
            t.expect("F1 Help")
            t.send("\x0b")
            t.expect("Module 'missing' was not found")
            t.send("\x11")
            t.exited()


if __name__ == "__main__":
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/flatcode").resolve()
    with tempfile.TemporaryDirectory() as temp:
        if len(sys.argv) == 4 and sys.argv[2] == "--runtime":
            external_runtime_session(binary, Path(temp), str(Path(sys.argv[3]).resolve()))
            print("External runtime terminal session passed.")
            sys.exit(0)
        if sys.argv[2:] == ["--private-x11"]:
            private_x11_clipboard_roundtrip(binary, Path(temp))
            sys.exit(0)
        if sys.argv[2:] == ["--x11"]:
            x11_clipboard_roundtrip(binary, Path(temp))
            print("X11 clipboard round trip passed.")
            sys.exit(0)
        standard_session(binary, Path(temp))
        key_repeat_session(binary, Path(temp))
        help_shortcut_session(binary, Path(temp))
        file_browser_session(binary, Path(temp))
        file_tabs_session(binary, Path(temp))
        drag_file_tab_session(binary, Path(temp))
        reopen_tabs_session(binary, Path(temp))
        reopen_layout_session(binary, Path(temp))
        file_syntax_session(binary, Path(temp))
        current_file_split_session(binary, Path(temp))
        multi_file_split_session(binary, Path(temp))
        split_debug_session(binary, Path(temp))
        diff_session(binary, Path(temp))
        diff_browser_session(binary, Path(temp))
        vi_session(binary, Path(temp))
        vi_count_session(binary, Path(temp))
        vi_visual_session(binary, Path(temp))
        debug_session(binary, Path(temp))
        final_evaluate_session(binary, Path(temp))
        import_session(binary, Path(temp))
        argument_history_sessions(binary, Path(temp))
        runtime_option_sessions(binary, Path(temp))
        output_selection_session(binary, Path(temp))
        wrapped_output_session(binary, Path(temp))
        debug_output_selection_session(binary, Path(temp))
        output_image_session(binary, Path(temp))
        stop_session(binary, Path(temp))
        shell_session(binary, Path(temp))
        debug_shell_focus_session(binary, Path(temp))
        shell_focus_session(binary, Path(temp))
        output_resize_session(binary, Path(temp))
        shell_resize_session(binary, Path(temp))
        shell_wrap_session(binary, Path(temp))
        shell_application_session(binary, Path(temp))
        wheel_session(binary, Path(temp))
        editor_mouse_session(binary, Path(temp))
        extend_drag_session(binary, Path(temp))
        drag_scroll_session(binary, Path(temp))
        line_comment_session(binary, Path(temp))
        terminal_selection_session(binary, Path(temp))
        terminal_copy_menu_session(binary, Path(temp))
        local_clipboard_session(binary, Path(temp))
        forwarded_x11_clipboard_session(binary, Path(temp))
    print("All 53 terminal sessions passed.")
