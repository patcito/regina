//! Regina's system tray on Linux: a freedesktop StatusNotifierItem with its
//! dbusmenu, served from the app's own process.
//!
//! The icon is the Regina logo, and while sessions wait for the person it is
//! the attention variant (a dot on the logo, the item's `NeedsAttention`
//! status, its tooltip saying how many wait). The menu is New Session, the
//! sessions that are waiting (one entry each), Settings and Quit; Show and
//! Hide are not in it, because Exact's Linux host can neither hide nor raise
//! its window (see `exact-issue-tray-window-control.md`), and a menu entry
//! that cannot work is worse than none. A choice, or a click on the icon, is
//! an [`Action`] the app takes from
//! [`Tray::peek`] and settles with [`Tray::ack`]: the tray never reaches into
//! the app, and a window the host cannot raise stays the host's business.
//!
//! Without a session bus, or a desktop that has no StatusNotifierWatcher (GNOME
//! without its extension), [`Tray::start`] returns a tray that does nothing:
//! the app is exactly as it was.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Category, Icon, Status, ToolTip};

/// A session waiting for the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// The app's key for the terminal (`host~terminal`).
    pub key: String,
    /// What the menu calls it.
    pub title: String,
}

/// What the tray shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// How many sessions are waiting (the badge).
    pub attention: u32,
    /// The first few of them, for the menu.
    pub waiting: Vec<Waiting>,
}

/// What the person chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// A click on the icon: ask for the window (best effort, see above).
    Show,
    /// New Session.
    NewSession,
    /// Settings.
    Settings,
    /// A waiting session's entry: its key.
    Open(String),
    /// Quit Regina.
    Quit,
}

impl Action {
    /// The action as a name and an argument, for the view's data (`show`, `new`, `settings`, `open`, `quit`).
    pub fn parts(&self) -> (&'static str, &str) {
        match self {
            Action::Show => ("show", ""),
            Action::NewSession => ("new", ""),
            Action::Settings => ("settings", ""),
            Action::Open(k) => ("open", k),
            Action::Quit => ("quit", ""),
        }
    }
}

/// The most waiting sessions the menu lists.
pub const MAX_LISTED: usize = 6;

type Queue = Arc<Mutex<VecDeque<(u64, Action)>>>;

/// The item the tray service serves.
struct Model {
    state: State,
    queue: Queue,
    icons: Arc<Icons>,
}

/// Numbers choices for the life of the process, not of one tray: the view remembers the last number it acted
/// on, and a tray turned off and on again must not start from 1 below it.
static SEQ: AtomicU64 = AtomicU64::new(0);

struct Icons {
    plain: Vec<Icon>,
    attention: Vec<Icon>,
}

impl Model {
    fn push(&self, action: Action) {
        let seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        self.queue.lock().unwrap().push_back((seq, action));
    }
}

impl ksni::Tray for Model {
    fn id(&self) -> String {
        "regina".into()
    }
    fn title(&self) -> String {
        "Regina".into()
    }
    fn category(&self) -> Category {
        Category::ApplicationStatus
    }
    fn status(&self) -> Status {
        if self.state.attention > 0 { Status::NeedsAttention } else { Status::Active }
    }
    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons.plain.clone()
    }
    fn attention_icon_pixmap(&self) -> Vec<Icon> {
        self.icons.attention.clone()
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: "Regina".into(), description: tooltip(self.state.attention), icon_name: String::new(), icon_pixmap: Vec::new() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.push(Action::Show);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        menu(&self.state)
    }
}

/// The tooltip's second line.
pub fn tooltip(attention: u32) -> String {
    match attention {
        0 => String::new(),
        1 => "1 session is waiting for you".into(),
        n => format!("{n} sessions are waiting for you"),
    }
}

fn item(label: impl Into<String>, action: Action) -> MenuItem<Model> {
    StandardItem { label: label.into(), activate: Box::new(move |m: &mut Model| m.push(action.clone())), ..Default::default() }.into()
}

/// The menu for a state: New Session, the waiting sessions, Settings, Quit.
fn menu(state: &State) -> Vec<MenuItem<Model>> {
    let mut items = vec![item("New Session", Action::NewSession)];
    if !state.waiting.is_empty() {
        items.push(MenuItem::Separator);
        let head = match state.attention {
            1 => "Waiting for you".to_string(),
            n => format!("Waiting for you ({n})"),
        };
        items.push(StandardItem { label: head, enabled: false, ..Default::default() }.into());
        for w in state.waiting.iter().take(MAX_LISTED) {
            items.push(item(w.title.clone(), Action::Open(w.key.clone())));
        }
    }
    items.push(MenuItem::Separator);
    items.push(item("Settings", Action::Settings));
    items.push(item("Quit Regina", Action::Quit));
    items
}

/// The labels a menu shows, in order (`-` for a separator): what the tests and the probe compare.
pub fn menu_labels(state: &State) -> Vec<String> {
    menu(state)
        .iter()
        .map(|m| match m {
            MenuItem::Standard(s) => s.label.clone(),
            MenuItem::Separator => "-".into(),
            _ => "?".into(),
        })
        .collect()
}

static LOGOS: [&[u8]; 4] = [
    include_bytes!("../assets/tray-22.png"),
    include_bytes!("../assets/tray-32.png"),
    include_bytes!("../assets/tray-48.png"),
    include_bytes!("../assets/tray-64.png"),
];

/// A decoded PNG as RGBA8 with its size.
fn decode(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.bit_depth != png::BitDepth::Eight || info.color_type != png::ColorType::Rgba {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some((info.width, info.height, buf))
}

/// The logo as StatusNotifierItem pixmaps (ARGB32, network byte order), at each size, with the attention dot or without it.
fn icons() -> Icons {
    let mut plain = Vec::new();
    let mut attention = Vec::new();
    for bytes in LOGOS {
        let Some((w, h, rgba)) = decode(bytes) else { continue };
        plain.push(argb(w, h, &rgba));
        let mut dotted = rgba;
        dot(w, h, &mut dotted);
        attention.push(argb(w, h, &dotted));
    }
    Icons { plain, attention }
}

fn argb(width: u32, height: u32, rgba: &[u8]) -> Icon {
    let data = rgba.chunks(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
    Icon { width: width as i32, height: height as i32, data }
}

/// A red dot with a light rim in the top right corner (the attention mark), anti-aliased.
fn dot(w: u32, h: u32, rgba: &mut [u8]) {
    let r = w as f32 * 0.24;
    let (cx, cy) = (w as f32 - r - 0.5, r + 0.5);
    for y in 0..h {
        for x in 0..w {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let rim = r + (w as f32 * 0.06).max(1.0);
            let (color, cover) = if d <= r - 0.5 {
                ([235u8, 64, 52], 1.0)
            } else if d <= r + 0.5 {
                ([235, 64, 52], (r + 0.5 - d).clamp(0.0, 1.0))
            } else if d <= rim {
                ([255, 255, 255], 1.0)
            } else {
                continue;
            };
            let i = ((y * w + x) * 4) as usize;
            for c in 0..3 {
                rgba[i + c] = (rgba[i + c] as f32 * (1.0 - cover) + color[c] as f32 * cover) as u8;
            }
            rgba[i + 3] = rgba[i + 3].max((255.0 * cover) as u8);
        }
    }
}

/// The running tray (or nothing, when there is no tray to put an icon in).
pub struct Tray {
    handle: Option<Handle<Model>>,
    queue: Queue,
    /// Why there is no icon, when there is not.
    pub problem: Option<String>,
}

impl Tray {
    /// Puts the icon in the tray. Never fails: on a desktop with no tray the
    /// result is inert and says why in [`Tray::problem`].
    pub fn start() -> Tray {
        let queue: Queue = Arc::default();
        let model = Model { state: State::default(), queue: queue.clone(), icons: Arc::new(icons()) };
        match model.spawn() {
            Ok(handle) => Tray { handle: Some(handle), queue, problem: None },
            Err(e) => Tray { handle: None, queue, problem: Some(e.to_string()) },
        }
    }

    /// Whether an icon is being served.
    pub fn running(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_closed())
    }

    /// Shows `state` (the badge, the tooltip, the menu's waiting list).
    pub fn set(&self, state: State) {
        if let Some(h) = &self.handle {
            let _ = h.update(move |m: &mut Model| m.state = state);
        }
    }

    /// The oldest choice not yet settled, with its number.
    pub fn peek(&self) -> Option<(u64, Action)> {
        self.queue.lock().unwrap().front().cloned()
    }

    /// Settles every choice up to and including number `seq`.
    pub fn ack(&self, seq: u64) {
        let mut q = self.queue.lock().unwrap();
        while q.front().is_some_and(|(n, _)| *n <= seq) {
            q.pop_front();
        }
    }

    /// Takes the icon out of the tray.
    pub fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.shutdown();
        }
        self.queue.lock().unwrap().clear();
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(n: usize) -> State {
        State { attention: n as u32, waiting: (0..n).map(|i| Waiting { key: format!("h~t{i}"), title: format!("agent {i}") }).collect() }
    }

    #[test]
    fn the_menu_is_new_settings_quit_and_lists_the_waiting_sessions() {
        assert_eq!(menu_labels(&State::default()), ["New Session", "-", "Settings", "Quit Regina"]);
        assert_eq!(menu_labels(&waiting(2)), ["New Session", "-", "Waiting for you (2)", "agent 0", "agent 1", "-", "Settings", "Quit Regina"]);
        assert_eq!(menu_labels(&waiting(1))[2], "Waiting for you");
        let many = menu_labels(&waiting(20));
        assert_eq!(many.iter().filter(|l| l.starts_with("agent")).count(), MAX_LISTED, "the list is cut");
        assert_eq!(many[2], "Waiting for you (20)", "the count is the whole");
    }

    #[test]
    fn tooltips_count_the_waiting() {
        assert_eq!(tooltip(0), "");
        assert_eq!(tooltip(1), "1 session is waiting for you");
        assert_eq!(tooltip(3), "3 sessions are waiting for you");
    }

    #[test]
    fn the_icons_are_the_logo_with_and_without_the_dot() {
        let i = icons();
        assert_eq!(i.plain.len(), 4);
        assert_eq!(i.attention.len(), 4);
        for (p, a) in i.plain.iter().zip(&i.attention) {
            assert_eq!(p.data.len(), (p.width * p.height * 4) as usize);
            assert_eq!((p.width, p.height), (a.width, a.height));
            assert_ne!(p.data, a.data, "the dot is drawn");
            assert!(p.data.chunks(4).any(|px| px[0] == 255), "an opaque pixel: ARGB, alpha first");
        }
        // The corner holds a red dot: opaque, red channel high, blue low.
        let a = i.attention.last().unwrap();
        let (x, y) = (a.width as usize - (a.width as f32 * 0.24) as usize - 1, (a.width as f32 * 0.24) as usize + 1);
        let px = &a.data[(y * a.width as usize + x) * 4..][..4];
        assert_eq!(px, [255, 235, 64, 52]);
    }

    #[test]
    fn choices_queue_in_order_and_are_settled_by_number() {
        let model = Model { state: State::default(), queue: Arc::default(), icons: Arc::new(icons()) };
        model.push(Action::Show);
        model.push(Action::Open("h~t1".into()));
        model.push(Action::Quit);
        let tray = Tray { handle: None, queue: model.queue.clone(), problem: None };
        // Numbers are process-wide (other tests push too): relative to the first.
        let (first, action) = tray.peek().unwrap();
        assert_eq!(action, Action::Show);
        assert_eq!(tray.peek(), Some((first, Action::Show)), "peeking settles nothing");
        tray.ack(first + 1);
        assert_eq!(tray.peek(), Some((first + 2, Action::Quit)));
        tray.ack(first + 2);
        assert_eq!(tray.peek(), None);
        // A second tray goes on counting where the first stopped.
        let again = Model { state: State::default(), queue: Arc::default(), icons: Arc::new(icons()) };
        again.push(Action::Quit);
        assert!(again.queue.lock().unwrap().front().unwrap().0 > first + 2);
        assert_eq!(Action::Open("k".into()).parts(), ("open", "k"));
    }
}
