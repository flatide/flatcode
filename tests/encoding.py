"""Check Flatcode's encoding picker and saved bytes on a real PTY."""

import codecs
from pathlib import Path
import sys
import tempfile

from terminal import Terminal


def unicode_menu(binary, root):
    path = root / "unicode.txt"
    text = "한글\r\n😀\r\n"
    path.write_bytes(text.encode("utf-8-sig"))
    with Terminal(binary, root, "--standard", path.name) as t:
        t.expect("한글")
        t.expect("[UTF-8 BOM]")
        t.send("a\x13")
        t.expect("Saved " + path.name)
        text = "a" + text
        assert path.read_bytes() == text.encode("utf-8-sig")

        # Click inside the encoding label on the 96x24 terminal.
        t.left("down", 65, 23)
        t.left("up", 65, 23)
        t.expect("Encoding")
        t.send("3")
        t.expect("EDIT [+]  " + path.name)
        t.expect("[UTF-16 LE]")
        assert path.read_bytes() == text.encode("utf-8-sig")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("\x1b")
        t.expect("[UTF-16 LE]")
        t.send("\x13")
        t.expect("Saved " + path.name)
        t.send("\x11")
        t.exited()
    assert path.read_bytes() == codecs.BOM_UTF16_LE + text.encode("utf-16-le")

    with Terminal(binary, root, "--vi", path.name) as t:
        t.expect("a한글")
        t.expect("[UTF-16 LE]")
        t.send("\x05")  # Ctrl+E
        t.expect("Encoding")
        t.send("\x1b[B\x1b")
        t.expect("F1 Help")
        t.send(":encoding\r")
        t.expect("Encoding")
        t.send("4")
        t.expect("[UTF-16 BE]")
        t.send(":wq\r")
        t.exited()
    assert path.read_bytes() == codecs.BOM_UTF16_BE + text.encode("utf-16-be")


def korean_tabs(binary, root):
    first, second = root / "legacy.txt", root / "other.txt"
    original = "안녕하세요\r\n"
    extended = "뷁한글"
    first.write_bytes(original.encode("euc-kr"))
    second.write_bytes(extended.encode("utf-8"))
    with Terminal(binary, root, "--vi", first.name, second.name) as t:
        t.expect("안녕하세요")
        t.expect("[EUC-KR]")
        t.send(":set fenc=utf-8\r")
        t.expect("VI NORMAL [+]  " + first.name)
        t.expect("[UTF-8]")
        t.send(":tabnext\r")
        t.expect("VI NORMAL  " + second.name)
        t.send(":set fenc=cp949\r")
        t.expect("[CP949]")
        t.send(":wq\r")
        t.expect("VI NORMAL [+]  " + first.name)
        t.expect("[UTF-8]")
        assert first.read_bytes() == original.encode("euc-kr")
        t.send(":wq\r")
        t.exited()
    assert first.read_bytes() == original.encode("utf-8")
    assert second.read_bytes() == extended.encode("cp949")


def rejected_conversion(binary, root):
    path = root / "emoji.txt"
    original = "안녕 😀".encode("utf-8")
    path.write_bytes(original)
    with Terminal(binary, root, "--standard", path.name) as t:
        t.expect("[UTF-8]")
        t.send("\x05")
        t.expect("Encoding")
        t.send("5")
        t.expect("Cannot encode")
        t.send("\x13")
        t.expect("Saved " + path.name)
        t.send("\x11")
        t.exited()
    assert path.read_bytes() == original


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        unicode_menu(binary, root)
        korean_tabs(binary, root)
        rejected_conversion(binary, root)
    print("File encoding PTY checks passed")
