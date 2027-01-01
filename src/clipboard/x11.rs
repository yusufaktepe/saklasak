//! X11 backend.
//!
//! Changes of the CLIPBOARD owner arrive as XFixes events, so the daemon
//! sleeps until something happens; nothing is polled on a timer. Content is
//! fetched with `ConvertSelection`, and served by answering
//! `SelectionRequest` events. Transfers larger than one request use the INCR
//! protocol in both directions.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent,
    Timestamp, Window, WindowClass,
};
use x11rb::protocol::{ErrorKind, Event as XEvent};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

use super::{Backend, Event, Payload, Policy, READ_TIMEOUT, capture};
use crate::model::Clip;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        TIMESTAMP,
        INCR,
        TEXT,
        UTF8_STRING,
        ATOM,
        INTEGER,
        // Property that receives converted selections on our window.
        SAKLASAK_DATA,
        // Property touched to obtain a server timestamp.
        SAKLASAK_TIME,
    }
}

/// Outgoing INCR transfers are dropped if the requestor stalls this long.
const INCR_TIMEOUT: Duration = Duration::from_secs(30);

/// An outgoing INCR transfer to one requestor property.
struct IncrSend {
    requestor: Window,
    property: Atom,
    target: Atom,
    data: Arc<[u8]>,
    offset: usize,
    last_activity: Instant,
}

/// What saklasak serves while it owns a selection.
struct Owned {
    payload: Payload,
    /// Atoms of the payload's types, parallel to `payload.types`.
    targets: Vec<Atom>,
    time: Timestamp,
}

/// The X11 clipboard backend.
pub struct X11 {
    conn: RustConnection,
    window: Window,
    /// The root window, parent of each capture's requestor window.
    root: Window,
    atoms: Atoms,
    /// Content of the CLIPBOARD selection while saklasak owns it.
    clipboard: Option<Owned>,
    /// Content of the PRIMARY selection while saklasak owns it.
    primary: Option<Owned>,
    incr: Vec<IncrSend>,
    /// Events received while waiting for a specific reply, handled later.
    deferred: VecDeque<XEvent>,
    /// Check the current owner on the next dispatch (set at startup).
    check_owner: bool,
    /// Server time of the clipboard change last reported.
    changed_at: Timestamp,
    /// That change offered files or rich text, which keep() leaves with its
    /// owner.
    left_to_owner: bool,
    /// Largest property chunk sent in one request.
    chunk: usize,
    atom_cache: HashMap<String, Atom>,
    name_cache: HashMap<Atom, String>,
}

impl X11 {
    pub fn connect() -> Result<Self> {
        Self::connect_to(None)
    }

    /// Connect to `display`, or to `DISPLAY` when it is `None`.
    fn connect_to(display: Option<&str>) -> Result<Self> {
        let (conn, screen) = x11rb::connect(display).context("cannot connect to the X display")?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        let window = conn.generate_id()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        conn.xfixes_query_version(5, 0)?
            .reply()
            .context("the X server lacks XFixes")?;
        conn.xfixes_select_selection_input(
            window,
            atoms.CLIPBOARD,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )?;
        conn.flush()?;
        // Leave room for the request header.
        let chunk = (conn.maximum_request_bytes() - 64).min(256 * 1024);
        Ok(Self {
            conn,
            window,
            atoms,
            root,
            clipboard: None,
            primary: None,
            incr: Vec::new(),
            deferred: VecDeque::new(),
            check_owner: true,
            changed_at: CURRENT_TIME,
            left_to_owner: false,
            chunk,
            atom_cache: HashMap::new(),
            name_cache: HashMap::new(),
        })
    }

    fn atom(&mut self, name: &str) -> Result<Atom> {
        if let Some(&a) = self.atom_cache.get(name) {
            return Ok(a);
        }
        let a = self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom;
        self.atom_cache.insert(name.to_string(), a);
        Ok(a)
    }

    fn atom_name(&mut self, atom: Atom) -> Result<String> {
        if let Some(n) = self.name_cache.get(&atom) {
            return Ok(n.clone());
        }
        let name =
            String::from_utf8_lossy(&self.conn.get_atom_name(atom)?.reply()?.name).into_owned();
        self.name_cache.insert(atom, name.clone());
        Ok(name)
    }

    /// Wait for an event matching `want`, handling or deferring the others.
    fn wait_for(&mut self, deadline: Instant, want: impl Fn(&XEvent) -> bool) -> Result<XEvent> {
        loop {
            while let Some(ev) = self.conn.poll_for_event()? {
                if want(&ev) {
                    return Ok(ev);
                }
                match ev {
                    // Keep serving paste requests while we wait.
                    XEvent::SelectionRequest(req) => self.serve(&req)?,
                    XEvent::PropertyNotify(ref p) if p.window != self.window => {
                        self.continue_incr(p)?
                    }
                    other => self.deferred.push_back(other),
                }
            }
            self.conn.flush()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("timed out waiting for the X server or the clipboard owner");
            }
            super::wait_readable(self.conn.stream().as_raw_fd(), left)?;
        }
    }

    /// A current server timestamp, obtained by touching a property.
    fn server_time(&mut self) -> Result<Timestamp> {
        let (win, prop) = (self.window, self.atoms.SAKLASAK_TIME);
        self.conn
            .change_property8(PropMode::APPEND, win, prop, AtomEnum::STRING, &[])?;
        self.conn.flush()?;
        let ev = self.wait_for(
            Instant::now() + READ_TIMEOUT,
            |e| matches!(e, XEvent::PropertyNotify(p) if p.window == win && p.atom == prop),
        )?;
        match ev {
            XEvent::PropertyNotify(p) => Ok(p.time),
            _ => unreachable!(),
        }
    }

    /// Convert the clipboard to `target` into a property of window `win`
    /// and return the bytes, following INCR transfers; fail if they are not
    /// all in by `deadline`, however steadily the owner sends them.
    /// `Ok(None)` when larger than `max`.
    fn convert(
        &mut self,
        win: Window,
        target: Atom,
        time: Timestamp,
        max: Option<u64>,
        deadline: Instant,
    ) -> Result<Option<Vec<u8>>> {
        let prop = self.atoms.SAKLASAK_DATA;
        self.conn.delete_property(win, prop)?;
        self.conn
            .convert_selection(win, self.atoms.CLIPBOARD, target, prop, time)?;
        self.conn.flush()?;
        let ev = self.wait_for(
            deadline,
            |e| matches!(e, XEvent::SelectionNotify(n) if n.requestor == win),
        )?;
        let XEvent::SelectionNotify(notify) = ev else {
            unreachable!()
        };
        if notify.property == NONE {
            return Ok(Some(Vec::new())); // The owner refused this target.
        }
        let too_big = |n: usize| max.is_some_and(|m| n as u64 > m);
        let reply = self
            .conn
            .get_property(true, win, prop, AtomEnum::ANY, 0, u32::MAX / 4)?
            .reply()?;
        if reply.type_ != self.atoms.INCR {
            return Ok((!too_big(reply.value.len())).then_some(reply.value));
        }
        // INCR: deleting the property (done by get_property above) asks for
        // the first chunk; each new value is one chunk; empty means done.
        let mut data = Vec::new();
        loop {
            self.wait_for(deadline, |e| {
                matches!(e, XEvent::PropertyNotify(p)
                    if p.window == win && p.atom == prop && p.state == Property::NEW_VALUE)
            })?;
            let part = self
                .conn
                .get_property(true, win, prop, AtomEnum::ANY, 0, u32::MAX / 4)?
                .reply()?;
            if part.value.is_empty() {
                return Ok(Some(data));
            }
            data.extend_from_slice(&part.value);
            if too_big(data.len()) {
                return Ok(None);
            }
        }
    }

    /// Read the content another client just put on the clipboard, within
    /// READ_TIMEOUT for the whole capture, as on Wayland: the daemon answers
    /// no commands meanwhile.
    ///
    /// Replies go to a window made for this capture and destroyed after it.
    /// X11 replies carry no request ID, so a late reply to a capture that
    /// already gave up could otherwise be taken for the next one, and its
    /// data stored in place of the new copy. Sent to a destroyed window, it
    /// fails at the sender instead.
    fn capture(&mut self, time: Timestamp, policy: &Policy) -> Result<Event> {
        let deadline = Instant::now() + READ_TIMEOUT;
        let win = self.conn.generate_id()?;
        self.conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        let result = self.capture_into(win, time, policy, deadline);
        self.conn.destroy_window(win)?;
        result
    }

    fn capture_into(
        &mut self,
        win: Window,
        time: Timestamp,
        policy: &Policy,
        deadline: Instant,
    ) -> Result<Event> {
        let targets = self
            .convert(win, self.atoms.TARGETS, time, Some(64 * 1024), deadline)?
            .unwrap_or_default();
        let mut types = Vec::new();
        for chunk in targets.as_chunks::<4>().0 {
            types.push(self.atom_name(u32::from_ne_bytes(*chunk))?);
        }
        self.left_to_owner = super::stays_with_owner(&types);
        capture(&types, policy, |name, max| {
            let atom = self.atom(name)?;
            self.convert(win, atom, time, max, deadline)
        })
    }

    /// What we serve for `selection`, if we own it.
    fn owned(&self, selection: Atom) -> Option<&Owned> {
        if selection == self.atoms.CLIPBOARD {
            self.clipboard.as_ref()
        } else if selection == Atom::from(AtomEnum::PRIMARY) {
            self.primary.as_ref()
        } else {
            None
        }
    }

    /// What to serve for `clip`, owned since `time`.
    fn offer(&mut self, clip: &Clip, time: Timestamp) -> Result<Owned> {
        let payload = Payload::new(clip);
        let mut targets = Vec::with_capacity(payload.types.len());
        for t in &payload.types {
            targets.push(self.atom(t)?);
        }
        Ok(Owned {
            payload,
            targets,
            time,
        })
    }

    /// Become the owner of `selection` and check that it worked.
    fn take(&mut self, selection: Atom, time: Timestamp) -> Result<()> {
        self.conn
            .set_selection_owner(self.window, selection, time)?;
        let owner = self.conn.get_selection_owner(selection)?.reply()?.owner;
        if owner != self.window {
            bail!(
                "could not take ownership of the {}",
                self.atom_name(selection)?
            );
        }
        Ok(())
    }

    /// Answer a paste request for a selection we own.
    fn serve(&mut self, req: &SelectionRequestEvent) -> Result<()> {
        // Obsolete clients pass no property; use the target name then.
        let property = if req.property == NONE {
            req.target
        } else {
            req.property
        };
        let mut answered = false;
        if let Some(owned) = self.owned(req.selection) {
            if req.target == self.atoms.TARGETS {
                let mut list = owned.targets.clone();
                list.extend([self.atoms.TARGETS, self.atoms.TIMESTAMP]);
                self.conn.change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    self.atoms.ATOM,
                    &list,
                )?;
                answered = true;
            } else if req.target == self.atoms.TIMESTAMP {
                self.conn.change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    self.atoms.INTEGER,
                    &[owned.time],
                )?;
                answered = true;
            } else if let Some(i) = owned.targets.iter().position(|&t| t == req.target) {
                let data = owned.payload.data_for(&owned.payload.types[i]);
                // TEXT asks the owner to pick an encoding; we answer UTF-8.
                let ty = if req.target == self.atoms.TEXT {
                    self.atoms.UTF8_STRING
                } else {
                    req.target
                };
                if data.len() > self.chunk {
                    // Property changes drive the transfer; the window's
                    // destruction (its client closing or crashing midway)
                    // ends it, so its copy of the content is not kept.
                    self.conn.change_window_attributes(
                        req.requestor,
                        &ChangeWindowAttributesAux::new()
                            .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
                    )?;
                    let len = data.len().min(u32::MAX as usize) as u32;
                    self.conn.change_property32(
                        PropMode::REPLACE,
                        req.requestor,
                        property,
                        self.atoms.INCR,
                        &[len],
                    )?;
                    self.incr.push(IncrSend {
                        requestor: req.requestor,
                        property,
                        target: ty,
                        data,
                        offset: 0,
                        last_activity: Instant::now(),
                    });
                } else {
                    self.conn.change_property8(
                        PropMode::REPLACE,
                        req.requestor,
                        property,
                        ty,
                        &data,
                    )?;
                }
                answered = true;
            }
        }
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property: if answered { property } else { NONE },
        };
        self.conn
            .send_event(false, req.requestor, EventMask::NO_EVENT, notify)?;
        Ok(())
    }

    /// Send the next INCR chunk after the requestor deleted the last one.
    fn continue_incr(&mut self, p: &x11rb::protocol::xproto::PropertyNotifyEvent) -> Result<()> {
        self.incr
            .retain(|t| t.last_activity.elapsed() < INCR_TIMEOUT);
        if p.state != Property::DELETE {
            return Ok(());
        }
        let Some(i) = self
            .incr
            .iter()
            .position(|t| t.requestor == p.window && t.property == p.atom)
        else {
            return Ok(());
        };
        let t = &mut self.incr[i];
        let end = (t.offset + self.chunk).min(t.data.len());
        // The final, empty chunk marks the end of the transfer.
        self.conn.change_property8(
            PropMode::REPLACE,
            t.requestor,
            t.property,
            t.target,
            &t.data[t.offset..end],
        )?;
        if t.offset == end {
            let t = self.incr.remove(i);
            // Stop watching the requestor's properties, unless another
            // transfer to the same window is still running.
            if !self.incr.iter().any(|o| o.requestor == t.requestor) {
                self.conn.change_window_attributes(
                    t.requestor,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                )?;
            }
        } else {
            t.offset = end;
            t.last_activity = Instant::now();
        }
        Ok(())
    }

    fn handle(&mut self, ev: XEvent, policy: &Policy, out: &mut Vec<Event>) -> Result<()> {
        match ev {
            XEvent::XfixesSelectionNotify(n) if n.selection == self.atoms.CLIPBOARD => {
                if n.owner == self.window {
                    // Our own publish.
                } else if n.owner == NONE {
                    self.changed_at = n.selection_timestamp;
                    self.left_to_owner = false;
                    out.push(Event::Emptied);
                } else if policy.capture {
                    self.changed_at = n.selection_timestamp;
                    match self.capture(n.selection_timestamp, policy) {
                        Ok(event) => out.push(event),
                        Err(e) => log!("saklasak: cannot read the clipboard: {e:#}"),
                    }
                }
            }
            XEvent::SelectionRequest(req) => self.serve(&req)?,
            XEvent::SelectionClear(c) => {
                // It may be from before we took the selection again, as when
                // a command publishes before this event is read. Only the
                // server knows who owns it now.
                let owner = self.conn.get_selection_owner(c.selection)?.reply()?.owner;
                if owner != self.window {
                    if c.selection == self.atoms.CLIPBOARD {
                        self.clipboard = None;
                    } else if c.selection == Atom::from(AtomEnum::PRIMARY) {
                        self.primary = None;
                    }
                }
            }
            XEvent::PropertyNotify(p) if p.window != self.window => self.continue_incr(&p)?,
            XEvent::DestroyNotify(d) => self.incr.retain(|t| t.requestor != d.window),
            // The requestor was gone before the transfer could start.
            XEvent::Error(e) if e.error_kind == ErrorKind::Window => {
                self.incr.retain(|t| t.requestor != e.bad_value)
            }
            _ => {}
        }
        Ok(())
    }
}

impl Backend for X11 {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn before_poll(&mut self) -> Result<(RawFd, bool)> {
        self.conn.flush()?;
        // Waiting for a reply also reads events, which poll() cannot see.
        while let Some(ev) = self
            .conn
            .poll_for_event()
            .context("lost the X connection")?
        {
            self.deferred.push_back(ev);
        }
        Ok((self.conn.stream().as_raw_fd(), !self.deferred.is_empty()))
    }

    fn after_poll(&mut self, _readable: bool, policy: &Policy) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        if std::mem::take(&mut self.check_owner) {
            // Taken before looking: any later copy is newer than this.
            self.changed_at = self.server_time()?;
            let owner = self
                .conn
                .get_selection_owner(self.atoms.CLIPBOARD)?
                .reply()?
                .owner;
            if owner == NONE {
                self.left_to_owner = false;
                out.push(Event::Emptied);
            } else if owner != self.window && policy.capture {
                match self.capture(CURRENT_TIME, policy) {
                    Ok(event) => out.push(event),
                    Err(e) => log!("saklasak: cannot read the clipboard: {e:#}"),
                }
            }
        }
        // Drain what is buffered, as poll() only reports new socket data, but
        // stop at a change: keep() answers the last one reported. The rest
        // waits in `deferred`, so before_poll() does not sleep on it.
        while out.is_empty() {
            let ev = match self.deferred.pop_front() {
                Some(ev) => ev,
                None => match self
                    .conn
                    .poll_for_event()
                    .context("lost the X connection")?
                {
                    Some(ev) => ev,
                    None => break,
                },
            };
            self.handle(ev, policy, &mut out)?;
        }
        self.conn.flush()?;
        Ok(out)
    }

    fn publish(&mut self, clip: &Clip, primary: bool) -> Result<()> {
        let time = self.server_time()?;
        let owned = self.offer(clip, time)?;
        self.take(self.atoms.CLIPBOARD, time)?;
        if primary {
            // The clipboard is what matters; a lost primary only gets logged.
            match self.take(AtomEnum::PRIMARY.into(), time) {
                Ok(()) => {
                    self.primary = Some(Owned {
                        payload: owned.payload.clone(),
                        targets: owned.targets.clone(),
                        time,
                    })
                }
                Err(e) => log!("saklasak: {e:#}"),
            }
        }
        self.clipboard = Some(owned);
        Ok(())
    }

    fn keep(&mut self, clip: &Clip) -> Result<()> {
        if self.left_to_owner {
            return Ok(());
        }
        let owned = self.offer(clip, self.changed_at)?;
        let selection = self.atoms.CLIPBOARD;
        // Dated as the copy being kept: if the clipboard has changed since,
        // the server ignores this without an error, so check who owns it.
        self.conn
            .set_selection_owner(self.window, selection, owned.time)?;
        if self.conn.get_selection_owner(selection)?.reply()?.owner == self.window {
            self.clipboard = Some(owned);
        }
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        let held = [
            (self.clipboard.take(), self.atoms.CLIPBOARD),
            (self.primary.take(), AtomEnum::PRIMARY.into()),
        ];
        let mut sent = false;
        for (owned, selection) in held {
            // With the time we took it at, the server ignores the request if
            // another client has taken the selection since, even before its
            // SelectionClear reached us: a fresh time would clear that
            // client's newer content.
            if let Some(owned) = owned {
                self.conn.set_selection_owner(NONE, selection, owned.time)?;
                sent = true;
            }
        }
        if sent {
            self.conn.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    /// A private Xvfb server, stopped on drop; `None` without Xvfb installed.
    struct Xvfb(Child, String);

    impl Xvfb {
        fn start() -> Option<Self> {
            // Xvfb picks a free display itself and prints its number once
            // ready for clients, so tests running in parallel never share one.
            let mut child = match Command::new("Xvfb")
                .args(["-displayfd", "1", "-nolisten", "tcp", "-noreset"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                Err(e) => panic!("cannot run Xvfb: {e}"),
            };
            let n = {
                // Read on a thread of its own, so an Xvfb stuck before it is ready
                // fails the test instead of hanging it.
                let stdout = child.stdout.take().unwrap();
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let mut n = String::new();
                    let _ =
                        std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut n);
                    let _ = tx.send(n);
                });
                match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                    Ok(n) if !n.trim().is_empty() => n.trim().to_string(),
                    // Stopped however it failed: output ended is not always exited.
                    result => {
                        let _ = child.kill();
                        let _ = child.wait();
                        match result {
                            Ok(_) => panic!("Xvfb did not start"),
                            Err(_) => panic!("Xvfb did not start within 10 seconds"),
                        }
                    }
                }
            };
            let display = format!(":{n}");
            Some(Self(child, display))
        }
    }

    impl Drop for Xvfb {
        /// Stop Xvfb with SIGTERM: killed, it leaves its socket and lock file.
        /// One that does not end within 2 seconds is killed anyway, so a stuck
        /// server fails no test by hanging it.
        fn drop(&mut self) {
            // SAFETY: kill has no memory-safety preconditions.
            unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while matches!(self.0.try_wait(), Ok(None)) {
                if std::time::Instant::now() > deadline {
                    let _ = self.0.kill();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let _ = self.0.wait();
        }
    }

    /// A client that closes in the middle of a large paste, or before it
    /// starts, ends its transfer, which no longer holds the content.
    #[test]
    fn a_paste_abandoned_midway_is_dropped() {
        let Some(x) = Xvfb::start() else { return };
        let mut ours = X11::connect_to(Some(&x.1)).unwrap();
        let policy = Policy {
            capture: false,
            images: true,
            max_size: None,
        };
        ours.publish(&Clip::Text("x".repeat(4 << 20)), false)
            .unwrap();
        let until = |ours: &mut X11, done: fn(&X11) -> bool, what: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done(ours) {
                assert!(Instant::now() < deadline, "{what}");
                ours.after_poll(true, &policy).unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        for closes_first in [false, true] {
            // Another client asks for the content.
            let (other, screen) = x11rb::connect(Some(&x.1)).unwrap();
            let window = other.generate_id().unwrap();
            other
                .create_window(
                    x11rb::COPY_DEPTH_FROM_PARENT,
                    window,
                    other.setup().roots[screen].root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    x11rb::COPY_FROM_PARENT,
                    &CreateWindowAux::new(),
                )
                .unwrap();
            let utf8 = ours.atoms.UTF8_STRING;
            other
                .convert_selection(window, ours.atoms.CLIPBOARD, utf8, utf8, CURRENT_TIME)
                .unwrap();
            other.sync().unwrap();
            if closes_first {
                // Gone before we answer.
                drop(other);
                until(&mut ours, |o| !o.incr.is_empty(), "the paste never started");
            } else {
                // Gone once the transfer runs.
                until(&mut ours, |o| !o.incr.is_empty(), "the paste never started");
                ours.conn.sync().unwrap();
                drop(other);
            }
            until(
                &mut ours,
                |o| o.incr.is_empty(),
                "the abandoned paste was kept",
            );
        }
    }

    /// An owner sending its content slowly, chunk after chunk, gets one
    /// deadline for all of it: the daemon answers no command meanwhile.
    #[test]
    fn a_slow_transfer_in_gives_up_at_one_deadline() {
        let Some(x) = Xvfb::start() else { return };
        let mut ours = X11::connect_to(Some(&x.1)).unwrap();

        // The owner: INCR, then a 1000-byte chunk a second, ten in all.
        let (ready, owner_ready) = std::sync::mpsc::channel();
        let display = x.1.clone();
        std::thread::spawn(move || -> Result<()> {
            let (conn, screen) = x11rb::connect(Some(&display))?;
            let atom = |name: &str| -> Result<Atom> {
                Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
            };
            let (clipboard, incr) = (atom("CLIPBOARD")?, atom("INCR")?);
            let window = conn.generate_id()?;
            conn.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                conn.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )?;
            conn.set_selection_owner(window, clipboard, CURRENT_TIME)?;
            conn.sync()?;
            ready.send(()).unwrap();
            let mut sent = 0;
            loop {
                match conn.wait_for_event()? {
                    XEvent::SelectionRequest(req) => {
                        conn.change_window_attributes(
                            req.requestor,
                            &ChangeWindowAttributesAux::new()
                                .event_mask(EventMask::PROPERTY_CHANGE),
                        )?;
                        conn.change_property32(
                            PropMode::REPLACE,
                            req.requestor,
                            req.property,
                            incr,
                            &[10_000],
                        )?;
                        let notify = SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: req.time,
                            requestor: req.requestor,
                            selection: req.selection,
                            target: req.target,
                            property: req.property,
                        };
                        conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)?;
                        conn.flush()?;
                    }
                    XEvent::PropertyNotify(p) if p.state == Property::DELETE && sent <= 10 => {
                        std::thread::sleep(Duration::from_secs(1));
                        let chunk = if sent < 10 {
                            vec![b'x'; 1000]
                        } else {
                            Vec::new()
                        };
                        conn.change_property8(
                            PropMode::REPLACE,
                            p.window,
                            p.atom,
                            AtomEnum::STRING,
                            &chunk,
                        )?;
                        conn.flush()?;
                        sent += 1;
                    }
                    _ => {}
                }
            }
        });
        owner_ready.recv().unwrap();

        let started = Instant::now();
        let (win, utf8) = (ours.window, ours.atoms.UTF8_STRING);
        let read = ours.convert(win, utf8, CURRENT_TIME, None, Instant::now() + READ_TIMEOUT);
        let took = started.elapsed();
        assert!(read.is_err(), "the slow transfer was read in full");
        assert!(
            took < READ_TIMEOUT + Duration::from_millis(500),
            "gave up after {took:?}"
        );
    }

    /// A fake clipboard owner on its own connection. Once `go` fires, it
    /// takes the clipboard, says so on `ready`, and answers TARGETS with
    /// UTF8_STRING and UTF8_STRING with `text`; its first answer comes
    /// `delays.0` late, the others `delays.1`.
    fn fake_owner(
        display: String,
        text: &'static str,
        delays: (Duration, Duration),
        go: std::sync::mpsc::Receiver<()>,
        ready: std::sync::mpsc::Sender<()>,
    ) {
        std::thread::spawn(move || -> Result<()> {
            let (conn, screen) = x11rb::connect(Some(&display))?;
            let atom = |name: &str| -> Result<Atom> {
                Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
            };
            let (clipboard, targets) = (atom("CLIPBOARD")?, atom("TARGETS")?);
            let utf8 = atom("UTF8_STRING")?;
            let window = conn.generate_id()?;
            conn.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                conn.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )?;
            go.recv()?;
            conn.set_selection_owner(window, clipboard, CURRENT_TIME)?;
            conn.sync()?;
            ready.send(())?;
            let mut delay = delays.0;
            loop {
                let XEvent::SelectionRequest(req) = conn.wait_for_event()? else {
                    continue;
                };
                std::thread::sleep(std::mem::replace(&mut delay, delays.1));
                // To a window gone meanwhile, these fail here, harmlessly.
                if req.target == targets {
                    let list = [utf8];
                    conn.change_property32(
                        PropMode::REPLACE,
                        req.requestor,
                        req.property,
                        AtomEnum::ATOM,
                        &list,
                    )?;
                } else {
                    conn.change_property8(
                        PropMode::REPLACE,
                        req.requestor,
                        req.property,
                        utf8,
                        text.as_bytes(),
                    )?;
                }
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property: req.property,
                };
                conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)?;
                conn.flush()?;
            }
        });
    }

    /// The late answer of an owner whose capture gave up must not be taken
    /// for an answer of the next owner's capture.
    #[test]
    fn a_late_answer_does_not_reach_the_next_capture() {
        let Some(x) = Xvfb::start() else { return };
        let mut ours = X11::connect_to(Some(&x.1)).unwrap();
        let policy = Policy {
            capture: true,
            images: true,
            max_size: None,
        };
        let owner = |text, delays| {
            let (go, go_rx) = std::sync::mpsc::channel();
            let (ready_tx, ready) = std::sync::mpsc::channel();
            fake_owner(x.1.clone(), text, delays, go_rx, ready_tx);
            (go, ready)
        };
        // A answers after its capture gives up, while B's capture waits. B
        // then pauses between answers, so each stays readable a while: a
        // capture taking one for another reads the wrong one every time.
        let late = READ_TIMEOUT + Duration::from_secs(1);
        let (go_a, ready_a) = owner("from A", (late, Duration::ZERO));
        let pause = Duration::from_millis(300);
        let (go_b, ready_b) = owner("from B", (Duration::from_secs(2), pause));

        go_a.send(()).unwrap();
        ready_a.recv().unwrap();
        assert!(
            ours.capture(CURRENT_TIME, &policy).is_err(),
            "A answered in time"
        );
        go_b.send(()).unwrap();
        ready_b.recv().unwrap();
        let got = ours.capture(CURRENT_TIME, &policy).unwrap();
        assert!(
            matches!(&got, Event::Copied(Clip::Text(t)) if t == "from B"),
            "captured {got:?} instead of B's text"
        );
    }

    /// Clearing must leave alone a selection another client took after us,
    /// even while its SelectionClear has yet to reach us.
    #[test]
    fn clear_spares_a_selection_taken_since() {
        let Some(x) = Xvfb::start() else { return };
        let mut ours = X11::connect_to(Some(&x.1)).unwrap();
        ours.publish(&Clip::Text("ours".into()), true).unwrap();

        // Another client takes both selections, later in server time.
        let (other, screen) = x11rb::connect(Some(&x.1)).unwrap();
        let window = other.generate_id().unwrap();
        other
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                other.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let selections = [ours.atoms.CLIPBOARD, AtomEnum::PRIMARY.into()];
        for selection in selections {
            other
                .set_selection_owner(window, selection, CURRENT_TIME)
                .unwrap();
        }
        other.sync().unwrap();

        // Without reading our events first, as when a request to clear
        // arrives in the same wakeup.
        ours.clear().unwrap();
        ours.conn.sync().unwrap();
        for selection in selections {
            let owner = other
                .get_selection_owner(selection)
                .unwrap()
                .reply()
                .unwrap();
            assert_eq!(
                owner.owner, window,
                "clear took the selection from its new owner"
            );
        }
    }

    /// A SelectionClear from before we took the selection again must not
    /// drop what we serve; one from after it must.
    #[test]
    fn a_stale_selection_clear_keeps_what_was_published_since() {
        let Some(x) = Xvfb::start() else { return };
        let mut ours = X11::connect_to(Some(&x.1)).unwrap();
        let policy = Policy {
            capture: false,
            images: true,
            max_size: None,
        };
        ours.publish(&Clip::Text("first".into()), true).unwrap();

        let (other, screen) = x11rb::connect(Some(&x.1)).unwrap();
        let window = other.generate_id().unwrap();
        other
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                other.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .unwrap();
        let selections = [ours.atoms.CLIPBOARD, AtomEnum::PRIMARY.into()];
        let take = || {
            std::thread::sleep(Duration::from_millis(20));
            for selection in selections {
                other
                    .set_selection_owner(window, selection, CURRENT_TIME)
                    .unwrap();
            }
            other.sync().unwrap();
        };

        // Published again before the SelectionClear events are read.
        take();
        std::thread::sleep(Duration::from_millis(20));
        ours.publish(&Clip::Text("selected".into()), true).unwrap();
        ours.conn.sync().unwrap();
        ours.after_poll(true, &policy).unwrap();
        assert!(ours.clipboard.is_some(), "stopped serving the clipboard");
        assert!(ours.primary.is_some(), "stopped serving the primary");

        take();
        ours.conn.sync().unwrap();
        ours.after_poll(true, &policy).unwrap();
        assert!(ours.clipboard.is_none() && ours.primary.is_none());
    }

    /// A paste request read while waiting for a reply leaves nothing on the
    /// socket, so the daemon must be told not to sleep.
    #[test]
    fn a_paste_request_already_read_is_not_slept_on() {
        let Some(x) = Xvfb::start() else { return };
        let mut ours = X11::connect_to(Some(&x.1)).unwrap();
        let policy = Policy {
            capture: false,
            images: true,
            max_size: None,
        };
        ours.publish(&Clip::Text("text".into()), false).unwrap();
        ours.after_poll(true, &policy).unwrap();

        let (other, screen) = x11rb::connect(Some(&x.1)).unwrap();
        let window = other.generate_id().unwrap();
        other
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                other.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .unwrap();
        let text = ours.atoms.UTF8_STRING;
        other
            .convert_selection(window, ours.atoms.CLIPBOARD, text, text, CURRENT_TIME)
            .unwrap();
        other.sync().unwrap();
        // Any round trip now reads the request along with the reply.
        ours.conn.sync().unwrap();

        let (_, pending) = ours.before_poll().unwrap();
        assert!(pending, "would sleep on a paste request");
        ours.after_poll(false, &policy).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !matches!(
            other.poll_for_event().unwrap(),
            Some(XEvent::SelectionNotify(_))
        ) {
            assert!(Instant::now() < deadline, "the paste was not answered");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (_, pending) = ours.before_poll().unwrap();
        assert!(!pending, "would not sleep with nothing left to do");
    }
}
