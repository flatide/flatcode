use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, NONE};

pub const OWNER_ARG: &str = "--x11-clipboard-owner";

// X11 sends paste requests to the selection owner, including after the editor exits.
// A separate instance keeps serving until the next copy, without holding the terminal open.
pub(super) fn copy(text: &str) -> io::Result<()> {
    let (mut status, ready) = UnixStream::pair()?;
    status.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg(OWNER_ARG)
        .stdin(Stdio::piped())
        .stdout(OwnedFd::from(ready))
        .stderr(Stdio::null())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(text.as_bytes());
    let mut ack = [0];
    if sent.is_err() || status.read_exact(&mut ack).is_err() || ack != [1] {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("X11 clipboard owner unavailable"));
    }
    thread::spawn(move || child.wait());
    Ok(())
}

x11rb::atom_manager! {
    Atoms: AtomCookies {
        CLIPBOARD, TARGETS, TIMESTAMP, MULTIPLE, ATOM_PAIR, INCR, UTF8_STRING, TEXT,
        MIME_UTF8: b"text/plain;charset=utf-8",
        MIME_UTF8_UPPER: b"text/plain;charset=UTF-8",
        MIME_TEXT: b"text/plain",
    }
}

impl Atoms {
    fn text_targets(&self) -> [Atom; 6] {
        [
            self.UTF8_STRING,
            self.MIME_UTF8,
            self.MIME_UTF8_UPPER,
            self.MIME_TEXT,
            self.TEXT,
            AtomEnum::STRING.into(),
        ]
    }
}

struct Owner<'a> {
    conn: RustConnection,
    atoms: Atoms,
    timestamp: Timestamp,
    text: &'a [u8],
    latin1: Option<Cow<'a, [u8]>>,
    chunk: usize,
    // INCR transfers advance independently, even if two clients paste at the same time.
    transfers: HashMap<(Window, Atom), (Atom, usize)>,
}

fn selection_window(conn: &RustConnection, screen: usize) -> Result<Window, Box<dyn Error>> {
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        conn.setup().roots[screen].root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    Ok(window)
}

// The requestor deletes each property after reading it. For INCR this tells
// the owner to send the next chunk, with an empty chunk marking the end.
fn read_target(
    conn: &RustConnection,
    window: Window,
    atoms: &Atoms,
    target: Atom,
) -> Result<Option<String>, Box<dyn Error>> {
    conn.convert_selection(window, atoms.CLIPBOARD, target, target, x11rb::CURRENT_TIME)?;
    conn.flush()?;
    loop {
        if let Event::SelectionNotify(e) = conn.wait_for_event()? {
            if e.requestor == window && e.selection == atoms.CLIPBOARD && e.target == target {
                if e.property != target {
                    return Ok(None);
                }
                break;
            }
        }
    }
    let read_property = || {
        conn.get_property(true, window, target, AtomEnum::ANY, 0, u32::MAX)?
            .reply()
    };
    let mut property = read_property()?;
    let bytes = if property.type_ == atoms.INCR {
        let mut bytes = Vec::new();
        let mut chunk_type = None;
        loop {
            if !matches!(conn.wait_for_event()?, Event::PropertyNotify(e)
                if e.window == window && e.atom == target && e.state == Property::NEW_VALUE)
            {
                continue;
            }
            property = read_property()?;
            if property.format != 8
                || property.bytes_after != 0
                || *chunk_type.get_or_insert(property.type_) != property.type_
            {
                return Ok(None);
            }
            if property.value.is_empty() {
                break bytes;
            }
            bytes.extend_from_slice(&property.value);
        }
    } else {
        property.value
    };
    if property.format != 8
        || property.bytes_after != 0
        || !atoms.text_targets().contains(&property.type_)
    {
        return Ok(None);
    }
    Ok(if property.type_ == AtomEnum::STRING.into() {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        String::from_utf8(bytes).ok()
    })
}

pub(super) fn read() -> Result<String, Box<dyn Error>> {
    let (conn, screen) = RustConnection::connect(None)?;
    let atoms = Atoms::new(&conn)?.reply()?;
    if conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner != NONE {
        let window = selection_window(&conn, screen)?;
        for target in atoms.text_targets() {
            if let Some(text) = read_target(&conn, window, &atoms, target)? {
                return Ok(text);
            }
        }
    }
    Ok(String::new())
}

impl Owner<'_> {
    fn bytes(&self, ty: Atom) -> &[u8] {
        if ty == AtomEnum::STRING.into() {
            self.latin1.as_deref().unwrap_or_default()
        } else {
            self.text
        }
    }

    fn convert(
        &mut self,
        window: Window,
        target: Atom,
        property: Atom,
    ) -> Result<bool, ReplyError> {
        // A requestor may reuse a property after abandoning an earlier transfer.
        self.transfers.remove(&(window, property));
        let a = &self.atoms;
        if target == a.TARGETS {
            let mut types = vec![
                a.TARGETS,
                a.TIMESTAMP,
                a.MULTIPLE,
                a.UTF8_STRING,
                a.TEXT,
                a.MIME_UTF8,
                a.MIME_UTF8_UPPER,
                a.MIME_TEXT,
            ];
            if self.latin1.is_some() {
                types.push(AtomEnum::STRING.into());
            }
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                property,
                AtomEnum::ATOM,
                &types,
            )?;
        } else if target == a.TIMESTAMP {
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                property,
                AtomEnum::INTEGER,
                &[self.timestamp],
            )?;
        } else {
            let ty = if target == a.TEXT {
                a.UTF8_STRING
            } else if [a.UTF8_STRING, a.MIME_UTF8, a.MIME_UTF8_UPPER, a.MIME_TEXT].contains(&target)
                || (target == AtomEnum::STRING.into() && self.latin1.is_some())
            {
                target
            } else {
                return Ok(false);
            };
            let bytes = self.bytes(ty);
            if bytes.len() <= self.chunk {
                self.conn
                    .change_property8(PropMode::REPLACE, window, property, ty, bytes)?;
            } else {
                let mask = EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY;
                self.conn
                    .change_window_attributes(
                        window,
                        &ChangeWindowAttributesAux::new().event_mask(mask),
                    )?
                    .check()?;
                self.conn.change_property32(
                    PropMode::REPLACE,
                    window,
                    property,
                    a.INCR,
                    &[u32::try_from(bytes.len()).unwrap_or(u32::MAX)],
                )?;
                self.transfers.insert((window, property), (ty, 0));
            }
        }
        Ok(true)
    }

    fn multiple(&mut self, window: Window, property: Atom) -> Result<bool, ReplyError> {
        let pairs = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 4096)?
            .reply()?;
        let Some(words) = pairs.value32() else {
            return Ok(false);
        };
        // Xt uses the request property's own atom as its type for MULTIPLE.
        if ![self.atoms.ATOM_PAIR, AtomEnum::ATOM.into(), property].contains(&pairs.type_)
            || pairs.bytes_after != 0
            || pairs.value_len % 2 != 0
        {
            return Ok(false);
        }
        let mut words: Vec<_> = words.collect();
        for pair in words.chunks_exact_mut(2) {
            if pair[1] == NONE || pair[1] == property || !self.convert(window, pair[0], pair[1])? {
                pair[1] = NONE;
            }
        }
        self.conn
            .change_property32(PropMode::REPLACE, window, property, pairs.type_, &words)?;
        Ok(true)
    }

    fn request(&mut self, req: SelectionRequestEvent) -> Result<(), ReplyError> {
        let mut property = req.property;
        let ok = if req.selection != self.atoms.CLIPBOARD {
            false
        } else if req.target == self.atoms.MULTIPLE {
            property != NONE && self.multiple(req.requestor, property)?
        } else {
            if property == NONE {
                property = req.target; // Older X11 clients do not always supply a property.
            }
            self.convert(req.requestor, req.target, property)?
        };
        self.conn.send_event(
            false,
            req.requestor,
            EventMask::NO_EVENT,
            SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: req.time,
                requestor: req.requestor,
                selection: req.selection,
                target: req.target,
                property: if ok { property } else { NONE },
            },
        )?;
        Ok(())
    }

    fn next_chunk(&mut self, window: Window, property: Atom) -> Result<bool, ReplyError> {
        let key = (window, property);
        let Some((ty, offset)) = self.transfers.remove(&key) else {
            return Ok(false);
        };
        let bytes = self.bytes(ty);
        let end = (offset + self.chunk).min(bytes.len());
        self.conn
            .change_property8(PropMode::REPLACE, window, property, ty, &bytes[offset..end])?;
        if offset < end {
            self.transfers.insert(key, (ty, end));
        } else if !self.transfers.keys().any(|&(w, _)| w == window) {
            self.conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            )?;
        }
        Ok(true)
    }

    fn next_event(&self, deadline: Option<Instant>) -> Result<Option<Event>, Box<dyn Error>> {
        let Some(deadline) = deadline else {
            return Ok(Some(self.conn.wait_for_event()?));
        };
        while Instant::now() < deadline {
            if let Some(event) = self.conn.poll_for_event()? {
                return Ok(Some(event));
            }
            let remaining = Timespec::try_from(deadline.saturating_duration_since(Instant::now()))?;
            let mut socket = [PollFd::new(self.conn.stream(), PollFlags::IN)];
            match poll(&mut socket, Some(&remaining)) {
                Ok(0) => break,
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }

    fn run(&mut self) -> Result<(), Box<dyn Error>> {
        // Finish pastes already in flight after a new owner takes over. An abandoned
        // request must not keep the previous owner and its text alive indefinitely.
        let grace = Duration::from_secs(10);
        let mut deadline = None;
        while deadline.is_none() || !self.transfers.is_empty() {
            let Some(event) = self.next_event(deadline)? else {
                break;
            };
            match event {
                Event::SelectionClear(e) if e.selection == self.atoms.CLIPBOARD => {
                    deadline = Some(Instant::now() + grace);
                }
                Event::SelectionRequest(req) if deadline.is_none() => {
                    // A pasting client can disappear while its request is being handled.
                    let _ = self.request(req);
                }
                Event::PropertyNotify(e) if e.state == Property::DELETE => {
                    if self.next_chunk(e.window, e.atom)? && deadline.is_some() {
                        deadline = Some(Instant::now() + grace);
                    }
                }
                Event::DestroyNotify(e) => self.transfers.retain(|&(w, _), _| w != e.window),
                _ => {}
            }
            self.conn.flush()?;
        }
        Ok(())
    }
}

pub fn serve() -> Result<(), Box<dyn Error>> {
    rustix::process::setsid()?;
    let text = io::read_to_string(io::stdin().lock())?;
    let (conn, screen) = RustConnection::connect(None)?;
    let window = selection_window(&conn, screen)?;
    let atoms = Atoms::new(&conn)?.reply()?;
    // A PropertyNotify supplies the server's time for ownership and TIMESTAMP requests.
    conn.change_property8(
        PropMode::REPLACE,
        window,
        atoms.TIMESTAMP,
        AtomEnum::STRING,
        b"",
    )?;
    conn.flush()?;
    let timestamp = loop {
        if let Event::PropertyNotify(e) = conn.wait_for_event()? {
            break e.time;
        }
    };
    let chunk = (usize::from(conn.setup().maximum_request_length) * 4 - 24).min(64 * 1024);
    let latin1 = if text.is_ascii() {
        Some(Cow::Borrowed(text.as_bytes()))
    } else {
        text.chars()
            .map(|c| u8::try_from(u32::from(c)).ok())
            .collect::<Option<Vec<_>>>()
            .map(Cow::Owned)
    };
    conn.set_selection_owner(window, atoms.CLIPBOARD, timestamp)?;
    if conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner != window {
        return Err("X11 clipboard ownership was refused".into());
    }
    let mut ready = io::stdout().lock();
    ready.write_all(&[1])?;
    ready.flush()?;
    Owner {
        conn,
        atoms,
        timestamp,
        text: text.as_bytes(),
        latin1,
        chunk,
        transfers: HashMap::new(),
    }
    .run()
}
