use super::{ShellSize, IO_CHUNK};
use rustix::{fs, process, termios};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};

impl ShellSize {
    fn winsize(self) -> termios::Winsize {
        termios::Winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }
}

pub(super) struct Pty {
    child: Child,
    master: File,
}

impl Pty {
    pub fn open(directory: &Path, size: ShellSize) -> io::Result<Self> {
        let pty = rustix_openpty::openpty(None, Some(&size.winsize()))?;
        let master = File::from(pty.controller);
        fs::fcntl_setfl(&master, fs::fcntl_getfl(&master)? | fs::OFlags::NONBLOCK)?;
        let tty = File::from(pty.user);
        let program = std::env::var_os("SHELL")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        let mut command = Command::new(program);
        command
            .arg("-i")
            .current_dir(directory)
            .env("TERM", "xterm-256color")
            .env_remove("COLUMNS")
            .env_remove("LINES")
            .stdin(tty.try_clone()?)
            .stdout(tty.try_clone()?)
            .stderr(tty);
        // SAFETY: stdio is already connected to the slave. Only the setsid and
        // ioctl syscalls run between fork and exec, with no allocations or locks.
        unsafe {
            command.pre_exec(|| {
                process::setsid()?;
                process::ioctl_tiocsctty(rustix::stdio::stdin())?;
                Ok(())
            });
        }
        Ok(Self {
            child: command.spawn()?,
            master,
        })
    }

    pub fn resize(&self, size: ShellSize) -> io::Result<()> {
        termios::tcsetwinsize(&self.master, size.winsize())?;
        Ok(())
    }

    pub fn read(&mut self, buf: &mut [u8; IO_CHUNK]) -> io::Result<usize> {
        match self.master.read(buf) {
            Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => Ok(0),
            result => result,
        }
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.master.write(bytes)
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        // Hang up the foreground job and let the shell notify its other jobs.
        if let Ok(group) = termios::tcgetpgrp(&self.master) {
            let _ = process::kill_process_group(group, process::Signal::HUP);
        }
        let _ = process::kill_process(process::Pid::from_child(&self.child), process::Signal::HUP);
        for _ in 0..10 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
