//! Xdnd v3–5: https://www.freedesktop.org/wiki/Specifications/XDND/
//! XI2's implicit button grab stays with the application. A short-lived selection window on a
//! separate connection does target discovery and serves conversions, including while awaiting
//! Status/Finished. No server round trips on the UI thread for outgoing pointer motion.

use super::XcbAtoms;
use anyhow::{Result, ensure};
use calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic, ping};
use futures::channel::oneshot;
use gpui::{ExternalPaths, FileDragPaths, FileDropEvent, Pixels, Point, point, px};
use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    os::fd::AsFd,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;
use x11rb::{
    CURRENT_TIME, NONE,
    connection::{Connection, RequestConnection},
    protocol::{
        Event,
        xproto::{self as x, AtomEnum, ConnectionExt as _, EventMask, Window},
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const VERSION: u32 = 5;
const STATUS_TIMEOUT: Duration = Duration::from_secs(1);
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);

fn uri_list(paths: &FileDragPaths) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    for (path, _) in paths.entries() {
        let url = Url::from_file_path(path).ok()?;
        data.extend_from_slice(url.as_str().as_bytes());
        data.extend_from_slice(b"\r\n");
    }
    (!data.is_empty()).then_some(data)
}

fn parse_paths(data: &[u8]) -> Option<ExternalPaths> {
    let paths = std::str::from_utf8(data)
        .ok()?
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
        .filter_map(|s| Url::parse(s).ok()?.to_file_path().ok())
        .collect::<smallvec::SmallVec<_>>();
    (!paths.is_empty()).then_some(ExternalPaths(paths))
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Position {
    root: Window,
    x: i16,
    y: i16,
    time: u32,
}

impl Position {
    pub(super) fn from_xi(root: Window, x: i32, y: i32, time: u32) -> Self {
        Self {
            root,
            x: (x >> 16) as i16,
            y: (y >> 16) as i16,
            time,
        }
    }

    fn packed(self) -> u32 {
        (u32::from(self.x as u16) << 16) | u32::from(self.y as u16)
    }
}

#[derive(Clone, Copy)]
enum Input {
    Move(Position),
    Release(Position),
    Cancel,
    Retire,
}

pub(super) struct Outgoing {
    pub(super) origin: Window,
    pub(super) pressed: bool,
    pending: Arc<Mutex<Option<Input>>>,
    wake: ping::Ping,
}

impl Outgoing {
    pub(super) fn start(
        display: String,
        origin: Window,
        atoms: XcbAtoms,
        pos: Position,
        paths: &FileDragPaths,
    ) -> Result<Option<(Self, oneshot::Receiver<()>)>> {
        let Some(bytes) = uri_list(paths) else {
            return Ok(None);
        };
        let (wake, source) = ping::make_ping()?;
        let pending = Arc::new(Mutex::new(None));
        let mailbox = pending.clone();
        let (ended, receiver) = oneshot::channel();
        std::thread::Builder::new()
            .name("X11 file drag".into())
            .spawn(move || {
                if let Err(error) = serve(&display, origin, atoms, pos, &bytes, source, mailbox) {
                    log::warn!("X11 file drag ended: {error:#}");
                }
                let _ = ended.send(());
            })?;
        Ok(Some((
            Self {
                origin,
                pressed: true,
                pending,
                wake,
            },
            receiver,
        )))
    }

    fn send(&self, input: Input) {
        *self.pending.lock() = Some(input);
        self.wake.ping();
    }

    pub(super) fn motion(&self, pos: Position) {
        self.send(Input::Move(pos));
    }

    pub(super) fn release(&mut self, pos: Position) {
        self.pressed = false;
        self.send(Input::Release(pos));
    }

    pub(super) fn cancel(&mut self) {
        self.pressed = false;
        self.send(Input::Cancel);
    }
}

impl Drop for Outgoing {
    // After Drop, the peer may still be converting data. Let that transaction finish even
    // if the user starts another gesture; a new selection owner or the deadline also ends it.
    fn drop(&mut self) {
        self.send(Input::Retire);
    }
}

fn message(
    conn: &impl Connection,
    dest: Window,
    window: Window,
    kind: u32,
    data: [u32; 5],
) -> Result<()> {
    conn.send_event(
        false,
        dest,
        EventMask::NO_EVENT,
        x::ClientMessageEvent::new(32, window, kind, data),
    )?;
    Ok(())
}

fn first_property(conn: &impl Connection, window: Window, name: u32, ty: AtomEnum) -> Option<u32> {
    conn.get_property(false, window, name, ty, 0, 1)
        .ok()?
        .reply()
        .ok()?
        .value32()?
        .next()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    window: Window,
    proxy: Window,
    version: u32,
}

impl Target {
    fn at(conn: &impl Connection, a: &XcbAtoms, pos: Position) -> Option<Self> {
        let first = conn
            .translate_coordinates(pos.root, pos.root, pos.x, pos.y)
            .ok()?
            .reply()
            .ok()?
            .child;
        let mut window = if first == NONE { pos.root } else { first };
        loop {
            // Use the coordinates of the XI event, not QueryPointer's (possibly much later)
            // pointer position. Descend through window-manager frames.
            let proxy = first_property(conn, window, a.XdndProxy, AtomEnum::WINDOW)
                .filter(|&p| {
                    p != NONE
                        && (p == window
                            || first_property(conn, p, a.XdndProxy, AtomEnum::WINDOW) == Some(p))
                })
                .unwrap_or(window);
            if let Some(version) = first_property(conn, proxy, a.XdndAware, AtomEnum::ATOM)
                && version >= 3
                && (window != pos.root || proxy != window)
            {
                return Some(Self {
                    window,
                    proxy,
                    version: version.min(VERSION),
                });
            }
            let child = conn
                .translate_coordinates(pos.root, window, pos.x, pos.y)
                .ok()?
                .reply()
                .ok()?
                .child;
            if child == NONE {
                return None;
            }
            window = child;
        }
    }
}

struct Visit {
    target: Target,
    // At most one Position is in flight. Status describes that position, not the latest XI event.
    sent: u32,
    pending: Option<Position>,
    waiting: bool,
    accepted: Option<bool>,
}

struct Source<'a> {
    conn: &'a RustConnection,
    atoms: XcbAtoms,
    id: Window,
    acquired: u32,
    bytes: &'a [u8],
    visit: Option<Visit>,
    release: Option<u32>,
    dropped: bool,
    done: bool,
    deadline: Option<Instant>,
    // Requestors need not be the target window (GTK, for example, uses a helper window).
    transfers: BTreeMap<(Window, u32), usize>,
    chunk_size: usize,
}

impl Source<'_> {
    fn send(&self, t: Target, kind: u32, payload: [u32; 4]) -> Result<()> {
        let [a, b, c, d] = payload;
        message(self.conn, t.proxy, t.window, kind, [self.id, a, b, c, d])
    }

    fn leave(&mut self) -> Result<()> {
        if let Some(v) = self.visit.take() {
            self.send(v.target, self.atoms.XdndLeave, [0; 4])?;
            self.update_watch(v.target.window)?;
            if v.target.proxy != v.target.window {
                self.update_watch(v.target.proxy)?;
            }
        }
        Ok(())
    }

    fn update_watch(&self, w: Window) -> Result<()> {
        let mut mask = EventMask::NO_EVENT;
        if self
            .visit
            .as_ref()
            .is_some_and(|v| v.target.window == w || v.target.proxy == w)
        {
            mask |= EventMask::STRUCTURE_NOTIFY;
        }
        if self.transfers.keys().any(|&(requestor, _)| requestor == w) {
            mask |= EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE;
        }
        self.conn
            .change_window_attributes(w, &x::ChangeWindowAttributesAux::new().event_mask(mask))?;
        Ok(())
    }

    fn position(&mut self, pos: Position) -> Result<()> {
        let t = Target::at(self.conn, &self.atoms, pos);
        if self.visit.as_ref().map(|v| v.target) != t {
            self.leave()?;
            if let Some(t) = t {
                self.send(
                    t,
                    self.atoms.XdndEnter,
                    [t.version << 24, self.atoms.TextUriList, 0, 0],
                )?;
                self.visit = Some(Visit {
                    target: t,
                    sent: pos.packed(),
                    pending: None,
                    waiting: false,
                    accepted: None,
                });
                self.update_watch(t.window)?;
                if t.proxy != t.window {
                    self.update_watch(t.proxy)?;
                }
                self.send_position(pos)?;
            }
        } else if let Some(v) = self.visit.as_mut() {
            if v.waiting {
                v.pending = (v.sent != pos.packed()).then_some(pos);
            } else if v.sent != pos.packed() {
                self.send_position(pos)?;
            }
        }
        Ok(())
    }

    fn send_position(&mut self, pos: Position) -> Result<()> {
        let v = self.visit.as_mut().unwrap();
        v.waiting = true;
        v.sent = pos.packed();
        let t = v.target;
        self.send(
            t,
            self.atoms.XdndPosition,
            [0, pos.packed(), pos.time, self.atoms.XdndActionCopy],
        )
    }

    fn decide_drop(&mut self) -> Result<()> {
        let Some(time) = self.release else {
            return Ok(());
        };
        match &self.visit {
            Some(v) if v.waiting && v.accepted.is_some() => {
                self.deadline.get_or_insert(Instant::now() + STATUS_TIMEOUT);
            }
            Some(v) if !v.waiting && v.accepted == Some(true) => {
                self.send(v.target, self.atoms.XdndDrop, [0, time, 0, 0])?;
                self.dropped = true;
                self.deadline = Some(Instant::now() + FINISH_TIMEOUT);
            }
            _ => {
                self.leave()?;
                self.done = true;
            }
        }
        Ok(())
    }

    fn selection(&mut self, e: x::SelectionRequestEvent) -> Result<()> {
        let a = self.atoms;
        let prop = if e.property == NONE {
            e.target
        } else {
            e.property
        };
        let ok = if e.owner != self.id
            || e.selection != a.XdndSelection
            || self.visit.is_none()
            || (e.time != CURRENT_TIME && (e.time.wrapping_sub(self.acquired) as i32) < 0)
        {
            false
        } else if e.target == a.TARGETS {
            self.conn
                .change_property32(
                    x::PropMode::REPLACE,
                    e.requestor,
                    prop,
                    AtomEnum::ATOM,
                    &[a.TARGETS, a.TIMESTAMP, a.TextUriList],
                )?
                .check()
                .is_ok()
        } else if e.target == a.TIMESTAMP {
            self.conn
                .change_property32(
                    x::PropMode::REPLACE,
                    e.requestor,
                    prop,
                    AtomEnum::INTEGER,
                    &[self.acquired],
                )?
                .check()
                .is_ok()
        } else if e.target != a.TextUriList {
            false
        } else if self.bytes.len() <= self.chunk_size {
            self.conn
                .change_property8(
                    x::PropMode::REPLACE,
                    e.requestor,
                    prop,
                    e.target,
                    self.bytes,
                )?
                .check()
                .is_ok()
        } else {
            self.transfers.insert((e.requestor, prop), 0);
            self.update_watch(e.requestor)?;
            let ok = self
                .conn
                .change_property32(
                    x::PropMode::REPLACE,
                    e.requestor,
                    prop,
                    a.INCR,
                    &[self.bytes.len().min(u32::MAX as usize) as u32],
                )?
                .check()
                .is_ok();
            if !ok {
                self.transfers.remove(&(e.requestor, prop));
                self.update_watch(e.requestor)?;
            }
            ok
        };
        self.conn.send_event(
            false,
            e.requestor,
            EventMask::NO_EVENT,
            x::SelectionNotifyEvent {
                response_type: x::SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: e.time,
                requestor: e.requestor,
                selection: e.selection,
                target: e.target,
                property: if ok { prop } else { NONE },
            },
        )?;
        if ok && self.dropped {
            self.deadline = Some(Instant::now() + FINISH_TIMEOUT);
        }
        Ok(())
    }

    fn event(&mut self, e: Event) -> Result<()> {
        let a = self.atoms;
        match e {
            Event::ClientMessage(e) if e.window == self.id && e.format == 32 => {
                let [target, flags, _, _, action] = e.data.as_data32();
                let Some(v) = self.visit.as_mut().filter(|v| v.target.window == target) else {
                    return Ok(());
                };
                if e.type_ == a.XdndStatus && !self.dropped && v.waiting {
                    v.accepted = Some(
                        flags & 1 != 0
                            && (action == a.XdndActionCopy || action == a.XdndActionPrivate),
                    );
                    v.waiting = false;
                    if let Some(pos) = v.pending.take() {
                        self.send_position(pos)?;
                    }
                    self.decide_drop()?;
                } else if e.type_ == a.XdndFinished && self.dropped {
                    // Copy/private never require source-side deletion, regardless of success.
                    self.done = true;
                }
            }
            Event::SelectionRequest(e) => self.selection(e)?,
            Event::SelectionClear(e) if e.selection == a.XdndSelection => self.done = true,
            Event::KeyPress(e) if self.release.is_none() => {
                if self
                    .conn
                    .get_keyboard_mapping(e.detail, 1)?
                    .reply()?
                    .keysyms
                    .contains(&0xff1b)
                {
                    self.done = true;
                }
            }
            Event::DestroyNotify(e) => {
                self.transfers.retain(|&(window, _), _| window != e.window);
                if self
                    .visit
                    .as_ref()
                    .is_some_and(|v| v.target.window == e.window || v.target.proxy == e.window)
                {
                    self.visit = None;
                    if self.release.is_some() {
                        self.done = true;
                    }
                }
            }
            Event::PropertyNotify(e) if e.state == x::Property::DELETE => {
                if let Some(offset) = self.transfers.get_mut(&(e.window, e.atom)) {
                    let end = (*offset + self.chunk_size).min(self.bytes.len());
                    let chunk = &self.bytes[*offset..end];
                    *offset = end;
                    self.conn.change_property8(
                        x::PropMode::REPLACE,
                        e.window,
                        e.atom,
                        a.TextUriList,
                        chunk,
                    )?;
                    if chunk.is_empty() {
                        self.transfers.remove(&(e.window, e.atom));
                        self.update_watch(e.window)?;
                    }
                    if self.dropped {
                        self.deadline = Some(Instant::now() + FINISH_TIMEOUT);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn serve(
    display: &str,
    origin: Window,
    atoms: XcbAtoms,
    initial: Position,
    bytes: &[u8],
    wake: ping::PingSource,
    mailbox: Arc<Mutex<Option<Input>>>,
) -> Result<()> {
    let (conn, _) = RustConnection::connect(Some(display))?;
    let id = conn.generate_id()?;
    conn.create_window(
        0,
        id,
        initial.root,
        0,
        0,
        1,
        1,
        0,
        x::WindowClass::INPUT_ONLY,
        0,
        &x::CreateWindowAux::new(),
    )?;
    conn.set_selection_owner(id, atoms.XdndSelection, initial.time)?;
    ensure!(
        conn.get_selection_owner(atoms.XdndSelection)?
            .reply()?
            .owner
            == id,
        "could not acquire XdndSelection"
    );
    // Escape must work even under focus-follows-mouse. Closing this private connection always
    // releases the grab; never steal the application's XI2 pointer grab.
    let keyboard = conn
        .grab_keyboard(
            false,
            origin,
            initial.time,
            x::GrabMode::ASYNC,
            x::GrabMode::ASYNC,
        )?
        .reply()?
        .status
        == x::GrabStatus::SUCCESS;
    let mut s = Source {
        conn: &conn,
        atoms,
        id,
        acquired: initial.time,
        bytes,
        visit: None,
        release: None,
        dropped: false,
        done: false,
        deadline: None,
        transfers: BTreeMap::new(),
        chunk_size: (conn.maximum_request_bytes() - 32).min(256 * 1024),
    };
    let mut events = EventLoop::<()>::try_new()?;
    events
        .handle()
        .insert_source(
            Generic::new(
                conn.stream().as_fd().try_clone_to_owned()?,
                Interest::READ,
                Mode::Level,
            ),
            |_, _, _| Ok(PostAction::Continue),
        )
        .map_err(|e| anyhow::anyhow!("register X11 drag socket: {e}"))?;
    events
        .handle()
        .insert_source(wake, |_, _, _| ())
        .map_err(|e| anyhow::anyhow!("register X11 drag input: {e}"))?;
    s.position(initial)?;
    loop {
        while let Some(e) = conn.poll_for_event()? {
            s.event(e)?;
            if s.done {
                break;
            }
        }
        let input = mailbox.lock().take();
        if !s.done {
            match input {
                Some(Input::Move(p)) if s.release.is_none() => s.position(p)?,
                Some(Input::Release(p)) if s.release.is_none() => {
                    if keyboard {
                        conn.ungrab_keyboard(p.time)?;
                    }
                    s.position(p)?;
                    s.release = Some(p.time);
                    s.decide_drop()?;
                }
                Some(Input::Cancel) => s.done = true,
                Some(Input::Retire) if !s.dropped => s.done = true,
                _ => {}
            }
        }
        if s.done || s.deadline.is_some_and(|d| Instant::now() >= d) {
            if !s.dropped {
                s.leave()?;
            }
            conn.flush()?;
            break;
        }
        conn.flush()?;
        // Synchronous discovery/property requests above may have read events off the socket
        // into x11rb's queue. Never sleep with such an event pending.
        if let Some(e) = conn.poll_for_event()? {
            s.event(e)?;
            continue;
        }
        events.dispatch(
            s.deadline
                .map(|d| d.saturating_duration_since(Instant::now())),
            &mut (),
        )?;
    }
    Ok(())
}

// Receiving is also used when a platform-owned drag re-enters its GPUI window. Entered
// restores the original typed drag; Exited suspends it again. Do not deliver a synthetic
// mouse-up (Submit) until a matching, successfully converted selection has arrived.
#[derive(Default)]
pub(super) struct Incoming(Option<Offer>);

struct Offer {
    source: Window,
    target: Window,
    version: u32,
    position: Point<Pixels>,
    payload: Payload,
    // Mask before this receiver subscribed to source destruction.
    original_mask: EventMask,
}

enum Payload {
    Offered,
    Requested(u32),
    Incremental(Vec<u8>),
    Ready,
    Rejected,
}

impl Incoming {
    pub(super) fn destination(&self, event: &Event, a: &XcbAtoms) -> Option<Window> {
        match event {
            Event::ClientMessage(e)
                if e.format == 32
                    && [a.XdndEnter, a.XdndPosition, a.XdndLeave, a.XdndDrop]
                        .contains(&e.type_) =>
            {
                Some(e.window)
            }
            Event::SelectionNotify(e) if e.selection == a.XdndSelection => Some(e.requestor),
            Event::PropertyNotify(e) if e.atom == a.XDND_DATA => Some(e.window),
            Event::DestroyNotify(e) => self
                .0
                .as_ref()
                .filter(|o| o.source == e.window)
                .map(|o| o.target),
            _ => None,
        }
    }

    pub(super) fn forget_window(&mut self, conn: &impl Connection, window: Window) {
        if self.0.as_ref().is_some_and(|o| o.target == window) {
            self.clear(conn);
        }
    }

    fn clear(&mut self, conn: &impl Connection) {
        if let Some(o) = self.0.take()
            && !o.original_mask.contains(EventMask::STRUCTURE_NOTIFY)
        {
            let _ = conn.change_window_attributes(
                o.source,
                &x::ChangeWindowAttributesAux::new().event_mask(o.original_mask),
            );
        }
    }

    pub(super) fn handle(
        &mut self,
        conn: &impl Connection,
        a: &XcbAtoms,
        root: Window,
        scale: f32,
        event: &Event,
    ) -> Result<Option<FileDropEvent>> {
        if let Event::ClientMessage(e) = event
            && e.type_ == a.XdndEnter
        {
            let [source, flags, t1, t2, t3] = e.data.as_data32();
            let version = flags >> 24;
            if self.0.is_some() || !(3..=VERSION).contains(&version) {
                return Ok(None);
            }
            let supported = [t1, t2, t3].contains(&a.TextUriList)
                || (flags & 1 != 0
                    && conn
                        .get_property(false, source, a.XdndTypeList, AtomEnum::ATOM, 0, 65536)?
                        .reply()?
                        .value32()
                        .is_some_and(|mut types| types.any(|ty| ty == a.TextUriList)));
            let original_mask = conn.get_window_attributes(source)?.reply()?.your_event_mask;
            if !original_mask.contains(EventMask::STRUCTURE_NOTIFY) {
                conn.change_window_attributes(
                    source,
                    &x::ChangeWindowAttributesAux::new()
                        .event_mask(original_mask | EventMask::STRUCTURE_NOTIFY),
                )?;
            }
            self.0 = Some(Offer {
                source,
                target: e.window,
                version,
                position: Point::default(),
                original_mask,
                payload: if supported {
                    Payload::Offered
                } else {
                    Payload::Rejected
                },
            });
            return Ok(None);
        }
        let Some(o) = self.0.as_mut() else {
            return Ok(None);
        };
        match event {
            Event::ClientMessage(e)
                if e.window == o.target && e.data.as_data32()[0] == o.source =>
            {
                let [_, _, packed, time, _] = e.data.as_data32();
                if e.type_ == a.XdndPosition {
                    let p = conn
                        .translate_coordinates(
                            root,
                            o.target,
                            (packed >> 16) as i16,
                            packed as i16,
                        )?
                        .reply()?;
                    o.position = point(
                        px(f32::from(p.dst_x) / scale),
                        px(f32::from(p.dst_y) / scale),
                    );
                    match &o.payload {
                        Payload::Offered => {
                            o.payload = Payload::Requested(time);
                            conn.convert_selection(
                                o.target,
                                a.XdndSelection,
                                a.TextUriList,
                                a.XDND_DATA,
                                time,
                            )?;
                        }
                        Payload::Ready => {
                            o.status(conn, a)?;
                            return Ok(Some(FileDropEvent::Pending {
                                position: o.position,
                            }));
                        }
                        Payload::Rejected => o.status(conn, a)?,
                        Payload::Requested(_) | Payload::Incremental(_) => {}
                    }
                } else if e.type_ == a.XdndLeave || e.type_ == a.XdndDrop {
                    let accepted = matches!(o.payload, Payload::Ready);
                    let drop = e.type_ == a.XdndDrop;
                    if drop {
                        let success = o.version >= 5 && accepted;
                        message(
                            conn,
                            o.source,
                            o.source,
                            a.XdndFinished,
                            [
                                o.target,
                                u32::from(success),
                                if success { a.XdndActionCopy } else { NONE },
                                0,
                                0,
                            ],
                        )?;
                    }
                    let input = accepted.then(|| {
                        if drop {
                            FileDropEvent::Submit {
                                position: o.position,
                            }
                        } else {
                            FileDropEvent::Exited
                        }
                    });
                    self.clear(conn);
                    return Ok(input);
                }
            }
            Event::SelectionNotify(e)
                if e.requestor == o.target
                    && e.target == a.TextUriList
                    && matches!(o.payload, Payload::Requested(t) if t == e.time) =>
            {
                if e.property == a.XDND_DATA {
                    let prop = read_data(conn, o.target, a)?;
                    if prop.type_ == a.INCR && prop.format == 32 && prop.value_len == 1 {
                        o.payload = Payload::Incremental(Vec::new());
                    } else {
                        let paths = (prop.type_ == a.TextUriList
                            && prop.format == 8
                            && prop.bytes_after == 0)
                            .then(|| parse_paths(&prop.value))
                            .flatten();
                        return o.converted(conn, a, paths);
                    }
                } else if e.property == NONE {
                    return o.converted(conn, a, None);
                }
            }
            Event::PropertyNotify(e)
                if e.window == o.target && e.state == x::Property::NEW_VALUE =>
            {
                if let Payload::Incremental(bytes) = &mut o.payload {
                    let prop = read_data(conn, o.target, a)?;
                    if prop.type_ != a.TextUriList
                        || prop.format != 8
                        || prop.bytes_after != 0
                        || bytes.len().saturating_add(prop.value.len()) > MAX_INCOMING_BYTES
                    {
                        return o.converted(conn, a, None);
                    }
                    if prop.value.is_empty() {
                        let paths = parse_paths(bytes);
                        return o.converted(conn, a, paths);
                    }
                    bytes.extend(prop.value);
                }
            }
            Event::DestroyNotify(_) => {
                let ready = matches!(o.payload, Payload::Ready);
                self.0 = None;
                return Ok(ready.then_some(FileDropEvent::Exited));
            }
            _ => {}
        }
        Ok(None)
    }
}

const MAX_INCOMING_BYTES: usize = 64 << 20;

fn read_data(conn: &impl Connection, target: Window, a: &XcbAtoms) -> Result<x::GetPropertyReply> {
    let prop = conn
        .get_property(
            true,
            target,
            a.XDND_DATA,
            AtomEnum::ANY,
            0,
            (MAX_INCOMING_BYTES / 4) as u32,
        )?
        .reply()?;
    if prop.bytes_after != 0 {
        conn.delete_property(target, a.XDND_DATA)?;
    }
    Ok(prop)
}

impl Offer {
    fn status(&self, conn: &impl Connection, a: &XcbAtoms) -> Result<()> {
        let accepted = matches!(self.payload, Payload::Ready);
        message(
            conn,
            self.source,
            self.source,
            a.XdndStatus,
            [
                self.target,
                2 | u32::from(accepted),
                0,
                0,
                if accepted { a.XdndActionCopy } else { NONE },
            ],
        )
    }

    fn converted(
        &mut self,
        conn: &impl Connection,
        a: &XcbAtoms,
        paths: Option<ExternalPaths>,
    ) -> Result<Option<FileDropEvent>> {
        self.payload = if paths.is_some() {
            Payload::Ready
        } else {
            Payload::Rejected
        };
        self.status(conn, a)?;
        Ok(paths.map(|paths| FileDropEvent::Entered {
            position: self.position,
            paths,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

    #[test]
    fn file_list_preserves_unix_names_and_does_not_truncate_after_4k() {
        let first = PathBuf::from(OsString::from_vec(b"/tmp/a b#\xff\n".to_vec()));
        let mut entries = vec![(first.clone(), false)];
        entries.extend((0..512).map(|i| (PathBuf::from(format!("/tmp/folder {i}")), true)));
        let bytes = uri_list(&FileDragPaths::new(entries.clone())).unwrap();
        assert!(bytes.starts_with(b"file:///tmp/a%20b%23%FF%0A\r\n"));
        let paths = parse_paths(&bytes).unwrap();
        assert!(paths.0.iter().eq(entries.iter().map(|(p, _)| p)));
    }

    // Explicit opt-in: this creates windows and a keyboard grab, so never select the real
    // desktop from DISPLAY. In a private Xvfb, the independent X client below is the target.
    #[test]
    #[ignore = "requires ARKE_XDND_TEST_DISPLAY on an isolated Xvfb"]
    fn external_client_xdnd() -> Result<()> {
        let display = std::env::var("ARKE_XDND_TEST_DISPLAY")?;
        let (conn, screen) = RustConnection::connect(Some(&display))?;
        let root = conn.setup().roots[screen].root;
        let atoms = XcbAtoms::new(&conn)?.reply()?;
        let clipboard = conn.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        let old_clipboard = conn.get_selection_owner(clipboard)?.reply()?.owner;
        let window = |xpos: i16| -> Result<Window> {
            let id = conn.generate_id()?;
            conn.create_window(
                0,
                id,
                root,
                xpos,
                0,
                80,
                80,
                0,
                x::WindowClass::INPUT_OUTPUT,
                0,
                &x::CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?;
            conn.map_window(id)?;
            Ok(id)
        };
        let target = window(0)?;
        let next = window(90)?;
        // Use a different window for conversion, and a third (non-target) atom for its property.
        let requestor = window(180)?;
        conn.change_property32(
            x::PropMode::REPLACE,
            target,
            atoms.XdndAware,
            AtomEnum::ATOM,
            &[4],
        )?;
        conn.change_property32(
            x::PropMode::REPLACE,
            next,
            atoms.XdndAware,
            AtomEnum::ATOM,
            &[5],
        )?;
        conn.flush()?;
        fn event<T>(
            conn: &RustConnection,
            mut accept: impl FnMut(Event) -> Option<T>,
        ) -> Result<T> {
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                while let Some(e) = conn.poll_for_event()? {
                    if let Some(v) = accept(e) {
                        return Ok(v);
                    }
                }
                ensure!(
                    Instant::now() < until,
                    "timed out waiting for an X11 peer event"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let wire = |ty, window| -> Result<[u32; 5]> {
            event(&conn, |e| match e {
                Event::ClientMessage(e)
                    if e.type_ == ty && e.window == window && e.format == 32 =>
                {
                    Some(e.data.as_data32())
                }
                _ => None,
            })
        };
        let time = event(&conn, |e| match e {
            Event::PropertyNotify(p) => Some(p.time),
            _ => None,
        })?;
        let pos = Position {
            root,
            x: 10,
            y: 11,
            time,
        };
        let paths = FileDragPaths::new([(
            PathBuf::from(OsString::from_vec(b"/tmp/x y\xff".to_vec())),
            false,
        )]);
        let (mut drag, ended) =
            Outgoing::start(display.clone(), requestor, atoms, pos, &paths)?.unwrap();
        let enter = wire(atoms.XdndEnter, target)?;
        let source = enter[0];
        assert_eq!(enter, [source, 4 << 24, atoms.TextUriList, 0, 0]);
        assert_eq!(
            wire(atoms.XdndPosition, target)?,
            [source, 0, 10 << 16 | 11, time, atoms.XdndActionCopy]
        );
        let pos = Position { x: 100, ..pos };
        drag.motion(pos);
        assert_eq!(wire(atoms.XdndLeave, target)?, [source, 0, 0, 0, 0]);
        assert_eq!(
            wire(atoms.XdndEnter, next)?,
            [source, 5 << 24, atoms.TextUriList, 0, 0]
        );
        assert_eq!(wire(atoms.XdndPosition, next)?[2], 100 << 16 | 11);
        message(
            &conn,
            source,
            source,
            atoms.XdndStatus,
            [next, 1, 0, 0, atoms.XdndActionCopy],
        )?;
        let convert = |ty, prop| -> Result<u32> {
            conn.convert_selection(requestor, atoms.XdndSelection, ty, prop, time)?;
            conn.flush()?;
            event(&conn, |e| match e {
                Event::SelectionNotify(e)
                    if e.requestor == requestor
                        && e.target == ty
                        && e.selection == atoms.XdndSelection
                        && e.time == time =>
                {
                    Some(e.property)
                }
                _ => None,
            })
        };
        assert_eq!(convert(atoms.UTF8_STRING, atoms.XDND_DATA)?, NONE);
        // ICCCM obsolete requestors may omit the property: notify the actual fallback atom.
        assert_eq!(convert(atoms.TARGETS, NONE)?, atoms.TARGETS);
        let types = conn
            .get_property(true, requestor, atoms.TARGETS, AtomEnum::ATOM, 0, 32)?
            .reply()?;
        assert!(types.value32().unwrap().any(|a| a == atoms.TextUriList));
        drag.release(pos);
        assert_eq!(wire(atoms.XdndDrop, next)?, [source, 0, time, 0, 0]);
        assert_eq!(
            convert(atoms.TextUriList, atoms.XDND_DATA)?,
            atoms.XDND_DATA
        );
        let payload = conn
            .get_property(true, requestor, atoms.XDND_DATA, atoms.TextUriList, 0, 128)?
            .reply()?;
        assert_eq!(payload.value, b"file:///tmp/x%20y%FF\r\n");
        message(
            &conn,
            source,
            source,
            atoms.XdndFinished,
            [next, 1, atoms.XdndActionCopy, 0, 0],
        )?;
        conn.flush()?;
        smol::block_on(ended)?;
        assert_eq!(
            conn.get_selection_owner(atoms.XdndSelection)?
                .reply()?
                .owner,
            NONE
        );
        assert_eq!(
            conn.get_selection_owner(clipboard)?.reply()?.owner,
            old_clipboard
        );

        // New gesture, stale acceptance from a different window: release must Leave, not Drop.
        // Get a fresh timestamp (selection acquisition predating last ownership is ignored).
        conn.change_property32(
            x::PropMode::REPLACE,
            requestor,
            atoms.TIMESTAMP,
            AtomEnum::INTEGER,
            &[0],
        )?;
        conn.flush()?;
        let time = event(&conn, |e| match e {
            Event::PropertyNotify(e) if e.atom == atoms.TIMESTAMP => Some(e.time),
            _ => None,
        })?;
        let pos = Position { time, ..pos };
        let (mut drag, ended) =
            Outgoing::start(display.clone(), requestor, atoms, pos, &paths)?.unwrap();
        let source = wire(atoms.XdndEnter, next)?[0];
        wire(atoms.XdndPosition, next)?;
        message(
            &conn,
            source,
            source,
            atoms.XdndStatus,
            [target, 1, 0, 0, atoms.XdndActionCopy],
        )?;
        conn.flush()?;
        drag.release(pos);
        wire(atoms.XdndLeave, next)?;
        smol::block_on(ended)?;

        // Reverse roles. This also exercises the receive path used to restore the original
        // typed drag on re-entry. A real external selection owner sends INCR and a decoy
        // SelectionNotify, rather than handing paths directly to GPUI.
        let (peer, _) = RustConnection::connect(Some(&display))?;
        let src = peer.generate_id()?;
        peer.create_window(
            0,
            src,
            root,
            0,
            0,
            1,
            1,
            0,
            x::WindowClass::INPUT_ONLY,
            0,
            &x::CreateWindowAux::new(),
        )?;
        peer.set_selection_owner(src, atoms.XdndSelection, CURRENT_TIME)?;
        assert_eq!(
            peer.get_selection_owner(atoms.XdndSelection)?
                .reply()?
                .owner,
            src
        );
        conn.change_property32(
            x::PropMode::REPLACE,
            requestor,
            atoms.TIMESTAMP,
            AtomEnum::INTEGER,
            &[0],
        )?;
        conn.flush()?;
        let time = event(&conn, |e| match e {
            Event::PropertyNotify(e) if e.atom == atoms.TIMESTAMP => Some(e.time),
            _ => None,
        })?;
        let mut incoming = Incoming::default();
        let mut receive = |e: Event| -> Result<Option<FileDropEvent>> {
            assert_eq!(incoming.destination(&e, &atoms), Some(target));
            let input = incoming.handle(&conn, &atoms, root, 2.0, &e)?;
            conn.flush()?;
            Ok(input)
        };
        let client_message = |kind| {
            event(&conn, |e| match &e {
                Event::ClientMessage(msg) if msg.type_ == kind && msg.window == target => Some(e),
                _ => None,
            })
        };
        message(
            &peer,
            target,
            target,
            atoms.XdndEnter,
            [src, 5 << 24, atoms.TextUriList, 0, 0],
        )?;
        message(
            &peer,
            target,
            target,
            atoms.XdndPosition,
            [src, 0, 20 << 16 | 22, time, atoms.XdndActionCopy],
        )?;
        peer.flush()?;
        receive(client_message(atoms.XdndEnter)?)?;
        receive(client_message(atoms.XdndPosition)?)?;
        let req = event(&peer, |e| match e {
            Event::SelectionRequest(req) => Some(req),
            _ => None,
        })?;
        assert_eq!(
            (req.requestor, req.selection, req.target, req.property),
            (
                target,
                atoms.XdndSelection,
                atoms.TextUriList,
                atoms.XDND_DATA
            )
        );
        let notify = |prop| -> Result<Event> {
            peer.send_event(
                false,
                target,
                EventMask::NO_EVENT,
                x::SelectionNotifyEvent {
                    response_type: x::SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: target,
                    selection: req.selection,
                    target: req.target,
                    property: prop,
                },
            )?;
            peer.flush()?;
            event(&conn, |e| {
                matches!(e, Event::SelectionNotify(_)).then_some(e)
            })
        };
        assert!(receive(notify(atoms.TIMESTAMP)?)?.is_none());
        let paths =
            FileDragPaths::new((0..512).map(|i| (PathBuf::from(format!("/tmp/path {i}")), false)));
        let bytes = uri_list(&paths).unwrap();
        peer.change_property32(
            x::PropMode::REPLACE,
            target,
            req.property,
            atoms.INCR,
            &[bytes.len() as u32],
        )?;
        assert!(receive(notify(req.property)?)?.is_none());
        for chunk in bytes.chunks(8192).chain(std::iter::once(&[][..])) {
            peer.change_property8(
                x::PropMode::REPLACE,
                target,
                req.property,
                atoms.TextUriList,
                chunk,
            )?;
            peer.flush()?;
            let e = event(&conn, |e| match &e {
                Event::PropertyNotify(p)
                    if p.atom == req.property && p.state == x::Property::NEW_VALUE =>
                {
                    Some(e)
                }
                _ => None,
            })?;
            let input = receive(e)?;
            if chunk.is_empty() {
                let Some(FileDropEvent::Entered {
                    position,
                    paths: received,
                }) = input
                else {
                    anyhow::bail!("no Entered on INCR completion")
                };
                assert_eq!(position, point(px(10.0), px(11.0)));
                assert!(received.0.iter().eq(paths.entries().iter().map(|(p, _)| p)));
            } else {
                assert!(input.is_none());
            }
        }
        let status = event(&peer, |e| match e {
            Event::ClientMessage(m) if m.type_ == atoms.XdndStatus => Some(m.data.as_data32()),
            _ => None,
        })?;
        assert_eq!(status, [target, 3, 0, 0, atoms.XdndActionCopy]);
        message(&peer, target, target, atoms.XdndDrop, [src, 0, time, 0, 0])?;
        peer.flush()?;
        assert!(matches!(
            receive(client_message(atoms.XdndDrop)?)?,
            Some(FileDropEvent::Submit { .. })
        ));
        let finished = event(&peer, |e| match e {
            Event::ClientMessage(m) if m.type_ == atoms.XdndFinished => Some(m.data.as_data32()),
            _ => None,
        })?;
        assert_eq!(finished, [target, 1, atoms.XdndActionCopy, 0, 0]);
        Ok(())
    }
}
