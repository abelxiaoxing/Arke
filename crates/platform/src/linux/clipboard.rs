//! Files on the X11 clipboard, the way GNOME Files, Dolphin and the other file managers put them
//! there: `x-special/gnome-copied-files` (copy or cut, then the URIs) with `text/uri-list` beside
//! it for programs that read only that. One thread of Arke's own owns the connection and, while
//! Arke copied, the selection; it answers the requests of the programs that paste, and reads
//! what another program copied when Arke pastes.
//!
//! The native Wayland backend uses GPUI's focused seat instead. Only applications on opposite
//! sides of Xwayland need the compositor's clipboard bridge.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use flume::{Receiver, Sender};
use x11rb::CURRENT_TIME;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{self as x, Atom, AtomEnum, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::types::ClipboardFiles;

/// What the thread is asked.
enum Ask {
    Set(Sender<std::io::Result<u64>>, ClipboardFiles),
    Get(Sender<Option<(ClipboardFiles, u64)>>),
    HasFiles(Sender<bool>),
    ClearIf(u64),
}

static ASKS: std::sync::OnceLock<Option<Sender<Ask>>> = std::sync::OnceLock::new();
static SEQ: AtomicU64 = AtomicU64::new(0);

/// Puts files on the clipboard and returns the sequence number. Background thread; a connection
/// that can't be made is the error.
pub fn set(files: &ClipboardFiles) -> std::io::Result<u64> {
    let (reply, answers) = flume::bounded(1);
    asks()?
        .send(Ask::Set(reply, files.clone()))
        .map_err(|_send| std::io::Error::other("no X11 clipboard"))?;
    answers
        .recv()
        .map_err(|_gone| std::io::Error::other("the clipboard thread is gone"))?
}

/// The files on the clipboard with the sequence number, `None` when there are none.
pub fn get() -> std::io::Result<Option<(ClipboardFiles, u64)>> {
    let (reply, answers) = flume::bounded(1);
    asks()?
        .send(Ask::Get(reply))
        .map_err(|_send| std::io::Error::other("no X11 clipboard"))?;
    answers
        .recv()
        .map_err(|_gone| std::io::Error::other("the clipboard thread is gone"))
}

/// Whether the clipboard has files (asked of the owner's targets; cheap enough for the UI thread
/// when cached by it, as Arke does).
pub fn has_files() -> bool {
    let (reply, answers) = flume::bounded(1);
    if !asks().is_ok_and(|asks| asks.send(Ask::HasFiles(reply)).is_ok()) {
        return false;
    }
    answers
        .recv_timeout(Duration::from_millis(300))
        .unwrap_or(false)
}

/// The sequence number now: changes on every change seen.
pub fn seq() -> u64 {
    SEQ.load(Ordering::Relaxed)
}

/// Clears the clipboard if the sequence is still `at` (after a cut and paste).
pub fn clear_if(at: u64) {
    if let Some(Some(asks)) = ASKS.get() {
        let _ = asks.send(Ask::ClearIf(at));
    }
}

fn asks() -> std::io::Result<&'static Sender<Ask>> {
    ASKS.get_or_init(|| {
        let (tx, rx) = flume::unbounded();
        std::thread::Builder::new()
            .name("x11-clipboard".into())
            .spawn(move || run(rx))
            .ok()?;
        Some(tx)
    })
    .as_ref()
    .ok_or_else(|| std::io::Error::other("the clipboard thread could not start"))
}

/// The atoms the clipboard talks in.
struct Atoms {
    clipboard: Atom,
    targets: Atom,
    uri_list: Atom,
    gnome_copied: Atom,
    utf8: Atom,
    string: Atom,
    text: Atom,
    plain_utf8: Atom,
    incr: Atom,
    property: Atom,
}

struct Session {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
    /// What Arke put there, while it still owns the selection.
    owned: Option<Owned>,
    last_owner: Window,
    chunk_size: usize,
    transfers: Vec<Transfer>,
}

struct Owned {
    window: Window,
    files: ClipboardFiles,
    at: u64,
}

/// An ICCCM INCR conversion: send the next chunk only after the reader deletes the property.
struct Transfer {
    window: Window,
    property: Atom,
    target: Atom,
    data: Vec<u8>,
    offset: usize,
    deadline: Instant,
}

fn run(asks: Receiver<Ask>) {
    let Some(mut session) = Session::open() else {
        // Answer everything with "no clipboard" rather than leave askers waiting.
        while let Ok(ask) = asks.recv() {
            match ask {
                Ask::Get(reply) => {
                    let _ = reply.send(None);
                }
                Ask::HasFiles(reply) => {
                    let _ = reply.send(false);
                }
                _ => {}
            }
        }
        return;
    };
    let mut last_poll = Instant::now();
    loop {
        session.serve_events();
        let wait = if session.owned.is_some() || !session.transfers.is_empty() {
            Duration::from_millis(8)
        } else {
            Duration::from_millis(250)
        };
        if last_poll.elapsed() > Duration::from_millis(250) {
            session.notice_owner_change();
            for i in (0..session.transfers.len()).rev() {
                if session.transfers[i].deadline <= Instant::now() {
                    session.finish_transfer(i);
                }
            }
            last_poll = Instant::now();
        }
        match asks.recv_timeout(wait) {
            Ok(ask) => session.answer(ask),
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => break,
        }
    }
}

impl Session {
    fn open() -> Option<Self> {
        let (conn, screen) = x11rb::connect(None)
            .ok()
            .log_none("clipboard: no X display")?;
        let root = conn.setup().roots.get(screen)?.root;
        let window = conn.generate_id().ok().log_none("clipboard: no id")?;
        // An input-only window is all a selection owner needs; `check` waits for the server's word.
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            x11rb::protocol::xproto::WindowClass::INPUT_ONLY,
            0,
            &x11rb::protocol::xproto::CreateWindowAux::new()
                .event_mask(x11rb::protocol::xproto::EventMask::PROPERTY_CHANGE),
        )
        .ok()
        .and_then(|cookie| cookie.check().ok())
        .log_none("clipboard: no window")?;
        let atom = |name: &str| {
            conn.intern_atom(false, name.as_bytes())
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map(|reply| reply.atom)
        };
        let atoms = Atoms {
            clipboard: atom("CLIPBOARD")?,
            targets: atom("TARGETS")?,
            uri_list: atom("text/uri-list")?,
            gnome_copied: atom("x-special/gnome-copied-files")?,
            utf8: atom("UTF8_STRING")?,
            string: atom("STRING")?,
            text: atom("TEXT")?,
            plain_utf8: atom("text/plain;charset=utf-8")?,
            incr: atom("INCR")?,
            property: atom("ARKE_SELECTION")?,
        };
        let last_owner = conn
            .get_selection_owner(atoms.clipboard)
            .ok()
            .and_then(|r| r.reply().ok())
            .map_or(x11rb::NONE, |r| r.owner);
        let chunk_size = conn.maximum_request_bytes().min(256 * 1024) - 64;
        Some(Self {
            conn,
            window,
            atoms,
            owned: None,
            last_owner,
            chunk_size,
            transfers: Vec::new(),
        })
    }

    fn answer(&mut self, ask: Ask) {
        match ask {
            Ask::Set(reply, files) => {
                let _ = reply.send(self.set(files).map_err(std::io::Error::other));
            }
            Ask::Get(reply) => {
                let _ = reply.send(self.get());
            }
            Ask::HasFiles(reply) => {
                let _ = reply.send(self.has_files());
            }
            Ask::ClearIf(at) => {
                if self.owned.as_ref().is_some_and(|owned| owned.at == at) {
                    self.release_owned();
                    SEQ.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn set(&mut self, files: ClipboardFiles) -> Result<u64, x11rb::errors::ReplyOrIdError> {
        // A separate XID per acquisition lets a completed cut relinquish only its own
        // selection, even if another process takes CLIPBOARD just before we release it.
        let window = self.conn.generate_id()?;
        self.conn
            .create_window(
                0,
                window,
                self.window,
                0,
                0,
                1,
                1,
                0,
                x::WindowClass::INPUT_ONLY,
                0,
                &x::CreateWindowAux::new(),
            )?
            .check()?;
        self.conn
            .set_selection_owner(window, self.atoms.clipboard, CURRENT_TIME)?
            .check()?;
        self.release_owned();
        self.last_owner = window;
        let at = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        self.owned = Some(Owned { window, files, at });
        Ok(at)
    }

    fn release_owned(&mut self) {
        if let Some(old) = self.owned.take() {
            let _ = self.conn.destroy_window(old.window);
            let _ = self.conn.flush();
        }
    }

    /// What the owner has: Arke's own, or read from the program that copied.
    fn get(&mut self) -> Option<(ClipboardFiles, u64)> {
        if let Some(owned) = &self.owned {
            return Some((owned.files.clone(), owned.at));
        }
        let data = self
            .read(self.atoms.gnome_copied)
            .or_else(|| self.read(self.atoms.uri_list))?;
        let files = parse(&data)?;
        Some((files, SEQ.load(Ordering::Relaxed)))
    }

    fn has_files(&mut self) -> bool {
        if self.owned.is_some() {
            return true;
        }
        let owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard)
            .ok()
            .and_then(|r| r.reply().ok())
            .map_or(x11rb::NONE, |r| r.owner);
        if owner == x11rb::NONE {
            return false;
        }
        // A program that lists the file targets has files (Nautilus, Dolphin, Thunar...).
        let files = [self.atoms.uri_list, self.atoms.gnome_copied];
        self.read(self.atoms.targets).is_some_and(|targets| {
            targets
                .as_chunks::<4>()
                .0
                .iter()
                .map(|atom| u32::from_ne_bytes(*atom))
                .any(|atom| files.contains(&atom))
        })
    }

    /// Asks the owner for `target` on the selection and reads the reply (INCR included).
    fn read(&mut self, target: Atom) -> Option<Vec<u8>> {
        let property = self.atoms.property;
        self.conn.delete_property(self.window, property).ok()?;
        self.conn
            .convert_selection(
                self.window,
                self.atoms.clipboard,
                target,
                property,
                CURRENT_TIME,
            )
            .ok()?;
        self.conn.flush().ok()?;
        let mut deadline = Instant::now() + Duration::from_millis(1500);
        let mut incr_state: Option<Vec<u8>> = None;
        loop {
            while let Some(event) = self.conn.poll_for_event().ok()? {
                match event {
                    x11rb::protocol::Event::SelectionNotify(event)
                        if event.requestor == self.window
                            && event.selection == self.atoms.clipboard
                            && event.target == target =>
                    {
                        if event.property == x11rb::NONE {
                            return None;
                        }
                        let reply = self
                            .conn
                            .get_property(
                                false,
                                self.window,
                                event.property,
                                AtomEnum::ANY,
                                0,
                                1 << 22,
                            )
                            .ok()?
                            .reply()
                            .ok()?;
                        if reply.type_ == self.atoms.incr {
                            // The size comes first; the data in property notifications.
                            incr_state = Some(Vec::new());
                            let _ = self.conn.delete_property(self.window, event.property);
                            let _ = self.conn.flush();
                            continue;
                        }
                        return Some(reply.value);
                    }
                    x11rb::protocol::Event::PropertyNotify(event)
                        if event.window == self.window
                            && event.atom == property
                            && event.state == x::Property::NEW_VALUE =>
                    {
                        if let Some(buffer) = incr_state.as_mut() {
                            let reply = self
                                .conn
                                .get_property(
                                    true,
                                    self.window,
                                    property,
                                    AtomEnum::ANY,
                                    0,
                                    1 << 22,
                                )
                                .ok()?
                                .reply()
                                .ok()?;
                            if reply.value.is_empty() {
                                return Some(std::mem::take(buffer));
                            }
                            buffer.extend_from_slice(&reply.value);
                            deadline = Instant::now() + Duration::from_millis(1500);
                            let _ = self.conn.flush();
                        }
                    }
                    x11rb::protocol::Event::Error(error) => {
                        log::debug!("clipboard: {error:?}");
                        return None;
                    }
                    _ => self.handle(event),
                }
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn serve_events(&mut self) {
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            self.handle(event);
        }
    }

    fn handle(&mut self, event: x11rb::protocol::Event) {
        log::debug!("clipboard: event {event:?}");
        match event {
            x11rb::protocol::Event::SelectionRequest(request) => {
                self.answer_request(request);
            }
            x11rb::protocol::Event::SelectionClear(clear)
                if clear.selection == self.atoms.clipboard
                    && self.owned.as_ref().is_some_and(|o| o.window == clear.owner) =>
            {
                self.release_owned();
                SEQ.fetch_add(1, Ordering::Relaxed);
            }
            x11rb::protocol::Event::DestroyNotify(event) => {
                self.transfers.retain(|t| t.window != event.window);
            }
            x11rb::protocol::Event::PropertyNotify(event) if event.state == x::Property::DELETE => {
                if let Some(i) = self
                    .transfers
                    .iter()
                    .position(|t| (t.window, t.property) == (event.window, event.atom))
                {
                    self.continue_transfer(i);
                }
            }
            _ => {}
        }
    }

    fn answer_request(&mut self, request: x::SelectionRequestEvent) {
        let property = if request.property == x11rb::NONE {
            request.target
        } else {
            request.property
        };
        let sent = self.convert(&request, property).unwrap_or(false);
        let _ = self.conn.send_event(
            false,
            request.requestor,
            x::EventMask::NO_EVENT,
            x::SelectionNotifyEvent {
                response_type: x::SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: request.time,
                requestor: request.requestor,
                selection: request.selection,
                target: request.target,
                property: if sent { property } else { x11rb::NONE },
            },
        );
        let _ = self.conn.flush();
    }

    fn convert(
        &mut self,
        request: &x::SelectionRequestEvent,
        property: Atom,
    ) -> Result<bool, x11rb::errors::ReplyError> {
        let a = &self.atoms;
        let Some(owned) = self
            .owned
            .as_ref()
            .filter(|o| o.window == request.owner && request.selection == a.clipboard)
        else {
            return Ok(false);
        };
        let window = request.requestor;
        let target = request.target;
        if target == a.targets {
            self.conn
                .change_property32(
                    x::PropMode::REPLACE,
                    window,
                    property,
                    AtomEnum::ATOM,
                    &[
                        a.targets,
                        a.gnome_copied,
                        a.uri_list,
                        a.utf8,
                        a.string,
                        a.text,
                        a.plain_utf8,
                    ],
                )?
                .check()?;
            return Ok(true);
        }
        let data = if target == a.gnome_copied || target == a.uri_list {
            file_list(&owned.files, target == a.gnome_copied)
        } else if [a.utf8, a.string, a.text, a.plain_utf8].contains(&target) {
            owned
                .files
                .paths
                .iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join("\n")
                .into_bytes()
        } else {
            return Ok(false);
        };
        if data.len() <= self.chunk_size {
            self.conn
                .change_property8(x::PropMode::REPLACE, window, property, target, &data)?
                .check()?;
        } else {
            if let Some(i) = self
                .transfers
                .iter()
                .position(|t| (t.window, t.property) == (window, property))
            {
                self.finish_transfer(i);
            }
            self.conn
                .change_window_attributes(
                    window,
                    &x::ChangeWindowAttributesAux::new()
                        .event_mask(x::EventMask::PROPERTY_CHANGE | x::EventMask::STRUCTURE_NOTIFY),
                )?
                .check()?;
            self.conn
                .change_property32(
                    x::PropMode::REPLACE,
                    window,
                    property,
                    self.atoms.incr,
                    &[u32::try_from(data.len()).unwrap_or(u32::MAX)],
                )?
                .check()?;
            self.transfers.push(Transfer {
                window,
                property,
                target,
                data,
                offset: 0,
                deadline: Instant::now() + Duration::from_secs(5),
            });
        }
        Ok(true)
    }

    fn continue_transfer(&mut self, i: usize) {
        let t = &mut self.transfers[i];
        let end = (t.offset + self.chunk_size).min(t.data.len());
        let data = &t.data[t.offset..end];
        let ok = self
            .conn
            .change_property8(x::PropMode::REPLACE, t.window, t.property, t.target, data)
            .is_ok()
            && self.conn.flush().is_ok();
        if data.is_empty() || !ok {
            self.finish_transfer(i);
        } else {
            t.offset = end;
            t.deadline = Instant::now() + Duration::from_secs(5);
        }
    }

    fn finish_transfer(&mut self, i: usize) {
        let window = self.transfers.swap_remove(i).window;
        if !self.transfers.iter().any(|t| t.window == window) {
            let _ = self.conn.change_window_attributes(
                window,
                &x::ChangeWindowAttributesAux::new().event_mask(x::EventMask::NO_EVENT),
            );
            let _ = self.conn.flush();
        }
    }

    /// Another program took the selection, or dropped it: the sequence moves.
    fn notice_owner_change(&mut self) {
        let owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard)
            .ok()
            .and_then(|r| r.reply().ok())
            .map_or(x11rb::NONE, |r| r.owner);
        if owner != self.last_owner {
            self.last_owner = owner;
            if self.owned.as_ref().is_some_and(|o| o.window != owner) {
                self.release_owned();
            }
            SEQ.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The interoperable file-list MIME types, in preference order (GNOME retains cut intent).
pub const FILE_TYPES: [&str; 2] = ["x-special/gnome-copied-files", "text/uri-list"];

/// The native paths as a GNOME copy/cut offer or a CRLF-delimited URI list.
pub fn file_list(files: &ClipboardFiles, gnome: bool) -> Vec<u8> {
    let uris = files.paths.iter().map(|p| format!("file://{}", encode(p)));
    if gnome {
        let action = if files.cut { "cut" } else { "copy" };
        std::iter::once(action.to_owned())
            .chain(uris)
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes()
    } else {
        uris.flat_map(|uri| (uri + "\r\n").into_bytes()).collect()
    }
}

/// A path as a `file:` URL's path: percent-encoded where it must be.
fn encode(path: &std::path::Path) -> String {
    let mut out = String::new();
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(*byte as char);
            }
            other => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[usize::from(other >> 4)] as char);
                out.push(HEX[usize::from(other & 15)] as char);
            }
        }
    }
    out
}

/// `x-special/gnome-copied-files` ("cut\nfile:///a") or `text/uri-list` ("file:///a\r\n").
pub fn parse(data: &[u8]) -> Option<ClipboardFiles> {
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    let (cut, first) = match lines.next()?.trim() {
        "cut" => (true, lines.next()),
        "copy" => (false, lines.next()),
        other => (false, Some(other)),
    };
    let mut paths = Vec::new();
    for line in first.into_iter().chain(lines) {
        let line = line.trim();
        if let Some(path) = line.strip_prefix("file://") {
            let path = path
                .strip_prefix("localhost")
                .filter(|p| p.starts_with('/'))
                .unwrap_or(path);
            if path.starts_with('/')
                && let Some(bytes) = percent_decode(path)
            {
                paths.push(PathBuf::from(OsString::from_vec(bytes)));
            }
        }
    }
    (!paths.is_empty()).then_some(ClipboardFiles { paths, cut })
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = text.bytes();
    let mut out = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            u8::try_from((high << 4) | low).ok()?
        } else {
            byte
        };
        if byte == 0 {
            return None;
        }
        out.push(byte);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_formats_parse_into_files_with_cut_or_copy() {
        let cut =
            parse(b"cut\nfile:///home/me/a%20b.txt\nfile:///home/me/%E6%8A%A5%E5%91%8A.txt\n")
                .unwrap();
        assert!(cut.cut);
        assert_eq!(
            cut.paths,
            [
                PathBuf::from("/home/me/a b.txt"),
                PathBuf::from("/home/me/报告.txt")
            ]
        );
        let copy = parse(b"copy\nfile:///x\r\n").unwrap();
        assert!(!copy.cut && copy.paths == [PathBuf::from("/x")]);
        let list = parse(b"file:///x\r\nfile:///y\r\n").unwrap();
        assert!(!list.cut && list.paths.len() == 2);
        assert_eq!(parse(b"hello").map(|f| f.paths), None);
        assert_eq!(
            encode(std::path::Path::new("/home/me/a b/报告")),
            "/home/me/a%20b/%E6%8A%A5%E5%91%8A"
        );
    }

    #[test]
    fn uri_lists_accept_localhost_and_reject_bad_or_remote_paths() {
        let local = parse(b"file://localhost/tmp/a%20b\r\n").unwrap();
        assert_eq!(local.paths, [PathBuf::from("/tmp/a b")]);

        let mixed = parse(b"file://server/share/a\r\nfile:///tmp/local\r\n").unwrap();
        assert_eq!(mixed.paths, [PathBuf::from("/tmp/local")]);
        for invalid in [
            &b"file:///tmp/%GG"[..],
            &b"file:///tmp/%00"[..],
            &b"file:///tmp/\xff"[..],
            &b"relative/path\r\n"[..],
        ] {
            assert_eq!(parse(invalid), None);
        }
    }

    #[test]
    fn native_offers_use_the_same_bytes_as_the_x11_clipboard() {
        let files = ClipboardFiles {
            paths: vec![PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/报告")],
            cut: true,
        };
        assert_eq!(
            file_list(&files, true),
            b"cut\nfile:///tmp/a%20b\nfile:///tmp/%E6%8A%A5%E5%91%8A".to_vec()
        );
        assert_eq!(
            file_list(&files, false),
            b"file:///tmp/a%20b\r\nfile:///tmp/%E6%8A%A5%E5%91%8A\r\n".to_vec()
        );
    }
}

/// Logs why an `Option` is `None`, once per call site, and gives it back.
trait LogNone: Sized {
    fn log_none(self, why: &str) -> Self;
}

impl<T> LogNone for Option<T> {
    fn log_none(self, why: &str) -> Self {
        if self.is_none() {
            log::warn!("{why}");
        }
        self
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// One transaction on one private display: first paste after startup, in both directions,
    /// including a large selection and a cut finishing after ownership has changed.
    #[test]
    #[ignore = "needs xvfb-run and xclip"]
    fn file_selections_interoperate_with_an_independent_owner() {
        use std::io::Write as _;
        use std::process::{Child, Command, Stdio};

        struct Peer(Child);
        impl Drop for Peer {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let (conn, _) = x11rb::connect(None).unwrap();
        let clipboard = conn
            .intern_atom(false, b"CLIPBOARD")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        let owner = || {
            conn.get_selection_owner(clipboard)
                .unwrap()
                .reply()
                .unwrap()
                .owner
        };
        let wait_for = |ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(4);
            while !ready() {
                assert!(
                    Instant::now() < deadline,
                    "selection ownership did not change"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let offer = || {
            let previous = owner();
            let mut peer = Peer(
                Command::new("xclip")
                    .args([
                        "-quiet",
                        "-selection",
                        "clipboard",
                        "-i",
                        "-t",
                        FILE_TYPES[0],
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            peer.0
                .stdin
                .take()
                .unwrap()
                .write_all(b"cut\nfile:///tmp/x%20%FF.txt\n")
                .unwrap();
            wait_for(&|| owner() != x11rb::NONE && owner() != previous);
            peer
        };
        let read = |target| {
            let output = Command::new("xclip")
                .args(["-selection", "clipboard", "-o", "-t", target])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };

        let _first = offer();
        assert!(has_files(), "a cold start sees the external file target");
        let (mut files, _) = get().unwrap().unwrap();
        assert!(files.cut);
        assert_eq!(files.paths[0].as_os_str().as_bytes(), b"/tmp/x \xff.txt");
        let old = set(&files).unwrap();
        assert_eq!(read(FILE_TYPES[0]), b"cut\nfile:///tmp/x%20%FF.txt");
        assert!(
            String::from_utf8(read("TARGETS"))
                .unwrap()
                .lines()
                .any(|t| t == FILE_TYPES[1])
        );
        files.paths = (0..16_384)
            .map(|n| PathBuf::from(format!("/tmp/numbered file {n}.txt")))
            .collect();
        assert!(file_list(&files, false).len() > 256 * 1024);
        let current = set(&files).unwrap();
        clear_if(old);
        assert_eq!(read(FILE_TYPES[1]), file_list(&files, false));
        let _next = offer();
        clear_if(current);
        assert_eq!(read(FILE_TYPES[0]), b"cut\nfile:///tmp/x%20%FF.txt\n");
        let last = set(&files).unwrap();
        clear_if(last);
        wait_for(&|| owner() == x11rb::NONE);
        assert!(!has_files());
    }
}
