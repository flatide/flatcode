"""Exercise per-tab file types on unsaved buffers using the built editor on a PTY."""

from pathlib import Path
import sys
import tempfile

from terminal import Terminal


ENV = {"FLATCODE_PROPERTEE_LSP": "", "FLATCODE_PYTHON_LSP": "", "FLATCODE_PYTHON": sys.executable}
F4 = "\x1bOS"
NEXT_TAB = "\x1b[1;3C"
WHITE = "\x1b[38;5;15m"
CYAN = "\x1b[38;5;14m"
GREEN = "\x1b[38;5;10m"


def select_type(t, keys, trigger=":filetype\r"):
    t.send(trigger)
    hint = {F4: " for formatting", "\x0b": " for syntax check"}.get(trigger, "")
    t.expect("File type" + hint)
    t.send(keys)


def save_as(t, name):
    t.send("\x13")
    t.expect("Save as: ")
    t.paste(name)
    t.send("\r")
    t.expect("Saved " + name)


def independent_tabs(binary, root):
    script = 'PRINT("한글",7)'
    data = '{"n":[1,2]}'
    with Terminal(binary, root, "--standard", "--no-session", env=ENV) as t:
        t.expect("F1 Help")
        t.paste(script)
        t.expect(WHITE + script)
        select_type(t, "\r", trigger="\x0b")  # Ctrl+K defaults to checking as ProperTee
        t.expect(CYAN + "PRINT")
        t.expect(GREEN + '"한글"')
        t.expect("[ProperTee]")
        t.expect("Syntax OK")
        t.send(F4)
        t.expect("Formatted")

        t.send("\x0e")  # Ctrl+N starts another untitled buffer in Auto
        t.expect("[untitled]")
        t.paste(data)
        t.expect(WHITE + data)
        select_type(t, "\x1b", trigger=F4)
        t.expect(WHITE + data)
        t.expect("[Plain Text]")
        t.expect("F1 Help")
        select_type(t, "2", trigger=F4)
        t.expect(GREEN + '"n"')
        t.expect("[JSON]")
        t.expect("Formatted")
        assert not list(root.iterdir()), "formatting should not save an untitled buffer"

        t.send(NEXT_TAB)
        t.expect(CYAN + "PRINT")
        t.expect("[ProperTee]")
        save_as(t, "script.txt")
        select_type(t, "7", trigger=F4)
        t.expect(WHITE + 'PRINT("한글", 7)')
        t.expect("Formatting is off for plain text")

        t.send(NEXT_TAB)
        t.expect(GREEN + '"n"')
        t.expect("[JSON]")
        save_as(t, "data.json")
        t.send("\x11")
        t.exited()
    assert (root / "script.txt").read_text() == 'PRINT("한글", 7)'
    assert (root / "data.json").read_text() == '{\n    "n": [\n        1,\n        2\n    ]\n}'


def vi_and_menu(binary, root):
    with Terminal(binary, root, "--vi", "--no-session", env=ENV) as t:
        t.expect("VI NORMAL")
        t.send(":set ft=json\r")
        t.expect("[JSON]")
        t.send("i")
        t.expect("VI INSERT")
        t.paste("[1,2]")
        t.send("\x1b")
        t.expect("VI NORMAL")
        select_type(t, "\x1b[B\x1b")  # Moving the highlight then cancelling keeps JSON
        t.expect("F1 Help")
        t.send(":format\r")
        t.expect("Formatted")
        select_type(t, "0")
        t.expect("[Plain Text]")
        select_type(t, "0", trigger="\x0b")
        t.expect("Syntax checking is off for plain text")
        select_type(t, "\x1b[B\r")  # Auto -> ProperTee
        t.expect("[ProperTee]")
        t.send(":w vi.txt\r")
        t.expect("Saved vi.txt")
        t.send(":q\r")
        t.exited()
    assert (root / "vi.txt").read_text() == "[\n    1,\n    2\n]"


def python_script(binary, root):
    with Terminal(binary, root, "--standard", "--no-session", env=ENV) as t:
        t.expect("[Plain Text]")
        # At 96x24 the status label occupies row 23 and the menu spans rows 15-22.
        t.left("down", 75, 23)
        t.left("up", 75, 23)
        t.expect("File type")
        t.left("down", 81, 18)
        t.left("up", 81, 18)
        t.expect("[Python]")
        t.paste('print("unsaved-" + "python")')
        t.expect(CYAN + "print")
        t.send("\x0b")
        t.expect("Syntax OK (Python)")
        t.send("\x1b[18~")  # F7
        assert b"[Output]" in t.expect("Run finished")
        t.expect("unsaved-python")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        independent_tabs(binary, root)
        vi_and_menu(binary, root)
        python_script(binary, root)
    print("File type PTY checks passed")
