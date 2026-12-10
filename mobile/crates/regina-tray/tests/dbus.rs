//! The tray on a real session bus, against a StatusNotifierWatcher of the
//! test's own: the item registers, its properties and its dbusmenu answer the
//! way a panel reads them, and a menu choice or a click comes back as an
//! action. Needs a session bus (`dbus-run-session -- cargo test`); without
//! one the tests say so and pass nothing they did not check.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regina_tray::{Action, State, Tray, Waiting};
use zbus::blocking::{connection::Builder, Connection};
use zbus::zvariant::{OwnedValue, Value};

struct Watcher {
    items: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String, #[zbus(header)] header: zbus::message::Header<'_>) {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        // A path registers as sender + path, a bus name as itself.
        let item = if service.starts_with('/') { format!("{sender}{service}") } else { service };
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

fn session_bus() -> Option<Connection> {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS")?;
    Connection::session().ok()
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let t = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// An SNI icon pixmap: width, height, ARGB32 bytes.
type Pixmap = (i32, i32, Vec<u8>);

fn layout(conn: &Connection, service: &str) -> Vec<(i32, String, bool)> {
    let reply = conn
        .call_method(Some(service), "/MenuBar", Some("com.canonical.dbusmenu"), "GetLayout", &(0i32, -1i32, Vec::<String>::new()))
        .expect("GetLayout");
    let (_rev, root): (u32, Layout) = reply.body().deserialize().expect("layout");
    root.2
        .into_iter()
        .map(|child| {
            let (id, props, _): Layout = child.try_into().expect("child");
            let label = props.get("label").and_then(|v| <String>::try_from(v.clone()).ok()).unwrap_or_default();
            let kind = props.get("type").and_then(|v| <String>::try_from(v.clone()).ok()).unwrap_or_default();
            let enabled = props.get("enabled").and_then(|v| bool::try_from(v.clone()).ok()).unwrap_or(true);
            (id, if kind == "separator" { "-".into() } else { label }, enabled)
        })
        .collect()
}

fn property<T: TryFrom<OwnedValue>>(conn: &Connection, service: &str, name: &str) -> T
where
    T::Error: std::fmt::Debug,
{
    let reply = conn
        .call_method(Some(service), "/StatusNotifierItem", Some("org.freedesktop.DBus.Properties"), "Get", &("org.kde.StatusNotifierItem", name))
        .unwrap_or_else(|e| panic!("Get {name}: {e}"));
    let v: OwnedValue = reply.body().deserialize::<Value>().unwrap().try_into().unwrap();
    T::try_from(v).unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

#[test]
fn the_item_registers_answers_its_menu_and_hands_choices_back() {
    let Some(_probe) = session_bus() else {
        eprintln!("skipped: no session bus (run under dbus-run-session)");
        return;
    };
    let items = Arc::new(Mutex::new(Vec::new()));
    let _watcher = Builder::session()
        .unwrap()
        .name("org.kde.StatusNotifierWatcher")
        .unwrap()
        .serve_at("/StatusNotifierWatcher", Watcher { items: items.clone() })
        .unwrap()
        .build()
        .expect("own the watcher name");
    let client = Connection::session().unwrap();

    let tray = Tray::start();
    assert!(tray.running(), "the tray started: {:?}", tray.problem);
    let registered = until("the item registers with the watcher", || items.lock().unwrap().first().cloned());
    // The item is a bus name or a name plus path; its owner is what the panel talks to.
    let service = registered.split('/').next().unwrap().to_string();

    assert_eq!(property::<String>(&client, &service, "Id"), "regina");
    assert_eq!(property::<String>(&client, &service, "Title"), "Regina");
    assert_eq!(property::<String>(&client, &service, "Status"), "Active");
    let pixmaps: Vec<Pixmap> = property(&client, &service, "IconPixmap");
    assert_eq!(pixmaps.len(), 4, "the logo at four sizes");
    assert!(pixmaps.iter().all(|(w, h, d)| d.len() == (w * h * 4) as usize));

    // The menu a panel draws.
    let labels: Vec<String> = layout(&client, &service).into_iter().map(|(_, l, _)| l).collect();
    assert_eq!(labels, ["New Session", "-", "Settings", "Quit Regina"]);

    // Choosing Quit in the menu comes back as an action.
    let click = |id: i32| {
        client
            .call_method(Some(service.as_str()), "/MenuBar", Some("com.canonical.dbusmenu"), "Event", &(id, "clicked", Value::from(0i32), 0u32))
            .expect("Event");
    };
    let id_of = |label: &str| layout(&client, &service).into_iter().find(|(_, l, _)| l == label).unwrap_or_else(|| panic!("no {label}")).0;
    click(id_of("Quit Regina"));
    let (seq, action) = until("the Quit choice", || tray.peek());
    assert_eq!(action, Action::Quit);
    tray.ack(seq);
    assert_eq!(tray.peek(), None);

    // A click on the icon shows the window.
    client.call_method(Some(service.as_str()), "/StatusNotifierItem", Some("org.kde.StatusNotifierItem"), "Activate", &(0i32, 0i32)).expect("Activate");
    let (seq, action) = until("the Activate click", || tray.peek());
    assert_eq!(action, Action::Show);
    tray.ack(seq);

    // Sessions waiting: the attention status, the badge icon, the tooltip and the list in the menu.
    tray.set(State { attention: 2, waiting: vec![Waiting { key: "h~a".into(), title: "build agent".into() }, Waiting { key: "h~b".into(), title: "review agent".into() }] });
    until("the status turns to NeedsAttention", || (property::<String>(&client, &service, "Status") == "NeedsAttention").then_some(()));
    let attention: Vec<Pixmap> = property(&client, &service, "AttentionIconPixmap");
    assert_eq!(attention.len(), 4);
    let (_, plain_dot) = (&pixmaps[3].2, &attention[3].2);
    assert_ne!(&pixmaps[3].2, plain_dot, "the attention icon is the logo with its dot");
    let tip: (String, Vec<Pixmap>, String, String) = property(&client, &service, "ToolTip");
    assert_eq!((tip.2.as_str(), tip.3.as_str()), ("Regina", "2 sessions are waiting for you"));
    let waiting = until("the menu lists the waiting sessions", || {
        let l: Vec<String> = layout(&client, &service).into_iter().map(|(_, l, _)| l).collect();
        l.contains(&"build agent".to_string()).then_some(l)
    });
    assert_eq!(waiting, ["New Session", "-", "Waiting for you (2)", "build agent", "review agent", "-", "Settings", "Quit Regina"]);
    assert!(!layout(&client, &service).into_iter().find(|(_, l, _)| l == "Waiting for you (2)").unwrap().2, "the heading is not a choice");
    click(id_of("review agent"));
    let (seq, action) = until("the entry", || tray.peek());
    assert_eq!(action, Action::Open("h~b".into()));
    tray.ack(seq);

    // Stopping takes the item away.
    drop(tray);
    until("the item leaves the bus", || client.call_method(Some(service.as_str()), "/StatusNotifierItem", Some("org.freedesktop.DBus.Peer"), "Ping", &()).is_err().then_some(()));
}

#[test]
fn without_a_watcher_the_tray_still_starts_and_does_nothing_wrong() {
    let Some(_probe) = session_bus() else {
        eprintln!("skipped: no session bus (run under dbus-run-session)");
        return;
    };
    // This bus has no StatusNotifierWatcher (the other test's bus is its own run): the tray may be running with
    // no panel to show it, or inert. Either way setting state and asking for choices is safe.
    let tray = Tray::start();
    tray.set(State { attention: 1, waiting: vec![] });
    assert_eq!(tray.peek(), None);
    tray.ack(10);
}
