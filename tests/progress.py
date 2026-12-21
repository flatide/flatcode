"""Check ProperTee progress on a real PTY, bundled and over Rust 0.11.0 DAP."""

from pathlib import Path
import re
import sys
import tempfile
import time

from terminal import Terminal


# The gate holds both workers until their progress has reached the terminal.
# Assemble values at runtime so the source pane cannot satisfy an expectation.
SOURCE = """if FILE_EXISTS("advance") then
    PRINT("clean-" + "rerun")
    return 0
end
function copy(tag) do
    PROGRESS(tag + "-waiting")
    loop FILE_EXISTS("advance") == false infinite do
        SLEEP(10)
    end
    PROGRESS(tag + "-copied")
    return 1
end
PROGRESS("bulk-" + "start")
multi r do
    thread photos: copy("pic")
    thread audio: copy("song")
monitor 20
    if r.photos.status == "done" and r.audio.status == "done" then
        PROGRESS("bulk-" + "done")
    end
end
PRINT("plain-" + "line")
debug
return 7
"""


def check_final(output):
    # A top-level monitor reports on the main thread. The final worker values
    # must stay visible, without extra copies of progress in the output log.
    for label, value in [(b"Progress  main", b"bulk-done"),
                         (b"T2  photos", b"pic-copied"), (b"T3  audio", b"song-copied")]:
        assert label + b"  " + value in output and output.count(value) == 1, output
    assert b"bulk-start" not in output and b"-waiting" not in output, output
    assert b"plain-line" in output, output


def session(binary, root, *options):
    script = root / "progress.tee"
    script.write_text(SOURCE)
    gate = root / "advance"
    with Terminal(binary, root, "--standard", *options, script.name) as t:
        t.expect("F1 Help")
        for kind in ("Run", "Debug"):
            gate.unlink(missing_ok=True)
            if kind == "Debug":
                t.send("\x1b[19~")
                t.expect("line 1:1 (entry)")
                t.send("c")
            else:
                t.send("\x1b[18~")
            try:
                # Worker start order is independent of the thread IDs.
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    frame = t.expect("F12/x Stop").rsplit(b"\x1b[?25l", 1)[-1]
                    if b"T2  photos  pic-waiting" in frame and b"T3  audio  song-waiting" in frame:
                        assert b"Progress  main  bulk-start" in frame, frame
                        break
                else:
                    raise AssertionError(frame)
            finally:
                gate.touch()
            if kind == "Debug":
                assert b"[Variables]" in t.expect("Debug paused")
                t.send("\t")  # return to the output and its pinned progress rows
                t.expect("[Output]")
                check_final(t.expect("c Continue"))
                t.send("c")
            assert b"[Output]" in t.expect(kind + " finished")
            output = t.expect("Esc Edit")
            check_final(output)

            # Selection must hit the PRINT line below the pinned progress rows.
            row = int(re.findall(rb"\x1b\[(\d+);1H", output.partition(b"plain-line")[0])[-1])
            t.left("down", 1, row)
            t.left("drag", 10, row)
            t.left("up", 10, row)
            t.expect_clipboard("plain-line")
            t.expect("Output selection copied")
            t.send("\x1b[18~")
            assert b"[Output]" in t.expect("Run finished")
            output = t.expect("Esc Edit")
            assert b"clean-rerun" in output and b"Progress" not in output, output
            assert b"-copied" not in output and b"bulk-done" not in output, output
        t.send("\x11")
        t.exited()


def scroll_workers(binary, root):
    script = root / "workers.tee"
    workers = "\n".join(f"    thread w{i}: PROGRESS({i})" for i in range(7))
    script.write_text('PROGRESS(100)\nmulti r do\n' + workers + '\nend\nPRINT("plain-" + "line")')
    with Terminal(binary, root, "--standard", script.name) as t:
        t.expect("F1 Help")
        t.send("\x1b[18~")

        def window(start):
            assert b"[Output]" in t.expect(f"Run finished | Threads {start}-{start + 3}/7")
            output = t.expect("Esc Edit")
            assert b"Progress  main  100" in output and b"plain-line" in output, output
            rows = re.findall(rb"T\d+  w\d  \d  \[ended\]", output)
            assert len(rows) == 4, output
            return rows

        # A 24-row screen has room for main and four workers above the log.
        first = window(1)
        t.send("]")
        second = window(2)
        assert second[:3] == first[1:]
        t.send("\t")
        t.expect("[Variables]")
        frame = t.expect("Globals (") + t.expect("Esc Edit")
        assert b"Progress  main" not in frame and b"plain-line" not in frame
        t.send("\t")
        assert window(2) == second  # hiding Output preserves its worker scroll position
        t.wheel("up", 8, 14)
        assert window(1) == first
        t.send("\x11")
        t.exited()


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    runtime = str(Path(sys.argv[2]).resolve())
    with tempfile.TemporaryDirectory() as directory:
        session(binary, Path(directory))
        session(binary, Path(directory), "--runtime", runtime)
        scroll_workers(binary, Path(directory))
    print("Bundled and external ProperTee progress sessions passed.")
