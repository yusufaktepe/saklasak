// Protocol-specific half of the Wayland backend, included into the `ext` and
// `wlr` modules of wayland.rs. `Manager`, `Device`, `Offer` and `Source` and
// the `device`, `offer` and `source` modules are aliased by the includer.

use std::os::fd::BorrowedFd;

use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use super::{ControlOps, OfferOps, State};

/// Offers are destroyed when dropped.
struct OwnedOffer(Offer);

impl OfferOps for OwnedOffer {
    fn receive(&self, mime: &str, fd: BorrowedFd) {
        self.0.receive(mime.to_string(), fd);
    }
}

impl Drop for OwnedOffer {
    fn drop(&mut self) {
        self.0.destroy();
    }
}

pub(super) struct Control {
    manager: Manager,
    device: Device,
    /// Our source for the selection, while it is the selection.
    source: Option<Source>,
    /// Our source for the primary selection, while it is that.
    primary: Option<Source>,
}

impl Control {
    pub(super) fn new(manager: Manager, seat: &WlSeat, qh: &QueueHandle<State>) -> Self {
        let device = manager.get_data_device(seat, qh, ());
        Self { manager, device, source: None, primary: None }
    }

    fn new_source(&self, types: &[String], qh: &QueueHandle<State>) -> Source {
        let source = self.manager.create_data_source(qh, ());
        for t in types {
            source.offer(t.clone());
        }
        source
    }
}

impl ControlOps for Control {
    fn publish(&mut self, types: &[String], qh: &QueueHandle<State>) {
        // A source can be set only once, so each selection gets its own.
        let source = self.new_source(types, qh);
        self.device.set_selection(Some(&source));
        if let Some(old) = self.source.replace(source) {
            old.destroy();
        }
    }

    fn publish_primary(&mut self, types: &[String], qh: &QueueHandle<State>) -> bool {
        if self.device.version() < PRIMARY_SINCE {
            return false;
        }
        let source = self.new_source(types, qh);
        self.device.set_primary_selection(Some(&source));
        if let Some(old) = self.primary.replace(source) {
            old.destroy();
        }
        true
    }

    fn clear(&mut self) {
        if let Some(old) = self.source.take() {
            self.device.set_selection(None);
            old.destroy();
        }
        if let Some(old) = self.primary.take() {
            self.device.set_primary_selection(None);
            old.destroy();
        }
    }

    fn owns(&self) -> bool {
        self.source.is_some() || self.primary.is_some()
    }

    fn is_selection(&self, id: &ObjectId) -> bool {
        self.source.as_ref().is_some_and(|s| &s.id() == id)
    }

    fn is_primary(&self, id: &ObjectId) -> bool {
        self.primary.as_ref().is_some_and(|s| &s.id() == id)
    }

    fn cancelled(&mut self, id: &ObjectId) {
        if self.is_selection(id) {
            self.source = None;
        }
        if self.is_primary(id) {
            self.primary = None;
        }
    }
}

wayland_client::delegate_noop!(State: Manager);

impl Dispatch<Device, ()> for State {
    fn event(
        state: &mut Self,
        _: &Device,
        event: device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            device::Event::DataOffer { id } => {
                state.offers.insert(id.id(), (Box::new(OwnedOffer(id)), Vec::new()));
            }
            device::Event::Selection { id } => state.on_selection(id.map(|o| o.id())),
            // The primary selection is not tracked; drop its offer.
            device::Event::PrimarySelection { id: Some(o) } => {
                state.offers.remove(&o.id());
            }
            device::Event::Finished => state.finished = true,
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, Device, [
        device::EVT_DATA_OFFER_OPCODE => (Offer, ()),
    ]);
}

impl Dispatch<Offer, ()> for State {
    fn event(
        state: &mut Self,
        offer: &Offer,
        event: offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let offer::Event::Offer { mime_type } = event
            && let Some((_, types)) = state.offers.get_mut(&offer.id())
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<Source, ()> for State {
    fn event(
        state: &mut Self,
        source: &Source,
        event: source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = source.id();
        let primary = state.control.as_ref().is_some_and(|c| c.is_primary(&id));
        match event {
            source::Event::Send { mime_type, fd } => state.on_send(&mime_type, fd, primary),
            source::Event::Cancelled => {
                // Another client took the selection (or primary selection).
                // Its content goes too, unless this is a source we already
                // replaced: pastes in progress keep their own reference.
                let selection = state.control.as_ref().is_some_and(|c| c.is_selection(&id));
                if let Some(control) = state.control.as_mut() {
                    control.cancelled(&id);
                }
                if selection {
                    state.payload = None;
                }
                if primary {
                    state.primary_payload = None;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}
