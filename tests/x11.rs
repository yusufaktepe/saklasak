//! X11 integration tests on a private Xvfb server, driven with xclip.

mod common;

use common::display::Xvfb;

fn display() -> Option<Xvfb> {
    common::have_tools(&["Xvfb", "xclip"]).then(Xvfb::start)
}

scenario_tests!(display());
