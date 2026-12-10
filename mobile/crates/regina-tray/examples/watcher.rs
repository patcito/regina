//! A bare StatusNotifierWatcher for looking at a tray where the desktop has
//! none (a nested compositor, a CI box): it owns `org.kde.StatusNotifierWatcher`
//! on the session bus, says what registers with it, and keeps running.
//!
//!   dbus-run-session -- cargo run --example watcher
//!   busctl --user call <item> /MenuBar com.canonical.dbusmenu GetLayout iias 0 -1 0
//!   busctl --user call <item> /MenuBar com.canonical.dbusmenu Event isvu <id> clicked i 0 0

use std::sync::{Arc, Mutex};

use zbus::blocking::connection::Builder;

struct Watcher {
    items: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String, #[zbus(header)] header: zbus::message::Header<'_>) {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        let item = if service.starts_with('/') { format!("{sender}{service}") } else { service };
        println!("registered {item} (sender {sender})");
        self.items.lock().unwrap().push(item);
    }
    fn register_status_notifier_host(&self, _service: String) {}
    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().unwrap().clone()
    }
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

fn main() {
    let items = Arc::new(Mutex::new(Vec::new()));
    let _conn = Builder::session()
        .expect("a session bus")
        .name("org.kde.StatusNotifierWatcher")
        .expect("the watcher name")
        .serve_at("/StatusNotifierWatcher", Watcher { items })
        .expect("serve the watcher")
        .build()
        .expect("own the watcher name");
    println!("watching");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
