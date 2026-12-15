//! Minimal clipboard owners that offer text together with the
//! `x-kde-passwordManagerHint` type, as KeePassXC does. Command-line tools
//! cannot offer two types at once, so these speak the protocols directly.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

const HINT: &str = "x-kde-passwordManagerHint";

/// A clipboard owner running on a thread; it gives up the clipboard and
/// disconnects when dropped.
pub struct SecretSource {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SecretSource {
    fn spawn(f: impl FnOnce(Arc<AtomicBool>) + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        Self {
            stop,
            thread: Some(std::thread::spawn(move || f(flag))),
        }
    }

    pub fn x11(display: &str, text: &str, hint: &str) -> Self {
        let (display, text, hint) = (display.to_string(), text.to_string(), hint.to_string());
        Self::spawn(move |stop| x11::serve(&display, &text, &hint, &stop))
    }

    pub fn wayland(socket: PathBuf, text: &str, hint: &str) -> Self {
        let (text, hint) = (text.to_string(), hint.to_string());
        Self::spawn(move |stop| wayland::serve(&socket, &text, &hint, &stop))
    }
}

impl Drop for SecretSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

fn wait_readable(fd: i32, ms: i32) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut pfd, 1, ms) > 0 }
}

/// Names of the globals a Wayland compositor advertises.
pub fn wayland_globals(socket: &PathBuf) -> Vec<String> {
    wayland::globals(socket)
}

mod x11 {
    use super::*;
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::*;
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::{CURRENT_TIME, NONE};

    pub fn serve(display: &str, text: &str, hint: &str, stop: &AtomicBool) {
        let (conn, screen) = x11rb::connect(Some(display)).unwrap();
        let root = conn.setup().roots[screen].root;
        let atom = |name: &str| {
            conn.intern_atom(false, name.as_bytes())
                .unwrap()
                .reply()
                .unwrap()
                .atom
        };
        let (clipboard, targets, utf8, hint_atom) = (
            atom("CLIPBOARD"),
            atom("TARGETS"),
            atom("UTF8_STRING"),
            atom(HINT),
        );
        let win = conn.generate_id().unwrap();
        conn.create_window(
            0,
            win,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &Default::default(),
        )
        .unwrap();
        conn.set_selection_owner(win, clipboard, CURRENT_TIME)
            .unwrap();
        conn.flush().unwrap();

        while !stop.load(Ordering::Relaxed) {
            while let Some(event) = conn.poll_for_event().unwrap() {
                let Event::SelectionRequest(req) = event else {
                    continue;
                };
                let prop = req.property;
                let ok = if req.target == targets {
                    conn.change_property32(
                        PropMode::REPLACE,
                        req.requestor,
                        prop,
                        AtomEnum::ATOM,
                        &[targets, utf8, hint_atom],
                    )
                    .unwrap();
                    true
                } else if req.target == utf8 || req.target == hint_atom {
                    let data = if req.target == utf8 { text } else { hint };
                    conn.change_property8(
                        PropMode::REPLACE,
                        req.requestor,
                        prop,
                        utf8,
                        data.as_bytes(),
                    )
                    .unwrap();
                    true
                } else {
                    false
                };
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property: if ok { prop } else { NONE },
                };
                conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)
                    .unwrap();
                conn.flush().unwrap();
            }
            wait_readable(conn.stream().as_raw_fd(), 20);
        }
        // Dropping the connection destroys the window and frees the selection.
    }
}

mod wayland {
    use super::*;
    use std::io::Write;
    use wayland_client::protocol::{wl_registry, wl_seat::WlSeat};
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1::{self as device, ZwlrDataControlDeviceV1 as Device},
        zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as Manager,
        zwlr_data_control_offer_v1::ZwlrDataControlOfferV1 as Offer,
        zwlr_data_control_source_v1::{self as source, ZwlrDataControlSourceV1 as Source},
    };

    #[derive(Default)]
    struct State {
        globals: Vec<(u32, String, u32)>,
        text: String,
        hint: String,
        cancelled: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(
            s: &mut Self,
            _: &wl_registry::WlRegistry,
            e: wl_registry::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = e
            {
                s.globals.push((name, interface, version));
            }
        }
    }

    impl Dispatch<Device, ()> for State {
        fn event(
            _: &mut Self,
            _: &Device,
            _: device::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
        wayland_client::event_created_child!(State, Device, [device::EVT_DATA_OFFER_OPCODE => (Offer, ())]);
    }

    impl Dispatch<Source, ()> for State {
        fn event(
            s: &mut Self,
            _: &Source,
            e: source::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match e {
                source::Event::Send { mime_type, fd } => {
                    let data = if mime_type == HINT { &s.hint } else { &s.text };
                    let _ = std::fs::File::from(fd).write_all(data.as_bytes());
                }
                source::Event::Cancelled => s.cancelled = true,
                _ => {}
            }
        }
    }

    wayland_client::delegate_noop!(State: ignore WlSeat);
    wayland_client::delegate_noop!(State: ignore Offer);
    wayland_client::delegate_noop!(State: Manager);

    fn connect(
        socket: &PathBuf,
    ) -> (
        Connection,
        wayland_client::EventQueue<State>,
        wl_registry::WlRegistry,
        State,
    ) {
        let conn = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
        let mut queue = conn.new_event_queue();
        let registry = conn.display().get_registry(&queue.handle(), ());
        let mut state = State::default();
        queue.roundtrip(&mut state).unwrap();
        (conn, queue, registry, state)
    }

    pub fn globals(socket: &PathBuf) -> Vec<String> {
        connect(socket).3.globals.into_iter().map(|g| g.1).collect()
    }

    pub fn serve(socket: &PathBuf, text: &str, hint: &str, stop: &AtomicBool) {
        let (_conn, mut queue, registry, mut state) = connect(socket);
        state.text = text.to_string();
        state.hint = hint.to_string();
        let qh = queue.handle();
        let find = |iface: &str| {
            state
                .globals
                .iter()
                .find(|g| g.1 == iface)
                .map(|g| (g.0, g.2))
                .unwrap()
        };
        let seat: WlSeat = registry.bind(find("wl_seat").0, 1, &qh, ());
        let manager: Manager = registry.bind(find("zwlr_data_control_manager_v1").0, 1, &qh, ());
        let device = manager.get_data_device(&seat, &qh, ());
        let source = manager.create_data_source(&qh, ());
        source.offer("text/plain;charset=utf-8".into());
        source.offer(HINT.into());
        device.set_selection(Some(&source));

        while !stop.load(Ordering::Relaxed) && !state.cancelled {
            queue.dispatch_pending(&mut state).unwrap();
            queue.flush().unwrap();
            if let Some(guard) = queue.prepare_read()
                && wait_readable(guard.connection_fd().as_raw_fd(), 20)
            {
                let _ = guard.read();
            }
        }
        // Destroying the source clears the selection if it is still ours.
        source.destroy();
        queue.roundtrip(&mut state).unwrap();
    }
}
