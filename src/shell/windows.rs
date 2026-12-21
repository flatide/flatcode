//! ConPTY uses synchronous handles. Keep blocking reads and writes off the
//! editor thread and bound both queues, including while the tab is hidden.

use super::{ShellSize, IO_CHUNK, IO_CHUNKS_PER_POLL};
use crate::file::wide;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
    EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTUPINFOEXW, STARTUPINFOW,
};

impl ShellSize {
    fn coord(self) -> COORD {
        COORD {
            X: self.cols.min(i16::MAX as u16) as i16,
            Y: self.rows.min(i16::MAX as u16) as i16,
        }
    }
}

fn pipe() -> io::Result<(File, File)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: CreatePipe returns two owned, synchronous, non-inheritable
    // handles on success. Each is transferred exactly once to a File.
    unsafe {
        if CreatePipe(&mut read, &mut write, null(), 0) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((File::from_raw_handle(read), File::from_raw_handle(write)))
    }
}

struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: The only owner of a successfully created pseudoconsole.
        unsafe { ClosePseudoConsole(self.0) }
    }
}

fn spawn(console: &Console, directory: &Path) -> io::Result<OwnedHandle> {
    let program = crate::process::command_interpreter();
    let application = wide(&program)?;
    let cwd = wide(&std::path::absolute(directory)?)?;
    let mut size = 0;
    // SAFETY: The first call only writes the required buffer size. Use
    // pointer-aligned storage and keep it live until the list is deleted.
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
    let attributes = storage.as_mut_ptr().cast();
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            ..Default::default()
        },
        lpAttributeList: attributes,
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: The attribute value is the HPCON itself. The extended startup
    // info, list, pseudoconsole and terminated paths outlive both calls.
    unsafe {
        if InitializeProcThreadAttributeList(attributes, 1, 0, &mut size) == 0 {
            return Err(io::Error::last_os_error());
        }
        let started = UpdateProcThreadAttribute(
            attributes,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            console.0 as *const _,
            size_of::<HPCON>(),
            null_mut(),
            null(),
        ) != 0
            && CreateProcessW(
                application.as_ptr(),
                null_mut(),
                null(),
                null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT,
                null(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            ) != 0;
        let result = if started {
            drop(OwnedHandle::from_raw_handle(process.hThread));
            Ok(OwnedHandle::from_raw_handle(process.hProcess))
        } else {
            Err(io::Error::last_os_error())
        };
        DeleteProcThreadAttributeList(attributes);
        result
    }
}

pub(super) struct Pty {
    input: SyncSender<Vec<u8>>,
    // Drop the receiver before closing ConPTY. This unblocks a reader
    // waiting on a full queue so it can drain the final console output.
    output: Receiver<io::Result<Vec<u8>>>,
    console: Console,
    child: OwnedHandle,
}

impl Pty {
    pub fn open(directory: &Path, size: ShellSize) -> io::Result<Self> {
        let (conin, mut writer) = pipe()?;
        let (mut reader, conout) = pipe()?;
        let mut handle = 0;
        // SAFETY: The synchronous pipe endpoints remain open until the
        // child attaches. Only ConPTY's copies are needed afterwards.
        let hr = unsafe {
            CreatePseudoConsole(
                size.coord(),
                conin.as_raw_handle(),
                conout.as_raw_handle(),
                0,
                &mut handle,
            )
        };
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        let console = Console(handle);
        let (tx, output) = sync_channel(IO_CHUNKS_PER_POLL);
        thread::Builder::new()
            .name("conpty-output".into())
            .spawn(move || {
                let mut bytes = [0; IO_CHUNK];
                loop {
                    match reader.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(n) => {
                            if tx.send(Ok(bytes[..n].to_vec())).is_err() {
                                let _ = io::copy(&mut reader, &mut io::sink());
                                break;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            let _ = tx.send(Err(err));
                            break;
                        }
                    }
                }
            })?;
        let (input, rx) = sync_channel::<Vec<u8>>(IO_CHUNKS_PER_POLL);
        thread::Builder::new()
            .name("conpty-input".into())
            .spawn(move || {
                for bytes in rx {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                }
            })?;
        let child = spawn(&console, directory)?;
        Ok(Self {
            input,
            output,
            console,
            child,
        })
    }

    pub fn resize(&self, size: ShellSize) -> io::Result<()> {
        // SAFETY: self owns this live pseudoconsole and the size is positive.
        let hr = unsafe { ResizePseudoConsole(self.console.0, size.coord()) };
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        Ok(())
    }

    pub fn read(&mut self, buf: &mut [u8; IO_CHUNK]) -> io::Result<usize> {
        match self.output.try_recv() {
            Ok(Ok(bytes)) => {
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            Ok(Err(error)) if error.kind() != io::ErrorKind::BrokenPipe => Err(error),
            Ok(Err(_)) | Err(TryRecvError::Disconnected | TryRecvError::Empty) => Ok(0),
        }
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.input.try_send(bytes.to_vec()) {
            Ok(()) => Ok(bytes.len()),
            Err(TrySendError::Full(_)) => Ok(0),
            Err(TrySendError::Disconnected(_)) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let handle = self.child.as_raw_handle();
        // SAFETY: The process handle is owned by self. Poll with zero timeout.
        unsafe {
            match WaitForSingleObject(handle, 0) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    if GetExitCodeProcess(handle, &mut code) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Shell;
    use super::*;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};
    use crossterm::event::KeyCode;
    use std::time::{Duration, Instant};

    #[test]
    fn conpty_resizes_runs_cmd_and_reports_exit() -> io::Result<()> {
        let mut shell = Shell::open(Path::new("."), (80, 10))?;
        shell.resize((100, 15))?;
        assert_eq!(shell.screen().columns(), 100);
        // The marker only appears when cmd executes the loop, not in the
        // editor's echoed keystrokes.
        shell.paste_clipboard("for %i in (PTY) do @echo FLATCODE-%i\r\n");
        shell.key(KeyCode::Enter.into());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_output = false;
        loop {
            let (changed, status) = shell.poll()?;
            if let Some(status) = status {
                assert!(saw_output);
                assert_eq!(status.code(), Some(7));
                return Ok(());
            }
            if changed && !saw_output {
                let grid = shell.screen();
                saw_output = (0..grid.screen_lines()).any(|row| {
                    (0..grid.columns())
                        .map(|col| grid[Line(row as i32)][Column(col)].c)
                        .collect::<String>()
                        .contains("FLATCODE-PTY")
                });
                if saw_output {
                    shell.paste_clipboard("exit 7");
                    shell.key(KeyCode::Enter.into());
                }
            }
            assert!(Instant::now() < deadline, "ConPTY timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }
}
