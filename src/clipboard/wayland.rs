//! Wayland backend using the data-control protocol.
//!
//! Data control lets a privileged client watch and set the clipboard without
//! a focused surface. Two equivalent versions exist: `ext-data-control-v1`
//! (preferred) and the older `wlr-data-control-unstable-v1`. Their code is
//! identical apart from type names, so `wayland_protocol.rs` is compiled
//! once per protocol with different type aliases.
//!
//! Compositors that implement neither (historically GNOME's Mutter) cannot
//! be watched natively; the X11 backend on XWayland is the fallback there.

use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use wayland_client::backend::{ObjectId, WaylandError};
use wayland_client::protocol::{wl_registry, wl_seat::WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

use super::{
    Backend, Event, OWN_MARKER, Payload, Policy, READ_TIMEOUT, capture, read_pipe, stays_with_owner,
};
use crate::model::Clip;

/// An offer (advertised clipboard content) from either protocol.
trait OfferOps {
    fn receive(&self, mime: &str, fd: BorrowedFd);
}

/// The per-protocol clipboard controller: one data device plus the sources
/// saklasak currently offers as the selection and the primary selection.
trait ControlOps {
    /// Create a new source offering `types` and make it the selection.
    fn publish(&mut self, types: &[String], qh: &QueueHandle<State>);
    /// Create a new source offering `types` and make it the primary
    /// selection. False when the bound protocol version lacks it.
    fn publish_primary(&mut self, types: &[String], qh: &QueueHandle<State>) -> bool;
    /// Withdraw our sources.
    fn clear(&mut self);
    /// Whether one of our sources is the selection or primary selection.
    fn owns(&self) -> bool;
    /// Whether the source with this ID is our current selection source.
    fn is_selection(&self, id: &ObjectId) -> bool;
    /// Whether the source with this ID is our primary selection source.
    fn is_primary(&self, id: &ObjectId) -> bool;
    /// Forget the source with this ID after the compositor cancelled it.
    fn cancelled(&mut self, id: &ObjectId);
}

/// A selection change waiting to be processed after dispatch.
enum Pending {
    Offer(Box<dyn OfferOps>, Vec<String>),
    Cleared,
}

/// Dispatch state shared by both protocols.
#[derive(Default)]
pub(super) struct State {
    seat: Option<WlSeat>,
    ext_manager: Option<(u32, u32)>,
    wlr_manager: Option<(u32, u32)>,
    control: Option<Box<dyn ControlOps>>,
    /// MIME types announced so far for each live offer.
    offers: HashMap<ObjectId, (Box<dyn OfferOps>, Vec<String>)>,
    pending: Option<Pending>,
    /// Content served while we own the selection.
    payload: Option<Payload>,
    /// Content served while we own the primary selection.
    primary_payload: Option<Payload>,
    /// The compositor destroyed the data device.
    finished: bool,
}

impl State {
    /// A device announced a new selection (`None` when cleared).
    fn on_selection(&mut self, id: Option<ObjectId>) {
        self.pending = Some(match id {
            None => Pending::Cleared,
            Some(id) => match self.offers.remove(&id) {
                // Our own source: nothing to capture.
                Some((_, types)) if types.iter().any(|t| t == OWN_MARKER) => return,
                Some((offer, types)) => Pending::Offer(offer, types),
                None => return,
            },
        });
        // Offers never made the selection are stale now.
        self.offers.clear();
    }

    /// A paste target asked for our content in `mime`; write it from a
    /// short-lived thread so a slow reader never blocks the daemon, and with
    /// a deadline so a reader that never reads cannot keep the thread alive.
    fn on_send(&self, mime: &str, fd: OwnedFd, primary: bool) {
        let payload = if primary {
            &self.primary_payload
        } else {
            &self.payload
        };
        let Some(p) = payload else { return };
        if !p.types.iter().any(|t| t == mime) {
            return;
        }
        let data = p.data_for(mime);
        std::thread::spawn(move || {
            let _ = super::write_pipe(fd, &data, super::WRITE_TIMEOUT);
        });
    }
}

mod ext {
    /// Device version that added `set_primary_selection`.
    const PRIMARY_SINCE: u32 = 1;
    use device::ExtDataControlDeviceV1 as Device;
    use manager::ExtDataControlManagerV1 as Manager;
    use offer::ExtDataControlOfferV1 as Offer;
    use source::ExtDataControlSourceV1 as Source;
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1 as device, ext_data_control_manager_v1 as manager,
        ext_data_control_offer_v1 as offer, ext_data_control_source_v1 as source,
    };

    include!("wayland_protocol.rs");
}

mod wlr {
    /// Device version that added `set_primary_selection`.
    const PRIMARY_SINCE: u32 = 2;
    use device::ZwlrDataControlDeviceV1 as Device;
    use manager::ZwlrDataControlManagerV1 as Manager;
    use offer::ZwlrDataControlOfferV1 as Offer;
    use source::ZwlrDataControlSourceV1 as Source;
    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1 as device, zwlr_data_control_manager_v1 as manager,
        zwlr_data_control_offer_v1 as offer, zwlr_data_control_source_v1 as source,
    };

    include!("wayland_protocol.rs");
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                // The first seat is the one clipboard managers follow.
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "ext_data_control_manager_v1" => state.ext_manager = Some((name, version)),
                "zwlr_data_control_manager_v1" => state.wlr_manager = Some((name, version)),
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(State: ignore WlSeat);

/// The Wayland clipboard backend.
pub struct Wayland {
    queue: EventQueue<State>,
    state: State,
    guard: Option<wayland_client::backend::ReadEventsGuard>,
    protocol: &'static str,
    /// The missing primary selection support was already logged.
    warned_no_primary: bool,
    /// The change last reported offered files or rich text, which keep()
    /// leaves with its owner.
    left_to_owner: bool,
}

impl Wayland {
    pub fn connect() -> Result<Self> {
        let conn = Connection::connect_to_env().context("cannot connect to the Wayland display")?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = State::default();
        queue.roundtrip(&mut state)?;

        let seat = state.seat.clone().context("the compositor has no seat")?;
        // SAKLASAK_WAYLAND_PROTOCOL=ext|wlr restricts the choice, for
        // compositors with a broken implementation of one of them.
        match std::env::var("SAKLASAK_WAYLAND_PROTOCOL").as_deref() {
            Ok("ext") => state.wlr_manager = None,
            Ok("wlr") => state.ext_manager = None,
            Ok(other) => bail!("unknown SAKLASAK_WAYLAND_PROTOCOL '{other}' (use ext or wlr)"),
            Err(_) => {}
        }
        let (control, protocol): (Box<dyn ControlOps>, _) =
            if let Some((name, version)) = state.ext_manager {
                let m = registry.bind(name, version.min(1), &qh, ());
                (
                    Box::new(ext::Control::new(m, &seat, &qh)),
                    "wayland, ext-data-control",
                )
            } else if let Some((name, version)) = state.wlr_manager {
                let m = registry.bind(name, version.min(2), &qh, ());
                (
                    Box::new(wlr::Control::new(m, &seat, &qh)),
                    "wayland, wlr-data-control",
                )
            } else {
                bail!("the compositor does not support ext-data-control or wlr-data-control");
            };
        state.control = Some(control);
        // Receive the current selection, sent when the device is created.
        queue.roundtrip(&mut state)?;
        Ok(Self {
            queue,
            state,
            guard: None,
            protocol,
            warned_no_primary: false,
            left_to_owner: false,
        })
    }

    /// Fetch one type of an offer through a pipe, by `deadline`.
    fn read(
        &self,
        offer: &dyn OfferOps,
        mime: &str,
        max: Option<u64>,
        deadline: Instant,
    ) -> Result<Option<Vec<u8>>> {
        let (reader, writer) = std::io::pipe()?;
        offer.receive(mime, writer.as_fd());
        self.queue.flush()?;
        // Close our copy of the write end so EOF arrives when the source is done.
        drop(writer);
        read_pipe(reader, deadline, max)
    }

    /// Take the selection, and the primary one too when `primary` is set.
    fn offer(&mut self, payload: Payload, primary: bool) -> Result<()> {
        let mut types = payload.types.clone();
        types.push(OWN_MARKER.to_string());
        let qh = self.queue.handle();
        let control = self.state.control.as_mut().unwrap();
        control.publish(&types, &qh);
        if primary {
            if control.publish_primary(&types, &qh) {
                self.state.primary_payload = Some(payload.clone());
            } else if !std::mem::replace(&mut self.warned_no_primary, true) {
                log!(
                    "saklasak: the compositor's {} lacks primary selection support; \
                     set-primary has no effect",
                    self.protocol
                );
            }
        }
        self.state.payload = Some(payload);
        self.queue.flush()?;
        Ok(())
    }
}

impl Backend for Wayland {
    fn name(&self) -> &'static str {
        self.protocol
    }

    fn before_poll(&mut self) -> Result<(RawFd, bool)> {
        loop {
            self.queue.dispatch_pending(&mut self.state)?;
            self.queue.flush()?;
            // prepare_read fails while events are queued; dispatch them first.
            if let Some(guard) = self.queue.prepare_read() {
                let fd = guard.connection_fd().as_raw_fd();
                self.guard = Some(guard);
                // keep() may have dispatched a change still to be reported.
                return Ok((fd, self.state.pending.is_some()));
            }
        }
    }

    fn after_poll(&mut self, readable: bool, policy: &Policy) -> Result<Vec<Event>> {
        // Dropping the guard without reading cancels the read.
        if let Some(guard) = self.guard.take()
            && readable
        {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e).context("lost the Wayland connection"),
            }
        }
        self.queue.dispatch_pending(&mut self.state)?;
        if self.state.finished {
            bail!("the compositor removed the data-control device");
        }
        let pending = self.state.pending.take();
        self.left_to_owner =
            matches!(&pending, Some(Pending::Offer(_, types)) if stays_with_owner(types));
        Ok(match pending {
            None => vec![],
            Some(Pending::Cleared) => vec![Event::Emptied],
            Some(Pending::Offer(_, _)) if !policy.capture => vec![],
            Some(Pending::Offer(offer, types)) => {
                // One deadline for the whole capture (a hint, then the
                // content): the daemon answers no command meanwhile.
                let deadline = Instant::now() + READ_TIMEOUT;
                match capture(&types, policy, |mime, max| {
                    self.read(offer.as_ref(), mime, max, deadline)
                }) {
                    Ok(event) => vec![event],
                    Err(e) => {
                        log!("saklasak: cannot read the clipboard: {e:#}");
                        vec![]
                    }
                }
            }
        })
    }

    fn publish(&mut self, clip: &Clip, primary: bool) -> Result<()> {
        self.offer(Payload::new(clip), primary)
    }

    fn keep(&mut self, clip: &Clip) -> Result<()> {
        if self.left_to_owner {
            return Ok(());
        }
        // Prepared before the check: for a large entry this takes long enough
        // for another copy to arrive.
        let payload = Payload::new(clip);
        // Data control cannot make the request conditional, so hear of any
        // newer selection first. One made after this can still be replaced.
        self.queue
            .roundtrip(&mut self.state)
            .context("lost the Wayland connection")?;
        if self.state.pending.is_some() {
            return Ok(());
        }
        self.offer(payload, false)
    }

    fn clear(&mut self) -> Result<()> {
        let control = self.state.control.as_mut().unwrap();
        if control.owns() {
            control.clear();
            self.state.payload = None;
            self.state.primary_payload = None;
            self.queue.flush()?;
        }
        Ok(())
    }
}
