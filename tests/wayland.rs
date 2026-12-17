//! Wayland integration tests on a headless sway, driven with wl-clipboard.
//! Every scenario runs once per data-control protocol.

mod common;

use common::display::{Display, Sway};

/// Sway with saklasak restricted to one protocol.
pub struct WithProtocol {
    sway: Sway,
    protocol: &'static str,
}

impl Display for WithProtocol {
    fn vars(&self) -> Vec<(String, String)> {
        let mut vars = self.sway.vars();
        vars.push(("SAKLASAK_WAYLAND_PROTOCOL".into(), self.protocol.into()));
        vars
    }
    fn copy(&self, env: &common::Env, data: &[u8], mime: &str) -> common::display::Source {
        self.sway.copy(env, data, mime)
    }
    fn paste(&self, env: &common::Env, mime: &str) -> Option<Vec<u8>> {
        self.sway.paste(env, mime)
    }
    fn paste_primary(&self, env: &common::Env) -> Option<String> {
        self.sway.paste_primary(env)
    }
    fn types(&self, env: &common::Env) -> Vec<String> {
        self.sway.types(env)
    }
    fn offer_secret(&self, text: &str, hint: &str) -> common::secret::SecretSource {
        self.sway.offer_secret(text, hint)
    }
}

fn display(protocol: &'static str, global: &str) -> Option<WithProtocol> {
    if !common::have_tools(&["sway", "wl-copy", "wl-paste"]) {
        return None;
    }
    let sway = Sway::start();
    if !sway.has_global(global) {
        // Older compositors (e.g. sway before 1.11) lack ext-data-control.
        eprintln!("skipping: the compositor does not offer {global}");
        return None;
    }
    Some(WithProtocol { sway, protocol })
}

mod ext {
    use super::*;
    scenario_tests!(display("ext", "ext_data_control_manager_v1"));
}

mod wlr {
    use super::*;
    scenario_tests!(display("wlr", "zwlr_data_control_manager_v1"));
}
