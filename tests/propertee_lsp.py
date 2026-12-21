"""Exercise Flatcode with a real propertee2 --lsp server on a Unix PTY."""

import argparse
import os
from pathlib import Path
import shlex
import tempfile

from terminal import Terminal


def language_session(binary, root, runtime):
    main = root / "작업 #1.tee"
    initial = "function twice(n) do\n    return n * 2\nend"
    main.write_text(initial, encoding="utf-8")
    project = root / "second project"
    project.mkdir()
    (project / "util.tee").write_text(
        "function _internal() do end\nfunction hello(n) do end\nfunction help() do end")
    second = project / "other.tee"
    second.write_text("import util as m\nLENN(1)")
    with Terminal(binary, root, "--standard", "--runtime", runtime, main.name, str(second)) as t:
        # User functions are plain identifiers until the server classifies them.
        t.expect("\x1b[38;5;12mtwice")
        t.send("\x01")
        t.paste("PROG")
        t.send("\t\x01")  # Replace the buffer while completion may still be in flight.
        prefix = 'PRINT("😀한"); '
        t.paste(prefix + "PRNT(1)")
        # The server counts two UTF-16 units for the emoji, the editor one character.
        t.expect(f"LSP 1:{len(prefix) + 1} unknown function 'PRNT'")
        assert main.read_text(encoding="utf-8") == initial

        t.send("\x01")
        t.paste("g = 12\n::")
        t.send("\t")
        t.expect("1/3  _ARGS")  # Global properties are public even with a leading _.
        t.send("\x1b\x01")
        t.paste("SHELL(")
        t.expect("SHELL(\x1b[7mcmd\x1b[27m)")
        t.send("ctx,")
        t.expect("SHELL(ctx, \x1b[7mcmd\x1b[27m)")

        t.send("\x01")
        t.paste(prefix + "PROG")
        t.send("\t")
        t.expect("PROGRESS")
        t.send("(")
        t.expect("PROGRESS(\x1b[7mvalue\x1b[27m)")
        t.send("1)\x13")
        t.expect("Saved " + main.name)

        # The other tab has its own diagnostics and import directory.
        t.send("\x1b[1;3C")
        t.expect("LSP 2:1 unknown function 'LENN'")
        t.send("\x01")
        t.paste("import util as m\nm::")
        t.send("\t")
        t.expect("1/2  hello")  # Hide private module functions.
        t.send("\r(")
        t.expect("m::hello(\x1b[7mn\x1b[27m)")
        t.send("42)\x13\x11")
        t.exited()
    assert main.read_text(encoding="utf-8") == prefix + "PROGRESS(1)"
    assert second.read_text() == "import util as m\nm::hello(42)"


def untitled_session(binary, root, runtime):
    project = root / "unsaved"
    project.mkdir()
    with Terminal(binary, project, "--standard", "--runtime", runtime) as t:
        t.expect("F1 Help")
        t.paste("x=1\nreturn x")
        t.send("\x1bOS")
        t.expect("File type for formatting")
        t.send("\r")
        t.expect("Formatted")
        t.send("\x0b")
        t.expect("Syntax OK (external runtime)")
        t.send("\x1b[F\x1b[D\x1bg")
        t.expect("Ln 1  Col 1")
        t.send("\x01")
        t.paste("x=)")
        t.send("\x0b")
        t.expect("[untitled]: syntax error at 1:3")
        t.send("\x01")
        t.paste("PRNT(1)")
        t.expect("LSP 1:1 unknown function 'PRNT'")

        # Two unnamed tabs must not overwrite one another on the shared server.
        t.send("\x0e")
        t.expect("[Plain Text]")
        t.left("down", 75, 23)
        t.left("up", 75, 23)
        t.expect("File type")
        t.send("1")
        t.paste("LENN(2)")
        t.expect("LSP 1:1 unknown function 'LENN'")
        t.send("\x1b[1;3C")
        t.expect("LSP 1:1 unknown function 'PRNT'")
        assert not list(project.iterdir())
        t.send("\x11")
        for _ in range(2):
            t.expect("Unsaved changes")
            t.send("d")
        t.exited()


def module_save_session(binary, root, runtime):
    # Log starts and exits without intercepting the server's protocol stream.
    wrapper = root / "observe.sh"
    wrapper.write_text("""echo start >> "$0.log"
"$1" --lsp
status=$?
echo "$status" >> "$0.log"
exit "$status"
""")
    env = {"FLATCODE_PROPERTEE_LSP": shlex.join(["/bin/sh", str(wrapper), runtime])}
    importer = root / "importer.tee"
    module = root / "util.tee"
    source = "import util as m\nPRNT(m::value())"
    importer.write_text(source)
    module.write_text("function value() do return 1 end")
    next_tab = "\x1b[1;3C"
    warning = "LSP 2:1 unknown function 'PRNT'"
    with Terminal(binary, root, "--standard", importer.name, module.name, env=env) as t:
        t.expect(warning)
        # Saving the module must refresh the untouched importer's diagnostics.
        for edit, expected in [
            ("break", "LSP 1:1 Runtime Error at "),
            ("function value() do return 2 end", warning),
        ]:
            t.send(next_tab + "\x01")
            t.paste(edit)
            t.send("\x13")
            t.expect("Saved " + module.name)
            t.send(next_tab)
            t.expect(expected)
        t.send("\x11")
        t.exited()
    assert importer.read_text() == source
    # propertee2 --lsp exits with 0 only if it received shutdown.
    assert (root / "observe.sh.log").read_text().splitlines() == ["start", "0"]


def many_tabs_session(binary, root, runtime):
    # Opening a session larger than the writer's channel must not disconnect it.
    names = [f"batch_{n}.tee" for n in range(48)]
    for n, name in enumerate(names):
        (root / name).write_text(f"PRNT{n}(1)\n" + "// input\n" * 250)
    with Terminal(binary, root, "--standard", "--runtime", runtime, *names) as t:
        t.expect("LSP 1:1 unknown function 'PRNT0'")
        t.send("\x1b[1;3D")
        t.expect("LSP 1:1 unknown function 'PRNT47'")
        t.send("\x11")
        t.exited()


def native_actions_session(binary, root, *options):
    # The same operations work with a full server, a base server or no server.
    path = root / "native.tee"
    path.write_text("PROGRESS(1+2)\nx=42\nreturn x")
    with Terminal(binary, root, "--standard", *options, path.name, env={"LC_ALL": "C"}) as t:
        t.expect("F1 Help")
        t.send("\x1bh")
        t.expect("PROGRESS(value)")
        t.send("\x1bOS")
        t.expect("Formatted")
        t.send("\x13")
        t.expect("Saved native.tee")
        t.send("\x1b[B\x1b[B\x1b[F\x1b[D")
        t.expect("Ln 3  Col 8")
        t.send("\x1bg")
        t.expect("Ln 2  Col 1")
        t.send("\x1b[18~")
        assert b"[Output]" in t.expect("Run finished")
        t.expect("42")
        t.send("\x11")
        t.exited()
    assert path.read_text() == "PROGRESS(1 + 2)\nx = 42\nreturn x"


def extended_actions_session(binary, root, runtime):
    project = root / "모듈 #1"
    project.mkdir()
    main = project / "main.tee"
    module = project / "util.tee"
    imported = "import util as m"
    main.write_text(imported + "\nm::read(1)")
    saved = "// Original documentation.\nfunction read(n) do return n end"
    module.write_text(saved)
    switch = "\x1b[1;3C"
    with Terminal(binary, project, "--standard", "--runtime", runtime, main.name, module.name,
                  env={"LC_ALL": "ko_KR.UTF-8"}) as t:
        t.expect("F1 Help")
        t.send("\x1b[B" + "\x1b[C" * 3 + "\x1bh")
        t.expect("Original documentation.")  # Only the server supplies doc comments.

        # Request hover immediately, before the ordinary didChange debounce expires.
        t.send(switch + "\x01")
        t.paste("\n// Live documentation.\nfunction read(input) do return input end")
        t.send(switch + "\x1bh")
        t.expect("m::read(input)")
        t.expect("Live documentation.")
        t.send("\x1bg")
        t.expect("Ln 3  Col 10")

        # A reference to m navigates to its alias, then to the open module's start.
        t.send(switch + "\x1b[H\x1bg")
        t.expect(f"Ln 1  Col {len(imported)}")
        t.send("\x1bg")
        t.expect("EDIT [+]  util.tee")
        t.expect("Ln 1  Col 1")

        # Do not flash the old parameter from disk before the server responds.
        t.send(switch + "\x01")
        t.paste(imported + "\nm::read")
        t.expect("Ln 2  Col 8")
        t.send("(")
        before = t.expect("m::read(\x1b[7minput\x1b[27m)")
        assert b"m::read(\x1b[7mn\x1b[27m)" not in before

        # A new unsaved name must also be visible to completion and signature help.
        t.send(switch + "\x01")
        t.paste("function added(live) do return live end\nfunction _hidden() do end")
        t.send(switch + "\x01")
        t.paste(imported + "\nm::")
        t.send("\t")
        t.expect("1/1  added")
        t.send("\r(")
        t.expect("m::added(\x1b[7mlive\x1b[27m)")

        # read() is still on disk but missing from the open module. A successful
        # null hover must not fall back to the old signature from disk.
        t.send("\x01")
        t.paste(imported + "\nm::read(1)")
        t.send("\x1b[H" + "\x1b[C" * 3 + "\x1bg")
        t.expect("No definition found")
        t.expect("\x1b[?25h")
        t.send("\x1bh")
        t.expect("\x1b[?25h")  # Keypress redraw.
        assert b"m::read(n)" not in t.expect("\x1b[?25h")  # Server reply.

        t.send("\x01")
        t.paste('s="😀한"+"x"\nPRINT(s)')
        t.send("\x1bOS")
        t.expect("Formatted")
        t.send("\x1b[A\x1b[H\x1bh")
        t.expect("전역 변수 s · 1행")
        t.send("\x13")
        t.expect("Saved " + main.name)
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    assert module.read_text() == saved
    assert main.read_text(encoding="utf-8") == 's = "😀한" + "x"\nPRINT(s)'


def legacy_session(binary, root):
    runtime = root / "legacy-runtime"
    runtime.write_text("""#!/bin/sh
if [ "$1" = --help ]; then
    echo '  --check   Check syntax'
else
    echo "$@" >> "$0.unexpected"
    exit 1
fi
""")
    runtime.chmod(0o700)
    with Terminal(binary, root, "--standard", "--runtime", str(runtime), "legacy.tee") as t:
        t.expect("F1 Help")
        t.send("PRI\t")
        t.expect("1/2  PRINT")
        t.send("\r(")
        t.expect("PRINT(\x1b[7margs...\x1b[27m)")
        t.send("1)\x13\x11")
        t.exited()
    assert not (root / "legacy-runtime.unexpected").exists()
    assert (root / "legacy.tee").read_text() == "PRINT(1)"


def disconnected_session(binary, root):
    env = {"FLATCODE_PROPERTEE_LSP": "/usr/bin/false"}
    with Terminal(binary, root, "--standard", "offline.tee", env=env) as t:
        t.expect("LSP: Language server disconnected")
        t.send("PRI\t")
        t.expect("1/2  PRINT")
        t.send("\r(1)\x13\x11")
        t.exited()
    assert (root / "offline.tee").read_text() == "PRINT(1)"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("editor", type=Path)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("--extended", action="store_true",
                        help="Require server-side hover, go to definition and formatting")
    args = parser.parse_args()
    os.environ.pop("FLATCODE_PROPERTEE_LSP", None)
    with tempfile.TemporaryDirectory() as directory:
        editor = args.editor.resolve()
        engine = str(args.runtime.resolve())
        native_actions_session(editor, Path(directory))
        native_actions_session(editor, Path(directory), "--runtime", engine)
        if args.extended:
            extended_actions_session(editor, Path(directory), engine)
        language_session(editor, Path(directory), engine)
        untitled_session(editor, Path(directory), engine)
        module_save_session(editor, Path(directory), engine)
        many_tabs_session(editor, Path(directory), engine)
        legacy_session(editor, Path(directory))
        disconnected_session(editor, Path(directory))
    print("ProperTee LSP and legacy runtime terminal sessions passed.")
