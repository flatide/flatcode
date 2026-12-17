"""Private stdio DAP server for one local Bash or tcsh/csh script (Flatcode F8)."""

import itertools
import json
import os
from pathlib import Path
import queue
import re
import shlex
import signal
import subprocess
import sys
import tempfile
import threading


shell, directory, backend = sys.argv[1:]
bash = backend == "bash"
# Flatcode owns this directory and might already have placed an unsaved file
# named debug.csh or locals in it. It removes the whole tree even on F12.
script = Path(tempfile.mkdtemp(dir=directory)) / ("hook.sh" if bash else "debug.csh")
snapshot = script.with_name("locals")
prefix = f"fc{os.getpid()}_"
messages = queue.Queue(32)
sequence = itertools.count(1)


# Bash reads this private BASH_ENV before the target script. No source rewriting
# is needed, even for multiline commands or here-documents. __flat_ is replaced
# with a session-specific prefix. Only a requested stop writes shell variables.
BASH_HOOK = r"""
unset BASH_ENV __flat_hook
__flat_base=$'\n'$(builtin compgen -v)$'\n'
__flat_stop() {
    # $$ in a subshell is still the original shell PID.
    [[ $BASH_SUBSHELL == 0 && ${BASHPID:-$$} == $$ && ${BASH_SOURCE[1]} == "$0" ]] || return 0
    local IFS=$'\n' __flat_key __flat_index __flat_depth __flat_lines
    { builtin read -r __flat_depth; builtin read -r __flat_lines; } < @CONTROL@
    if (( ${#FUNCNAME[@]} - 1 > __flat_depth )); then
        [[ $__flat_lines == *" ${BASH_LINENO[0]} "* ]] || return 0
    fi
    {
        # NUL delimiters preserve spaces, tabs and newlines in values.
        for (( __flat_index=1; __flat_index<${#FUNCNAME[@]}; __flat_index++ )); do
            builtin printf '%s\0' "${FUNCNAME[__flat_index]}" "${BASH_LINENO[__flat_index-1]}"
        done
        builtin printf '\0?\0%s\0' "$1"
        shift
        builtin printf '#\0%s\0' "$#"
        for (( __flat_index=1; __flat_index<=$#; __flat_index++ )); do
            builtin printf '%s\0' "$__flat_index" "${!__flat_index}"
        done
        for __flat_key in $(builtin compgen -v); do
            case $__flat_key in __flat_*|BASH*|FUNCNAME|_) continue ;; esac
            [[ $__flat_base == *$'\n'$__flat_key$'\n'* ]] && continue
            builtin printf '%s\0' "$__flat_key" "${!__flat_key-}"
        done
    } >| @SNAPSHOT@
    builtin kill -STOP "$$"
}
set -T
trap '__flat_stop "$?" "$@"' DEBUG
"""
control = script.with_name("breakpoints")


def write_stops(depth, points):
    # Update atomically, since a breakpoint can be toggled in a running script.
    tmp = control.with_suffix(".new")
    tmp.write_text(f"{depth}\n " + " ".join(map(str, points)) + " \n", encoding="ascii")
    tmp.replace(control)


def bash_env():
    hook = BASH_HOOK.replace("__flat_", prefix)
    hook = hook.replace("@CONTROL@", shlex.quote(str(control)))
    hook = hook.replace("@SNAPSHOT@", shlex.quote(str(snapshot)))
    script.write_text(hook, encoding="utf-8")
    # Bash expands BASH_ENV. Keep the actual path out of that expression.
    env = dict(os.environ, BASH_ENV="$" + prefix + "hook")
    env[prefix + "hook"] = str(script)
    return env


def bash_stop():
    parts = iter(snapshot.read_bytes().decode(errors="replace").split("\0"))
    snapshot.unlink()
    frames = []
    for name in parts:
        if not name:
            break
        frames.append((name, int(next(parts))))
    return frames, dict(zip(parts, parts))


def instrument(source):
    # A probe is a separate command: shell branches and loops choose which
    # probes execute. Save and restore status around the debugger's commands.
    if any(c in str(snapshot) for c in "'!\r\n"):
        raise ValueError("Unsupported character in debugger temporary path")
    lines = iter(enumerate(source.splitlines(keepends=True), 1))
    executable = set()
    with script.open("w", encoding="utf-8") as output:
        for index, line in lines:
            while line.endswith("\\\n"):
                _, tail = next(lines, (None, None))
                if tail is None:
                    raise ValueError(f"Incomplete continuation at line {index}")
                line += tail
            command = line.strip()
            if command and not command.startswith("#"):
                if "<<" in command:
                    raise ValueError(f"Shell debugging does not support here-documents (line {index})")
                if not re.match(r"(?:else|endif|endsw|end|case)\b|\w+:", command):
                    executable.add(index)
                    output.write(
                        f"set {prefix}line={index} {prefix}saved=$status; "
                        f"set >! '{snapshot}'; kill -STOP $$; set status = ${prefix}saved\n"
                    )
            output.write(line)
    return executable


def send(kind, **fields):
    data = json.dumps(dict(type=kind, seq=next(sequence), **fields)).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode() + data)
    sys.stdout.buffer.flush()


def event(name, **body):
    send("event", event=name, body=body)


def read_requests():
    # A private reader lets the server exit while waiting for the next request.
    with os.fdopen(os.dup(0), "rb") as stream:
        try:
            while True:
                headers = {}
                while line := stream.readline().strip():
                    key, value = line.split(b":", 1)
                    headers[key.lower()] = value
                if not headers:
                    return
                payload = stream.read(int(headers[b"content-length"]))
                messages.put(("request", json.loads(payload)))
        finally:
            messages.put(("disconnect", None))


def background(fn, *args):
    thread = threading.Thread(target=fn, args=args, daemon=True)
    thread.start()
    return thread


def stream_output(pipe, category):
    for data in pipe:
        messages.put(("output", dict(category=category, output=data.decode(errors="replace"))))


def signal_shell(process, sig):
    # The child can exit between a request and its signal. Only watch() reaps it.
    if process is not None and process.returncode is None:
        try:
            os.kill(process.pid, sig)
        except ProcessLookupError:
            pass


def watch(process):
    streams = [background(stream_output, process.stdout, "stdout"),
               background(stream_output, process.stderr, "stderr")]
    while True:
        _, status = os.waitpid(process.pid, os.WUNTRACED)
        if os.WIFSTOPPED(status):
            # An outside job-control signal is not an instrumented line.
            if os.WSTOPSIG(status) == signal.SIGSTOP and snapshot.is_file():
                messages.put(("stopped", None))
            else:
                signal_shell(process, signal.SIGCONT)
        else:
            process.returncode = (os.WEXITSTATUS(status) if os.WIFEXITED(status)
                                  else 128 + os.WTERMSIG(status))
            for stream in streams:
                stream.join()
            messages.put(("exited", process.returncode))
            return


def read_locals():
    values = {}
    for row in snapshot.read_text(encoding="utf-8", errors="replace").splitlines():
        name, sep, value = row.partition("\t")
        if sep:
            values[name] = value
    snapshot.unlink()
    line = int(values.pop(prefix + "line"))
    values["status"] = values.pop(prefix + "saved")
    return line, values


def lookup(expression, values, args):
    # Never pass Evaluate input to the shell. Only expose visible variables.
    name = expression.strip()
    if name.startswith("$"):
        name = name[1:]
        if name.startswith("{") and name.endswith("}"):
            name = name[1:-1]
    if name in values:
        return values[name]
    if bash:
        raise ValueError("Enter a visible variable name, e.g. $answer, $? or $1")
    match = re.fullmatch(r"argv\[(\d+)\]", name)
    if match and "argv" in values:
        # 'set' flattens arrays. Use the original argument boundaries even
        # after shift, and decline to guess if the script reassigned argv.
        for i in range(len(args)):
            rest = args[i:]
            rendered = rest[0] if len(rest) == 1 else "(" + " ".join(rest) + ")"
            if rendered == values["argv"] and 1 <= int(match[1]) <= len(rest):
                return rest[int(match[1]) - 1]
    raise ValueError("Enter a visible shell variable name, e.g. $status or $argv[1]")


def main():
    background(read_requests)
    points = set()
    default = None
    process = None
    while True:
        kind, data = messages.get()
        if kind == "output":
            event("output", **data)
            continue
        if kind == "disconnect":
            signal_shell(process, signal.SIGKILL)
            return
        if kind == "exited":
            event("exited", exitCode=data)
            event("terminated")
            return
        if kind == "stopped":
            if bash:
                stack, visible = bash_stop()
                if len(stack) > depth:
                    step = None  # Breakpoint inside a call we stepped over.
            else:
                line, values = read_locals()
                if default is None:
                    default = values.copy()
                if not step and line not in points:
                    signal_shell(process, signal.SIGCONT)
                    continue
                stack = [(Path(path).name, line)]
                # Exclude startup variables and the last-command scratch variable.
                visible = {k: v for k, v in values.items()
                           if k in ("argv", "status") or (k != "_" and default.get(k) != v)}
            event("stopped", reason=step or "breakpoint", threadId=1, allThreadsStopped=True)
            continue

        cmd, args = data["command"], data.get("arguments", {})

        def reply(**body):
            send("response", command=cmd, request_seq=data["seq"], success=True, body=body)

        try:
            if cmd == "initialize":
                reply(supportsConfigurationDoneRequest=True)
            elif cmd == "launch":
                path, cwd, argv = args["program"], args["cwd"], args.get("args", [])
                step = "entry" if args.get("stopOnEntry") else None
                if bash:
                    depth = sys.maxsize if step else 0
                    write_stops(depth, points)
                else:
                    executable = instrument(Path(path).read_text(encoding="utf-8"))
                reply()
                event("initialized")
            elif cmd == "setBreakpoints":
                local = args["source"].get("path") == path
                lines = [p["line"] for p in args["breakpoints"]]
                if local:
                    if bash:
                        points = set(lines)
                        write_stops(depth, points)
                    else:
                        points = executable.intersection(lines)
                reply(breakpoints=[dict(line=n, verified=local and n in points) for n in lines])
            elif cmd == "configurationDone":
                command = [shell, "--noprofile", "--norc", path] if bash else [shell, "-f", str(script)]
                process = subprocess.Popen(command + argv, cwd=cwd, env=bash_env() if bash else None,
                                           stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                           stderr=subprocess.PIPE)
                reply()
                background(watch, process)
            elif cmd == "threads":
                reply(threads=[dict(id=1, name="shell")])
            elif cmd == "stackTrace":
                frames = [dict(id=i, name=name, line=line, column=1, source=dict(path=path))
                          for i, (name, line) in enumerate(stack, 1)]
                reply(stackFrames=frames, totalFrames=len(stack))
            elif cmd == "scopes":
                reply(scopes=[dict(name="Shell", variablesReference=1, expensive=False)])
            elif cmd == "variables":
                reply(variables=[dict(name=k, value=v, variablesReference=0)
                                 for k, v in visible.items()])
            elif cmd == "evaluate":
                reply(result=lookup(args["expression"], visible, argv), variablesReference=0)
            elif cmd in ("next", "stepIn", "stepOut", "continue"):
                step = None if cmd == "continue" else "step"
                if bash:
                    depth = {"continue": 0, "next": len(stack),
                             "stepIn": sys.maxsize, "stepOut": len(stack) - 1}[cmd]
                    write_stops(depth, points)
                reply()
                signal_shell(process, signal.SIGCONT)
            elif cmd in ("disconnect", "terminate"):
                signal_shell(process, signal.SIGKILL)
                reply()
                return
            else:
                raise ValueError(f"Unsupported command: {cmd}")
        except (OSError, ValueError) as exc:
            send("response", command=cmd, request_seq=data["seq"], success=False, message=str(exc))


main()
