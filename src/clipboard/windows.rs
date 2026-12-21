use std::io;
use std::ptr::{self, null, null_mut};
use std::time::Duration;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GHND};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};

const FORMAT: u32 = CF_UNICODETEXT as u32;

struct Clipboard(HWND);

impl Clipboard {
    fn open() -> io::Result<Self> {
        // EmptyClipboard requires a non-null owner for SetClipboardData.
        // A message-only window works even when the console is hosted elsewhere.
        // SAFETY: STATIC is a system class. The creating thread destroys this
        // window after closing the clipboard, including on failure.
        unsafe {
            let owner = CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            );
            if owner.is_null() {
                return Err(io::ErrorKind::NotConnected.into());
            }
            // Clipboard managers can briefly hold the clipboard after a copy.
            for _ in 0..10 {
                if OpenClipboard(owner) != 0 {
                    return Ok(Self(owner));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            DestroyWindow(owner);
        }
        // A busy clipboard must not paste a stale register into the shell.
        Err(io::ErrorKind::WouldBlock.into())
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: open succeeded on this thread and this guard owns the window.
        unsafe {
            CloseClipboard();
            DestroyWindow(self.0);
        }
    }
}

fn encode(text: &str) -> Vec<u16> {
    // CF_UNICODETEXT uses CRLF and a terminating UTF-16 zero.
    text.replace("\r\n", "\n")
        .replace(['\r', '\n'], "\r\n")
        .encode_utf16()
        .filter(|&unit| unit != 0)
        .chain([0])
        .collect()
}

pub(super) fn copy(text: &str) -> io::Result<()> {
    let units = encode(text);
    let _clipboard = Clipboard::open()?;
    // SAFETY: GHND allocates zeroed, movable memory. Transfer ownership only
    // after writing and unlocking the entire string, including its terminator.
    unsafe {
        let handle = GlobalAlloc(GHND, size_of_val(units.as_slice()));
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let data = GlobalLock(handle).cast::<u16>();
        if !data.is_null() {
            ptr::copy_nonoverlapping(units.as_ptr(), data, units.len());
            GlobalUnlock(handle);
            if EmptyClipboard() != 0 && !SetClipboardData(FORMAT, handle).is_null() {
                return Ok(());
            }
        }
        let err = io::Error::last_os_error();
        GlobalFree(handle);
        Err(err)
    }
}

fn decode(units: &[u16]) -> io::Result<String> {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(String::from_utf16_lossy(&units[..end]))
}

pub(super) fn read() -> io::Result<String> {
    let _clipboard = Clipboard::open()?;
    // SAFETY: the clipboard owns the returned allocation. Limit the UTF-16
    // scan to its size and copy the text while the memory is locked.
    unsafe {
        if IsClipboardFormatAvailable(FORMAT) == 0 {
            return Ok(String::new());
        }
        let handle = GetClipboardData(FORMAT);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let size = GlobalSize(handle);
        if size > isize::MAX as usize {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = decode(std::slice::from_raw_parts(data, size / size_of::<u16>()));
        GlobalUnlock(handle);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_clipboard_preserves_unicode_and_uses_crlf() {
        let units = encode("한글\t👩‍💻\ne\u{301}\r\nlast\r");
        assert_eq!(units.last(), Some(&0));
        assert_eq!(decode(&units).unwrap(), "한글\t👩‍💻\r\ne\u{301}\r\nlast\r\n");
        assert_eq!(decode(&encode("")).unwrap(), "");
    }

    #[test]
    fn windows_clipboard_stops_at_the_first_terminator() {
        assert_eq!(decode(&[65, 0, 66, 0]).unwrap(), "A");
        assert_eq!(
            decode(&[65]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
