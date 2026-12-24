"""Exercise Flatcode on a PTY with a local stdio language server."""

import json
from pathlib import Path
import shlex
import signal
import sys
import tempfile


SOURCE = "'😀'; pr"


def receive(method):
    headers = {}
    while line := sys.stdin.buffer.readline().strip():
        name, value = line.split(b":", 1)
        headers[name.lower()] = value
    message = json.loads(sys.stdin.buffer.read(int(headers[b"content-length"])))
    assert message["jsonrpc"] == "2.0" and message["method"] == method, message
    return message


def send(**fields):
    payload = json.dumps(dict(jsonrpc="2.0", **fields)).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(payload)}\r\n\r\n".encode() + payload)
    sys.stdout.buffer.flush()


def action_server():
    init = receive("initialize")
    caps = init["params"]["capabilities"]["textDocument"]
    assert caps["definition"]["linkSupport"] and "formatting" in caps and "hover" in caps
    send(id=init["id"], result=dict(capabilities=dict(
        definitionProvider=True, hoverProvider={}, documentFormattingProvider=True)))
    receive("initialized")
    doc = receive("textDocument/didOpen")["params"]["textDocument"]
    assert doc["languageId"] == "propertee"
    request = receive("textDocument/hover")
    assert request["params"]["position"] == dict(line=0, character=0)
    send(id=request["id"], result=dict(contents=dict(kind="plaintext", value="Server help for PROGRESS")))
    request = receive("textDocument/formatting")
    assert request["params"]["options"]["insertSpaces"]

    def span(row, start, end):
        return dict(start=dict(line=row, character=start), end=dict(line=row, character=end))

    # Different from the built-in formatter so a local fallback cannot pass.
    send(id=request["id"], result=[dict(range=span(0, i, i), newText="  ") for i in (11, 10)])
    change = receive("textDocument/didChange")
    assert change["params"]["contentChanges"] == [{"text": "PROGRESS(1  +  2)"}]
    receive("textDocument/didSave")
    send(id=receive("textDocument/formatting")["id"], result=None)
    send(id=receive("textDocument/formatting")["id"], result=[])
    request = receive("textDocument/formatting")
    send(id=request["id"], result=[dict(range=span(0, 99, 100), newText=" ")])
    request = receive("textDocument/formatting")
    send(id=request["id"], result=[dict(range=span(0, 0, 8), newText="PRINT")])
    delayed = receive("textDocument/definition")
    send(method="textDocument/publishDiagnostics", params=dict(
        uri=doc["uri"], version=change["params"]["textDocument"]["version"],
        diagnostics=[dict(range=span(0, 0, 1), message="Waiting for navigation")]))
    moved = receive("textDocument/hover")
    assert moved["params"]["position"] == dict(line=0, character=1)
    send(id=delayed["id"], result=dict(uri=doc["uri"], range=span(0, 5, 6)))
    send(id=moved["id"], result=dict(contents="Still here"))
    request = receive("textDocument/definition")
    assert request["params"]["position"] == dict(line=0, character=0)
    send(id=request["id"], result=[dict(
        targetUri=Path("정의 #1.tee").resolve().as_uri(),
        targetRange=span(1, 0, 22), targetSelectionRange=span(1, 9, 13))])
    receive("textDocument/didOpen")
    receive("textDocument/didClose")
    receive("textDocument/didClose")
    send(id=receive("shutdown")["id"], result=None)
    receive("exit")


def action_session(binary, root):
    from terminal import Terminal
    path = root / "actions.tee"
    path.write_text("PROGRESS(1+2)")
    (root / "정의 #1.tee").write_text("// source\nfunction work() do end", encoding="utf-8")
    command = shlex.join([sys.executable, "-IB", str(Path(__file__).resolve()), "--server", "tee"])
    with Terminal(binary, root, "--standard", path.name, env={"FLATCODE_PROPERTEE_LSP": command}) as t:
        t.expect("F1 Help")
        t.send("\x1bh")
        t.expect("Server help for PROGRESS")
        t.send("\x1bOP")
        t.expect("ProperTee LSP | Hover, Definition, Format")
        t.send("\x1b")
        t.expect("F1 Help")
        t.send("\x1bOS")
        t.expect("Formatted")
        t.send("\x13")
        t.expect("Saved " + path.name)
        t.send("\x1bOS")
        t.expect("Format stopped: language server declined formatting")
        t.send("\x1bOS")
        t.expect("Already formatted")
        t.send("\x1bOS")
        t.expect("Format stopped: invalid language server edits")
        t.send("\x1bOS")
        t.expect("Format stopped")
        t.send("\x1bg")
        t.expect("Waiting for navigation")
        t.send("\x1b[C\x1bh")
        frame = t.expect("Still here").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"Ln 1  Col 2" in frame, frame[-600:]
        t.send("\x1b[H")
        t.send("\x1bg")
        t.expect("Ln 2  Col 10")
        t.send("\x11")
        t.exited()
    assert path.read_text() == "PROGRESS(1  +  2)"


def color_server():
    init = receive("initialize")
    legend = dict(tokenTypes=["namespace", "function", "parameter"], tokenModifiers=[])
    send(id=init["id"], result=dict(capabilities=dict(
        semanticTokensProvider=dict(full=True, legend=legend))))
    receive("initialized")
    receive("textDocument/didOpen")
    method = "textDocument/semanticTokens/full"
    namespaces = [1, 7, 4, 0, 0,   # util
                  0, 8, 1, 0, 0,   # m after as
                  1, 0, 1, 0, 0]   # m before ::
    send(id=receive(method)["id"], result=dict(data=namespaces + [0, 3, 4, 1, 0]))
    receive("textDocument/didChange")
    request = receive(method)
    # The test saves only after checking the intermediate frame. No timing race.
    receive("textDocument/didSave")
    send(id=request["id"], result=dict(data=namespaces + [0, 3, 4, 2, 0]))
    receive("textDocument/didChange")
    send(id=receive(method)["id"], result=None)
    receive("textDocument/didSave")
    receive("textDocument/didClose")
    send(id=receive("shutdown")["id"], result=None)
    receive("exit")


def color_session(binary, root):
    from terminal import Terminal
    path = root / "colors.tee"
    path.write_text("//\nimport util as m\nm::read(1)")
    command = shlex.join([sys.executable, "-IB", str(Path(__file__).resolve()), "--server", "colors"])
    with Terminal(binary, root, "--standard", path.name, env={"FLATCODE_PROPERTEE_LSP": command}) as t:
        t.expect("\x1b[38;5;12mread")
        t.send("\x1b[F")
        t.expect("Ln 1  Col 3")
        t.send("한")  # Shift all semantic spans by three bytes, one UTF-16 unit.
        edit = t.expect("EDIT [+]").rsplit(b"\x1b[?25l", 1)[-1]
        assert "//한".encode() in edit, edit[:400]
        # The incremental frame leaves the two unchanged module rows on screen.
        assert b"\x1b[2;1H" not in edit and b"\x1b[3;1H" not in edit, edit[:400]
        # Force a full redraw before the server replies to check the stored colors.
        t.resize(24, 100)
        t.process.send_signal(signal.SIGWINCH)
        frame = t.expect("EDIT [+]").rsplit(b"\x1b[?25l", 1)[-1]
        assert b"\x1b[38;5;5mutil" in frame, frame[:400]
        assert frame.count(b"\x1b[38;5;5mm") == 2, frame[:400]
        assert b"\x1b[38;5;12mread" in frame, frame[:400]
        t.send("\x13")
        t.expect("\x1b[38;5;6mread")  # A new server classification must still win.
        t.send("\x7f")
        t.expect("\x1b[38;5;6mread")
        t.expect("m::read(")  # A null result removes all semantic colors.
        t.send("\x13")
        t.expect("Saved " + path.name)
        t.send("\x11")
        t.exited()


def server(extension):
    if extension == "colors":
        return color_server()
    if extension == "tee":
        return action_server()
    is_bash = extension == "sh"
    init = receive("initialize")
    send(id=init["id"], result=dict(capabilities=dict(textDocumentSync=1, completionProvider={})))
    receive("initialized")
    doc = receive("textDocument/didOpen")["params"]["textDocument"]
    assert doc["languageId"] == ("shellscript" if is_bash else "python") and doc["text"] == SOURCE
    assert doc["uri"].endswith("/sample%20%23." + extension)

    def diagnostic(version, message):
        # The emoji occupies two UTF-16 units but only one editor character.
        span = dict(start=dict(line=0, character=6), end=dict(line=0, character=8))
        issue = dict(range=span, message=message, severity=1)
        send(method="textDocument/publishDiagnostics",
             params=dict(uri=doc["uri"], version=version, diagnostics=[issue]))

    diagnostic(doc["version"], "Initial issue")
    change = receive("textDocument/didChange")["params"]
    assert change["contentChanges"] == [{"text": SOURCE + "i"}]
    version = change["textDocument"]["version"]
    assert version > doc["version"]
    diagnostic(doc["version"], "Stale issue")
    diagnostic(version, "Current issue")
    req = receive("textDocument/completion")
    assert req["params"]["position"] == dict(line=0, character=9)
    label = "printf" if is_bash else "print"
    send(id=req["id"], result=dict(items=[dict(label=label), dict(label="input")]))
    sys.stdin.buffer.read()


def session(binary, root, extension, key, word):
    from terminal import Terminal

    path = root / ("sample #." + extension)
    path.write_text(SOURCE, encoding="utf-8")
    command = shlex.join([sys.executable, "-IB", str(Path(__file__).resolve()), "--server", extension])
    with Terminal(binary, root, "--standard", path.name, env={key: command}) as t:
        t.expect("LSP 1:6 Initial issue")
        t.send("\x1b[Fi")  # End, then append to the identifier without saving.
        assert b"Stale issue" not in t.expect("LSP 1:6 Current issue")
        assert path.read_text(encoding="utf-8") == SOURCE
        t.send("\t")
        t.expect("1/1  " + word)
        t.send("\r\x13")
        t.expect("Saved " + path.name)
        t.send("\x11")
        t.exited()
    assert path.read_text(encoding="utf-8") == "'😀'; " + word


if __name__ == "__main__":
    if sys.argv[1] == "--server":
        server(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(sys.argv[1]).resolve()
            session(binary, Path(directory), "py", "FLATCODE_PYTHON_LSP", "print")
            session(binary, Path(directory), "sh", "FLATCODE_BASH_LSP", "printf")
            action_session(binary, Path(directory))
            color_session(binary, Path(directory))
        print("Python, Bash and ProperTee LSP terminal sessions passed.")
