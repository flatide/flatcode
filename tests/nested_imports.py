"""Check ProperTee v0.47.0 nested imports on a PTY, optionally with a real LSP and DAP."""

import argparse
import os
from pathlib import Path
import tempfile

from terminal import Terminal


def module_tab(binary, root, *options):
    # Open just the intermediate module. Its imports must resolve from above shop/.
    with Terminal(binary, root / "shop", "--standard", *options, "invoice.tee", columns=200) as t:
        t.expect("F1 Help")
        t.send("\x0b")
        t.expect("Syntax OK (external runtime)" if options else "Syntax OK")
        t.send("\x1b[B" * 2 + "\x1b[F" + "\x1b[D" * 4 + "\x1bg")  # Alt+G on inc
        assert b"math.2.tee" in t.expect("Ln 1  Col 10")
        t.send("\x1b[1;3C\x01")
        t.paste("import shop.math.2 as m\nm::")
        t.send("\t")
        t.expect("1/1  inc")
        t.send("\r(")
        t.expect("m::inc(\x1b[7mn\x1b[27m)")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()


def run_and_debug(binary, root, *options):
    with Terminal(binary, root, "--standard", *options, "main.tee", "shop/math.2.tee",
                  columns=240, env={"NO_COLOR": "1"}) as t:
        t.expect("F1 Help")
        t.send("\x0b")
        t.expect("Syntax OK (external runtime)" if options else "Syntax OK")
        t.send("\x1b[18~")
        t.expect("Run finished")
        t.expect("nested-42")
        t.send("\x1b")
        t.expect("F1 Help")
        next_tab = "\x1b[1;3C"
        t.send(next_tab + "\x1b[B\x1b[20~")  # F9 in a module not imported by main.
        t.expect("Breakpoint set at line 2")
        t.send(next_tab + "\x1b[19~")
        t.expect("line 2:1 (entry)")
        t.send("s")
        assert b"return m::inc(n)" in t.expect("line 3:5 (step)")
        t.send("c")
        frame = t.expect("line 2:5 (breakpoint)")
        assert b"2*>" in frame and b"return n + 1" in frame, frame[-1500:]
        t.expect("n = 41")
        t.send("c")
        t.expect("Debug finished")
        t.expect("nested-42")
        t.send("\x11")
        t.exited()


def failed_check(binary, root, *options):
    # Disable live diagnostics here so only Ctrl+K can satisfy the expectation.
    (root / "main.tee").write_text("import shop.math.3 as other\n\nimport shop.invoice as m")
    for source, message in [
        ("import shop.missing as x", "Module 'shop.missing' was not found"),
        ("import shop.invoice as x", "Circular import: shop.invoice -> shop.math.2 -> shop.invoice"),
    ]:
        (root / "shop/math.2.tee").write_text(source)
        with Terminal(binary, root, "--standard", *options, "main.tee", columns=96,
                      env={"FLATCODE_PROPERTEE_LSP": ""}) as t:
            t.expect("F1 Help")
            t.send("\x0b")
            t.expect("Ln 3  Col 1")
            frame = t.expect(message) + t.expect("\x1b[?25h")
            assert b"shop/math.2.tee:1:1" in frame, frame[-1500:]
            t.send("\x11")
            t.exited()


def live_diagnostic(binary, root, *options):
    # A deep failure is reported on the entry's import, and fixing the leaf
    # must refresh the entry tab without editing it or restarting the server.
    (root / "main.tee").write_text("import shop.invoice as m\nPRNT(m::total(41))")
    (root / "shop/math.2.tee").write_text("import shop.invoice as x")
    with Terminal(binary, root, "--standard", *options, "main.tee", "shop/math.2.tee",
                  columns=80) as t:
        t.expect("LSP 1:1 ")
        assert b"math.2.tee" in t.expect("Circular import:")
        next_tab = "\x1b[1;3C"
        t.send(next_tab + "\x01")
        t.paste("function inc(n) do return n + 1 end")
        t.send("\x13")
        t.expect("Saved shop/math.2.tee")
        t.send(next_tab)
        t.expect("LSP 2:1 unknown function 'PRNT'")
        t.send("\x11")
        t.exited()


def sessions(binary, *options):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "shop").mkdir()
        # The same alias refers to different modules in the two source files.
        (root / "main.tee").write_text('import shop.invoice as m\nPRINT("nested-" + m::total(41))')
        (root / "shop/invoice.tee").write_text(
            "import shop.math.2 as m\nfunction total(n) do\n    return m::inc(n)\nend")
        (root / "shop/math.2.tee").write_text("function inc(n) do\n    return n + 1\nend")
        (root / "shop/math.3.tee").write_text("function other(n) do return n + 2 end")
        module_tab(binary, root, *options)
        run_and_debug(binary, root, *options)
        failed_check(binary, root, *options)
        if options:
            live_diagnostic(binary, root, *options)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("editor", type=Path)
    parser.add_argument("runtime", type=Path, nargs="?", help="propertee2 supporting spec v0.47.0")
    args = parser.parse_args()
    os.environ.pop("FLATCODE_PROPERTEE_LSP", None)
    editor = args.editor.resolve()
    sessions(editor)
    if args.runtime:
        sessions(editor, "--runtime", str(args.runtime.resolve()))
    print("Nested import terminal sessions passed.")
