//! Host for the bundled engine's SHELL builtin. The CLI runner hardcodes
//! /bin/sh and Unix signals. Each Windows command gets its own job object.
use super::{sink, AbortHandle, Notice, ShellOutput};
use crate::process::Process;
use propertee_core::task::{Task, TaskObservation, TaskRequest, TaskRunner, TaskStatus};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{mpsc::SyncSender, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const OUTPUT_LIMIT: usize = 1024 * 1024;
type Live = (SyncSender<Notice>, AbortHandle);
type Tail = Arc<Mutex<VecDeque<u8>>>;

pub(super) struct Runner {
    live: Option<Live>,
    tasks: Mutex<HashMap<String, State>>,
}

struct State {
    task: Task,
    process: Process,
    output: Tail,
    reader: JoinHandle<()>,
}

#[cfg(windows)]
fn shell(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(crate::process::command_interpreter());
    // SHELL accepts a command line, including redirections and nested quotes.
    // /D skips AutoRun, /S strips only our outer quotes.
    cmd.args(["/D", "/S", "/C"])
        .raw_arg(format!(r#""chcp 65001 >nul 2>&1 & {command}""#));
    cmd
}

// Exercise the same capture, streaming and cancellation logic in Unix CI.
#[cfg(all(unix, test))]
fn shell(command: &str) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", command]);
    cmd
}

fn drain(mut reader: io::PipeReader, output: Tail, live: Option<Live>) {
    let mut stream = live.map(|(events, cancel)| ShellOutput {
        sink: sink(&events, &cancel, "[stderr] "),
        pending: Vec::new(),
    });
    let mut bytes = [0; 8192];
    loop {
        let n = match reader.read(&mut bytes) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        {
            let mut tail = output.lock().unwrap();
            let discard = (tail.len() + n).saturating_sub(OUTPUT_LIMIT);
            tail.drain(..discard);
            tail.extend(&bytes[..n]);
        }
        if let Some(stream) = &mut stream {
            let _ = stream.write_all(&bytes[..n]);
        }
    }
    if let Some(mut stream) = stream.filter(|s| !s.pending.is_empty()) {
        let _ = stream.write_all(b"\n");
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Runner {
    pub(super) fn new(live: Option<Live>) -> Self {
        Self {
            live,
            tasks: Mutex::default(),
        }
    }

    fn launch(&self, request: TaskRequest) -> io::Result<Task> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut cmd = shell(&request.command);
        if let Some(cwd) = &request.cwd {
            // ProperTee's Unix cwd resolver prefixes even a Windows drive path.
            #[cfg(windows)]
            let cwd = cwd
                .strip_prefix(&format!("{}/", std::env::current_dir()?.display()))
                .unwrap_or(cwd);
            cmd.current_dir(cwd);
        }
        // SHELL always requests a merged stream. One pipe preserves write order.
        let (reader, writer) = io::pipe()?;
        let process = Process::spawn(
            cmd.envs(request.env)
                .stdin(Stdio::null())
                .stdout(writer.try_clone()?)
                .stderr(writer),
        )?;
        let task = Task {
            task_id: format!("task-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
            run_id: request.run_id,
            thread_id: request.thread_id,
            thread_name: request.thread_name,
            command: request.command,
            pid: process.child.id().try_into().unwrap_or(0),
            status: Some(TaskStatus::Running),
            alive: true,
            start_time: now(),
            timeout_ms: request.timeout_ms,
            cwd: request.cwd,
            ..Task::default()
        };
        let output = Tail::default();
        let (tail, live) = (output.clone(), self.live.clone());
        let reader = thread::Builder::new().spawn(move || drain(reader, tail, live))?;
        self.tasks.lock().unwrap().insert(
            task.task_id.clone(),
            State {
                task: task.clone(),
                process,
                output,
                reader,
            },
        );
        Ok(task)
    }
}

impl TaskRunner for Runner {
    fn execute(&self, request: TaskRequest) -> Result<Task, String> {
        self.launch(request).map_err(|e| e.to_string())
    }

    fn get_task(&self, id: &str) -> Result<Option<Task>, String> {
        let mut tasks = self.tasks.lock().unwrap();
        let Some(state) = tasks.get_mut(id) else {
            return Ok(None);
        };
        if let Some(status) = state.process.try_wait().map_err(|e| e.to_string())? {
            // Include the final bytes before reporting that the task is done.
            if state.reader.is_finished() {
                state.task.exit_code = Some(status.code().unwrap_or(-1));
                state.task.alive = false;
                state.task.status = Some(if status.success() {
                    TaskStatus::Completed
                } else {
                    TaskStatus::Failed
                });
            }
        }
        Ok(Some(state.task.clone()))
    }

    fn wait_for_completion(&self, id: &str, timeout_ms: i64) -> Result<Option<Task>, String> {
        let start = Instant::now();
        loop {
            let current = self.get_task(id)?;
            if !current.as_ref().is_some_and(|t| t.alive)
                || (timeout_ms > 0 && start.elapsed() >= Duration::from_millis(timeout_ms as u64))
            {
                return Ok(current);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill_task(&self, id: &str) -> Result<bool, String> {
        let tasks = self.tasks.lock().unwrap();
        let Some(state) = tasks.get(id).filter(|s| s.task.alive) else {
            return Ok(false);
        };
        let kill = state.process.killer();
        kill();
        Ok(true)
    }

    fn observe(&self, id: &str) -> Result<Option<TaskObservation>, String> {
        Ok(self.get_task(id)?.map(|t| TaskObservation {
            task_id: t.task_id,
            status: t.status.unwrap().value().into(),
            alive: t.alive,
            elapsed_ms: (now() - t.start_time).max(0),
            ..TaskObservation::default()
        }))
    }

    fn get_stdout(&self, id: &str) -> Result<String, String> {
        self.get_combined_output(id)
    }

    fn get_stderr(&self, _: &str) -> Result<String, String> {
        Ok(String::new())
    }

    fn get_combined_output(&self, id: &str) -> Result<String, String> {
        self.get_combined_output_tail(id, OUTPUT_LIMIT)
    }

    fn get_combined_output_tail(&self, id: &str, limit: usize) -> Result<String, String> {
        let output = self.tasks.lock().unwrap().get(id).map(|s| s.output.clone());
        let Some(output) = output else {
            return Ok(String::new());
        };
        let mut output = output.lock().unwrap();
        let bytes = output.make_contiguous();
        let mut start = bytes.len().saturating_sub(limit);
        while bytes.get(start).is_some_and(|b| b & 0xc0 == 0x80) {
            start += 1;
        }
        Ok(String::from_utf8_lossy(&bytes[start..]).into_owned())
    }

    fn get_exit_code(&self, id: &str) -> Result<Option<i32>, String> {
        Ok(self.get_task(id)?.and_then(|task| task.exit_code))
    }

    fn release_task(&self, id: &str) {
        self.tasks.lock().unwrap().remove(id);
    }

    fn shutdown(&self) {
        self.tasks.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_captures_merged_output_and_streams_live_lines() {
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let runner = Runner::new(Some((tx, AbortHandle::new())));
        let command = if cfg!(windows) {
            "echo %FLATCODE_SAMPLE%&echo error>&2&exit /b 3"
        } else {
            "echo \"$FLATCODE_SAMPLE\"; echo error >&2; exit 3"
        };
        let task = runner
            .execute(TaskRequest {
                command: command.into(),
                env: vec![("FLATCODE_SAMPLE".into(), "한글".into())],
                merge_error_to_stdout: true,
                ..TaskRequest::default()
            })
            .unwrap();
        let id = &task.task_id;
        let done = runner.wait_for_completion(id, 5000).unwrap().unwrap();
        assert_eq!(done.exit_code, Some(3));
        assert_eq!(
            runner.get_stdout(id).unwrap().replace("\r\n", "\n"),
            "한글\nerror\n"
        );
        assert_eq!(runner.get_stderr(id).unwrap(), "");
        for line in ["[stderr] 한글", "[stderr] error"] {
            assert!(matches!(rx.try_recv(), Ok(Notice::Line(s)) if s == line));
        }
        runner.release_task(id);
        assert!(runner.get_task(id).unwrap().is_none());
    }

    #[test]
    fn cancelling_shell_releases_descendant_output_pipes() {
        let runner = Runner::new(None);
        let command = if cfg!(windows) {
            "ping -n 10 127.0.0.1 >nul"
        } else {
            "sleep 10; echo done"
        };
        let task = runner
            .execute(TaskRequest {
                command: command.into(),
                merge_error_to_stdout: true,
                ..TaskRequest::default()
            })
            .unwrap();
        let id = &task.task_id;
        assert!(runner.wait_for_completion(id, 50).unwrap().unwrap().alive);
        assert!(runner.kill_task(id).unwrap());
        let done = runner.wait_for_completion(id, 3000).unwrap().unwrap();
        assert_eq!(done.status, Some(TaskStatus::Failed));
        assert!(!runner.kill_task(id).unwrap());
    }
}
