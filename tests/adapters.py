"""Test script checks, execution, and stdio debugging on a PTY without third-party packages."""

import itertools
import json
from pathlib import Path
import shlex
import shutil
import sys
import tempfile

DEFAULT_INTERPRETERS = {"FLATCODE_PYTHON": "", "FLATCODE_TCSH": "", "FLATCODE_CSH": "",
                        "FLATCODE_BASH": "", "FLATCODE_PYTHON_LSP": "", "FLATCODE_BASH_LSP": ""}
BASH_EXTENSIONS = ("sh", "bash")


def request():
    stream = sys.stdin.buffer
    headers = {}
    while line := stream.readline().strip():
        name, value = line.split(b":", 1)
        headers[name.lower()] = value
    message = json.loads(stream.read(int(headers[b"content-length"])))
    assert message["type"] == "request", message
    return message


def adapter(language, script):
    """Simulate debugpy's deferred launch response and a generic shell adapter."""
    seq = itertools.count(1)

    def send(kind, **fields):
        packet = json.dumps(dict(seq=next(seq), type=kind, **fields), ensure_ascii=False).encode()
        sys.stdout.buffer.write(f"Content-Length: {len(packet)}\r\n\r\n".encode() + packet)
        sys.stdout.buffer.flush()

    def event(name, **body):
        send("event", event=name, body=body)

    def reply(req, **body):
        send("response", request_seq=req["seq"], command=req["command"], success=True, body=body)

    init = request()
    assert init["command"] == "initialize"
    assert init["arguments"]["adapterID"] != "propertee2"
    if language == "python":
        event("output", category="telemetry", output="hidden-telemetry")
    reply(init, supportsConfigurationDoneRequest=True)

    launch = request()
    assert launch["command"] == "launch"
    args = launch["arguments"]
    program = Path(args["program"])
    assert program.is_absolute() and program.read_bytes() == script.read_bytes()
    assert Path(args["cwd"]).samefile(script.parent)
    assert args["args"] == ["two words", "한글"]
    assert args["stopOnEntry"] and not {"moduleRoot", "props"} & args.keys()
    if language == "python":
        assert args["console"] == "internalConsole" and args["redirectOutput"]
        assert args["subProcess"] is False
    event("initialized")

    line = 1
    points = []
    while True:
        req = request()
        cmd = req["command"]
        args = req.get("arguments", {})
        if cmd == "setBreakpoints":
            assert Path(args["source"]["path"]).samefile(program)
            points = [p["line"] for p in args["breakpoints"]]
            reply(req, breakpoints=[dict(line=n, verified=True) for n in points])
        elif cmd == "setExceptionBreakpoints":
            reply(req)
        elif cmd == "configurationDone":
            assert points == [2], points
            reply(req)
            reply(launch)
            event("stopped", reason="entry", threadId=7, allThreadsStopped=True)
        elif cmd == "stackTrace":
            assert args["threadId"] == 7
            frame = dict(id=22, name="main", line=line, column=1, source=dict(path=str(program)))
            reply(req, stackFrames=[frame], totalFrames=1)
        elif cmd == "threads":
            reply(req, threads=[dict(id=7, name="main")])
        elif cmd == "scopes":
            assert args["frameId"] == 22
            reply(req, scopes=[dict(name="Locals", variablesReference=90, expensive=False)])
        elif cmd == "variables":
            assert args["variablesReference"] == 90
            reply(req, variables=[dict(name="answer", value="41", variablesReference=0)])
        elif cmd == "evaluate":
            assert args["frameId"] == 22 and args["expression"] == "answer + 1"
            reply(req, result="42", variablesReference=0)
        elif cmd in ("next", "continue"):
            assert args["threadId"] == 7
            reply(req)
            if line == 3:
                event("output", category="stdout", output=f"{language} 결과 42\n")
                event("exited", exitCode=0)
                event("terminated")
                return
            line += 1
            if cmd == "continue":
                assert line in points
            event("stopped", reason="step" if cmd == "next" else "breakpoint", threadId=7)
        else:
            raise AssertionError(req)


def debug_session(binary, directory, language, filename, source):
    from terminal import Terminal

    script = directory / filename
    script.write_text(source)
    command = shlex.join([sys.executable, "-B", str(Path(__file__).resolve()),
                          "--adapter", language, str(script)])
    env = {**DEFAULT_INTERPRETERS, f"FLATCODE_{language.upper()}_DAP": command, "NO_COLOR": "1"}
    with Terminal(binary, directory, "--standard", filename, columns=150, env=env) as t:
        t.expect("F1 Help")
        t.send("\x1b[B\x1b[20~")  # Down, F9
        t.expect("Breakpoint set at line 2")
        t.send("\x1b[19;5~")  # Ctrl+F8
        t.expect("Debug args: ")
        t.paste('"two words" 한글')
        t.send("\r")
        frame = t.expect("line 1:1 (entry)")
        assert b"[Variables]" in frame and b"hidden-telemetry" not in frame
        t.send("c")
        t.expect("line 2:1 (breakpoint)")
        t.expect("answer = 41")
        t.expect("e Evaluate")
        t.send("e")
        t.expect("Evaluate: ")
        t.send("answer + 1\r")
        frame = t.expect("=> 42")
        assert b"[Output]" in frame and b"hidden-telemetry" not in frame
        t.send("\x1b")
        t.expect("e Evaluate")
        t.send("\x1b[21~")  # F10
        t.expect("line 3:1 (step)")
        t.send("c")
        result = f"{language} 결과 42"
        frame = t.expect("Debug finished")
        assert b"[Output]" in frame
        if result.encode() not in frame:
            t.expect(result)
        t.send("\x11")
        t.exited()
    assert script.read_text() == source


def shell_debug_session(binary, directory, extension):
    from terminal import Terminal

    script = directory / f"real debug.{extension}"
    original = "echo not executed\n"
    script.write_text(original)
    if extension in BASH_EXTENSIONS:
        source = ('answer=41\nanswer=$((answer + 1))\nfalse\n'
                  'echo "status-$? value-$answer"\n'
                  'for item in a b; do\n    echo "loop-$item"\ndone\n')
    else:
        source = ("set answer = 41\n@ answer++\nfalse\n"
                  'echo "status-$status value-$answer"\n'
                  'foreach item (a b)\n    echo "loop-$item"\nend\n')
    scratch = directory / f"scratch {extension}"
    scratch.mkdir()
    env = {**DEFAULT_INTERPRETERS, "FLATCODE_TCSH_DAP": "", "FLATCODE_CSH_DAP": "",
           "FLATCODE_BASH_DAP": "", "FLATCODE_BASH": "/bin/bash",
           "TMPDIR": str(scratch), "NO_COLOR": "1"}
    with Terminal(binary, directory, "--standard", script.name, columns=140, env=env) as t:
        t.expect("F1 Help")
        t.send("\x01")
        t.paste(source)
        t.send("\x1b[1;5H\x1b[B\x1b[20~")  # Ctrl+Home, Down, F9
        t.expect("Breakpoint set at line 2")
        t.send("\x1b[19~")
        t.expect("line 1:1 (entry)")
        t.send("c")
        t.expect("line 2:1 (breakpoint)")
        t.expect("answer = 41")
        t.send("e")
        t.expect("Evaluate: ")
        t.send("$answer\r")
        t.expect("=> 41")
        t.send("\x1b")
        t.expect("e Evaluate")
        t.send("\x1b[21~")
        t.expect("line 3:1 (step)")
        t.expect("answer = 42")
        t.send("c")
        assert b"[Output]" in t.expect("Debug finished")
        t.expect("status-1 value-42")
        t.expect("loop-a")
        t.expect("loop-b")
        t.send("\x1b[19~")
        t.expect("line 1:1 (entry)")
        t.send("\x1b[24~")  # F12 cancels the stopped shell and adapter
        t.expect("Execution stopped")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    assert script.read_text() == original
    assert not list(scratch.glob("flatcode-script-*"))


def bash_function_session(binary, directory):
    from terminal import Terminal

    path = directory / "invoke"
    source = ('#!/usr/bin/env bash\ngreet() {\n    local greeting="$1"\n'
              '    echo "in-$greeting"\n}\ngreet hello\necho finished\n')
    path.write_text(source)
    env = {**DEFAULT_INTERPRETERS, "FLATCODE_BASH_DAP": "", "NO_COLOR": "1"}
    with Terminal(binary, directory, "--standard", path.name, columns=140, env=env) as t:
        t.expect("F1 Help")
        t.send("\x0b")
        t.expect("Syntax OK (Bash)")
        t.send("\x1b[19~")
        t.expect("line 6:1 (entry)")
        t.send("s")
        # Bash may fire DEBUG at the function declaration before its first command.
        first = t.expect("(step)")
        if b"line 2:1" in first:
            t.send("s")
            first = t.expect("(step)")
        assert b"line 3:1" in first
        t.send("n")
        t.expect("line 4:1 (step)")
        t.expect("greeting = hello")
        t.send("o")
        t.expect("line 7:1 (step)")
        t.send("c")
        assert b"[Output]" in t.expect("Debug finished")
        t.expect("in-hello")
        t.send("\x11")
        t.exited()
    assert path.read_text() == source


def run_session(binary, directory, extension):
    from terminal import Terminal

    # Start outside the script directory to check the runtime's working directory.
    project = directory / f"project {extension}"
    project.mkdir()
    (project / "input.txt").write_text("relative-path")
    script = project / f"script.{extension}"
    original = "# original\n"
    script.write_text(original)
    env = DEFAULT_INTERPRETERS.copy()
    if extension == "py":
        invalid = "# error\nif True\n    pass"
        source = ('import sys\nfrom pathlib import Path\nPath("ran").touch()\n'
                  'print(Path("input.txt").read_text(), len(sys.argv) - 1)\n'
                  'print("|".join(sys.argv[1:]))\n')
    elif extension in BASH_EXTENSIONS:
        # Exercise both PATH lookup (.sh) and the explicit interpreter (.bash).
        if extension == "bash":
            env["FLATCODE_BASH"] = "/bin/bash"
        invalid = "# hello\nif ; then\nfi\n"
        env["BASH_ENV"] = str(project / "startup")
        (project / "startup").write_text("echo unexpected > startup-ran\n")
        source = ('echo yes > ran\nfiles=(*.txt)\necho "$(<"${files[0]}") $#"\n'
                  'if [[ $# -eq 2 ]]; then\n  echo "$1|$2"\nfi\n')
    else:
        invalid = "# error\nif ( 1 ) then\n  echo missing endif"
        source = ('echo yes > ran\necho `cat input.txt` $#argv\n'
                  'if ( $#argv == 2 ) then\n  echo "$argv[1]|$argv[2]"\nendif\n')

    with Terminal(binary, directory, "--standard", str(script), env=env) as t:
        t.expect("F1 Help")
        t.send("\x01")  # Ctrl+A, then replace the buffer without saving
        t.paste(invalid)
        t.send("\x0b")
        t.expect("syntax error at 2:")
        t.send("\x01")
        t.paste(source)
        t.send("\x0b")
        t.expect("Syntax OK (Bash)" if extension in BASH_EXTENSIONS else "Syntax OK")
        assert not (project / "ran").exists() and not (directory / "ran").exists()
        t.send("\x1b[18~")  # F7
        assert b"[Output]" in t.expect("Run finished")
        t.expect("relative-path 0")
        assert (project / "ran").exists()
        t.send("\x1b[18;5~")  # Ctrl+F7
        t.expect("Run args: ")
        t.paste('"two words" 한글')
        t.send("\r")
        assert b"[Output]" in t.expect("Run finished")
        t.expect("relative-path 2")
        t.expect("two words|한글")
        t.send("\x11")
        t.expect("Unsaved changes")
        t.send("d")
        t.exited()
    assert script.read_text() == original
    assert not (project / "startup-ran").exists()


if __name__ == "__main__":
    if sys.argv[1:2] == ["--adapter"]:
        adapter(sys.argv[2], Path(sys.argv[3]))
    else:
        binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/flatcode").resolve()
        with tempfile.TemporaryDirectory() as temp:
            for extension, interpreter in [("py", "python3"), ("tcsh", "tcsh"), ("csh", "csh"),
                                           ("sh", "bash"), ("bash", "/bin/bash")]:
                if shutil.which(interpreter):
                    run_session(binary, Path(temp), extension)
                    print(f"{interpreter} check and run passed.")
                    if extension != "py" and (extension not in BASH_EXTENSIONS or shutil.which("/bin/bash")):
                        shell_debug_session(binary, Path(temp), extension)
                        print(f".{extension} built-in debugger passed.")
                else:
                    print(f"Skipped .{extension} check and run ({interpreter} unavailable).")
            if shutil.which("bash"):
                bash_function_session(binary, Path(temp))
                print("Bash shebang and function stepping passed.")
            debug_session(binary, Path(temp), "python", "test file.py",
                          "answer = 41\nanswer += 1\nprint(answer)\n")
            debug_session(binary, Path(temp), "tcsh", "test file.tcsh",
                          "set answer = 41\n@ answer++\necho $answer\n")
            debug_session(binary, Path(temp), "bash", "test file.bash",
                          "answer=41\nanswer=$((answer + 1))\necho \"$answer\"\n")
        print("Python, tcsh and Bash adapter sessions passed.")
