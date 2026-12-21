//! Background tools run separately from the interactive terminal. Stopping one
//! also releases descendants that might otherwise hold a DAP or LSP pipe open.
use std::io;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex};

pub(crate) fn configured(key: &str) -> io::Result<Option<Command>> {
    let config = std::env::var(key).unwrap_or_default();
    let args =
        split_args(&config).ok_or_else(|| io::Error::other(format!("Invalid command in {key}")))?;
    Ok(args.split_first().map(|(program, args)| {
        let mut command = Command::new(program);
        command.args(args);
        command
    }))
}

#[cfg(unix)]
pub(crate) use shlex::split as split_args;

#[cfg(windows)]
pub(crate) fn split_args(text: &str) -> Option<Vec<String>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
    if text.contains('\0') {
        return None;
    }
    // Give argv[0] a fixed value so the same quoting rules apply to every
    // argument. Windows paths like C:\tools\python.exe keep their backslashes.
    let command: Vec<u16> = format!("flatcode {text}\0").encode_utf16().collect();
    let mut count = 0;
    // SAFETY: command is a NUL-terminated UTF-16 buffer and count is writable.
    let argv = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
    if argv.is_null() {
        return None;
    }
    // SAFETY: argv contains count pointers to NUL-terminated strings in a
    // single allocation. Copy all arguments before releasing it with LocalFree.
    unsafe {
        let mut args = Vec::new();
        for &arg in std::slice::from_raw_parts(argv, count as usize)
            .iter()
            .skip(1)
        {
            let mut len = 0;
            while *arg.add(len) != 0 {
                len += 1;
            }
            args.push(String::from_utf16_lossy(std::slice::from_raw_parts(
                arg, len,
            )));
        }
        LocalFree(argv.cast());
        Some(args)
    }
}

#[cfg(windows)]
pub(crate) fn command_interpreter() -> std::path::PathBuf {
    use std::path::PathBuf;
    // Give CreateProcess an explicit absolute executable, even when the
    // editor was started in a directory containing a file called cmd.exe.
    std::env::var_os("COMSPEC")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
                .join(r"System32\cmd.exe")
        })
}

pub(crate) struct Process {
    pub child: Child,
    group: Arc<Mutex<Option<platform::Group>>>,
}

impl Process {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let (child, group) = platform::spawn(command)?;
        Ok(Self {
            child,
            group: Arc::new(Mutex::new(Some(group))),
        })
    }

    pub fn killer(&self) -> impl Fn() + Clone + Send + Sync + 'static {
        let group = Arc::clone(&self.group);
        move || {
            if let Some(group) = &*group.lock().unwrap() {
                platform::kill(group);
            }
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        // Serialize reaping with cancellation so a late abort cannot signal a reused PID.
        let mut group = self.group.lock().unwrap();
        let status = self.child.try_wait()?;
        if status.is_some() {
            *group = None;
        }
        Ok(status)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.try_wait(), Ok(Some(_))) {
            if let Some(group) = self.group.lock().unwrap().take() {
                platform::kill(&group);
            }
            let _ = self.child.wait();
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::process::{kill_process_group, Pid, Signal};
    use std::os::unix::process::CommandExt;

    pub type Group = Pid;

    pub fn spawn(command: &mut Command) -> io::Result<(Child, Group)> {
        let child = command.process_group(0).spawn()?;
        let pid = Pid::from_child(&child);
        Ok((child, pid))
    }

    pub fn kill(group: &Group) {
        let _ = kill_process_group(*group, Signal::KILL);
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::ptr;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    pub type Group = OwnedHandle;

    pub fn spawn(command: &mut Command) -> io::Result<(Child, Group)> {
        // SAFETY: no name or inherited security attributes. The successful
        // handle is transferred exactly once to OwnedHandle for CloseHandle.
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let group = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job and matching information structure live through this call.
        if unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        let mut child = command.creation_flags(CREATE_NO_WINDOW).spawn()?;
        // SAFETY: both handles remain owned while the process is assigned.
        if unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            // A quick --help or check can exit before assignment.
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        Ok((child, group))
    }

    pub fn kill(group: &Group) {
        // SAFETY: the borrowed job handle is valid for the duration of the call.
        unsafe { TerminateJobObject(group.as_raw_handle(), 1) };
    }
}

#[cfg(all(windows, test))]
#[test]
fn windows_command_arguments_preserve_paths_and_empty_parameters() {
    assert!(split_args("").unwrap().is_empty());
    assert_eq!(
        split_args(r#""C:\Program Files\python.exe" C:\한글\test.py "" "two words""#).unwrap(),
        [
            r"C:\Program Files\python.exe",
            r"C:\한글\test.py",
            "",
            "two words"
        ]
    );
}
