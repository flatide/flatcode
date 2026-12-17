"""Check Python and Bash diagnostics and completion on a PTY with a local stdio language server."""

import json
from pathlib import Path
import shlex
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


def server(extension):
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
        print("Python and Bash LSP terminal sessions passed.")
