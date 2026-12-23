//! Canonical AppMenu Registrar (`com.canonical.AppMenu.Registrar`) 実装。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use zbus::message::Header;
use zbus::zvariant::OwnedObjectPath;

pub const REGISTRAR_BUS: &str = "com.canonical.AppMenu.Registrar";
pub const REGISTRAR_PATH: &str = "/com/canonical/AppMenu/Registrar";

#[derive(Debug, Default, Clone)]
pub struct RegistrarState {
    pub windows: HashMap<u32, (String, OwnedObjectPath)>,
}

impl RegistrarState {
    pub fn register(&mut self, window_id: u32, sender: String, path: OwnedObjectPath) {
        self.windows.insert(window_id, (sender, path));
    }

    pub fn unregister(&mut self, window_id: u32) {
        self.windows.remove(&window_id);
    }

    pub fn remove_sender(&mut self, sender: &str) {
        self.windows.retain(|_, (owner, _)| owner != sender);
    }

    pub fn get(&self, window_id: u32) -> Option<(String, OwnedObjectPath)> {
        self.windows.get(&window_id).cloned()
    }
}

pub struct AppMenuRegistrar {
    pub state: Arc<Mutex<RegistrarState>>,
    pub shutdown_tx: tokio::sync::mpsc::UnboundedSender<()>,
}

#[zbus::interface(name = "com.canonical.AppMenu.Registrar")]
impl AppMenuRegistrar {
    async fn register_window(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        window_id: u32,
        menu_object_path: OwnedObjectPath,
    ) {
        if let Some(sender) = hdr.sender() {
            self.state
                .lock()
                .unwrap()
                .register(window_id, sender.as_str().to_string(), menu_object_path);
        }
    }

    async fn unregister_window(&self, window_id: u32) {
        self.state.lock().unwrap().unregister(window_id);
    }

    async fn get_menu_for_window(
        &self,
        window_id: u32,
    ) -> zbus::fdo::Result<(String, OwnedObjectPath)> {
        self.state
            .lock()
            .unwrap()
            .get(window_id)
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("window {window_id} not registered")))
    }

    async fn get_menus(&self) -> HashMap<u32, (String, OwnedObjectPath)> {
        self.state.lock().unwrap().windows.clone()
    }

    async fn q(&self) {
        let _ = self.shutdown_tx.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrar_evicts_vanished_sender() {
        let mut reg = RegistrarState::default();
        let p1 = OwnedObjectPath::try_from("/com/canonical/menu/1").unwrap();
        let p2 = OwnedObjectPath::try_from("/com/canonical/menu/2").unwrap();
        reg.register(100, ":1.42".into(), p1.clone());
        reg.register(200, ":1.99".into(), p2);
        assert_eq!(reg.get(100).unwrap().0, ":1.42");
        reg.remove_sender(":1.42");
        assert!(reg.get(100).is_none());
        assert!(reg.get(200).is_some());
    }
}
