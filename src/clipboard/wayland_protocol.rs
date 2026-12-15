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
    source: Option<Source>,
}

impl Control {
    pub(super) fn new(manager: Manager, seat: &WlSeat, qh: &QueueHandle<State>) -> Self {
        let device = manager.get_data_device(seat, qh, ());
        Self { manager, device, source: None }
    }
}

impl ControlOps for Control {
    fn publish(&mut self, types: &[String], qh: &QueueHandle<State>) {
        let source = self.manager.create_data_source(qh, ());
        for t in types {
            source.offer(t.clone());
        }
        self.device.set_selection(Some(&source));
        if let Some(old) = self.source.replace(source) {
            old.destroy();
        }
    }

    fn clear(&mut self) {
        self.device.set_selection(None);
        if let Some(old) = self.source.take() {
            old.destroy();
        }
    }

    fn owns(&self) -> bool {
        self.source.is_some()
    }

    fn cancelled(&mut self, id: &ObjectId) {
        if self.source.as_ref().is_some_and(|s| &s.id() == id) {
            self.source = None;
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
            device::Event::PrimarySelection { id } => {
                if let Some(o) = id {
                    state.offers.remove(&o.id());
                }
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
        if let offer::Event::Offer { mime_type } = event {
            if let Some((_, types)) = state.offers.get_mut(&offer.id()) {
                types.push(mime_type);
            }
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
        match event {
            source::Event::Send { mime_type, fd } => state.on_send(&mime_type, fd),
            source::Event::Cancelled => {
                // Another client took the selection.
                if let Some(control) = state.control.as_mut() {
                    control.cancelled(&source.id());
                }
                source.destroy();
            }
            _ => {}
        }
    }
}
