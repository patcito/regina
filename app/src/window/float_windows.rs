//! Floating windows over the shown tab (`crate::floating`): drawn over the
//! tiled panes (which stay in sight around them), moved by their title bar,
//! resized from their corner, raised by a click, minimized to a strip along
//! the bottom of the tab. Their commands: `pane.float`, `pane.dock`,
//! `pane.move` and `float.*`.
use super::*;
use crate::floating::{Floating, Rect};

/// A floating window being moved (by its title bar) or resized (by its corner).
pub(super) struct Grab {
    float: String,
    resize: bool,
    down: Point<Pixels>,
    start: Rect,
    moved: bool,
}

/// The title bar of a floating window, px at zoom 1.
const BAR: f32 = 24.;
/// The strip of minimized windows along the bottom of the tab.
const STRIP: f32 = 26.;

/// The key the tab area's bounds are kept under, beside the layout's node ids.
const AREA: &str = "\u{0}floating-area";

impl AppWindow {
    /// `pane.float`, `pane.dock`, `pane.move` and `float.*`. Ok(Some): the reply.
    pub(super) fn float_command(&mut self, name: &str, a: &Value, cx: &mut Context<Self>) -> Result<Option<Value>, String> {
        let float = Self::arg(a, "float").or_else(|| Self::arg(a, "pane"));
        match name {
            "pane.float" => {
                let pane = Self::owned(a, "pane").or_else(|| self.model.focused_pane()).ok_or("no pane to float")?;
                let rect = match a.get("rect") {
                    None | Some(Value::Null) => None,
                    Some(r) => Some(rect_arg(r)?),
                };
                let id = self.model.float_pane(&pane, rect)?;
                self.focused_pane = None;
                return Ok(Some(json!({ "float": id, "pane": pane })));
            }
            "pane.dock" => {
                let id = Self::owned(a, "pane").or_else(|| Self::owned(a, "float")).or_else(|| self.model.focused_pane()).ok_or("no pane to dock")?;
                self.model.dock(&id)?;
                self.focused_pane = None;
            }
            "pane.move" => {
                let pane = Self::owned(a, "pane").or_else(|| self.model.focused_pane()).ok_or("no pane to move")?;
                let target = Self::arg(a, "target").ok_or("pane.move needs target")?;
                let edge = match Self::arg(a, "edge") {
                    Some("left") => crate::layout::Edge::Left,
                    Some("right") => crate::layout::Edge::Right,
                    Some("top") => crate::layout::Edge::Top,
                    Some("bottom") => crate::layout::Edge::Bottom,
                    other => return Err(format!("pane.move edge is \"left\", \"right\", \"top\" or \"bottom\", not {other:?}")),
                };
                if self.model.tab_of(&pane).map(|t| &t.id) != self.model.tab_of(target).map(|t| &t.id) {
                    return Err(format!("pane.move target {target:?} isn't a pane of {pane:?}'s tab"));
                }
                if !self.model.move_pane(&pane, target, Some(edge)) {
                    return Err(format!("can't move {pane:?} beside {target:?} (a tab keeps one tiled pane)"));
                }
                self.focused_pane = None;
            }
            "float.close" => {
                let id = self.model.float_target(float, false)?;
                let closable = self.model.tab_of(&id).and_then(|t| t.float_of(&id)).is_some_and(|f| f.root.panes().iter().all(|n| n.closable()));
                if !closable {
                    return Err(format!("{id:?} holds a pane that can't be closed"));
                }
                let addrs = self.model.close_float(&id)?;
                self.close_terminals(addrs, cx);
                self.focused_pane = None;
            }
            "float.minimize" | "float.hide" => {
                let id = self.model.float_target(float, false)?;
                let hide = name == "float.hide";
                self.model.update_float(&id, |f| if hide { f.hidden = true } else { f.minimized = true })?;
                self.focused_pane = None;
            }
            "float.restore" | "float.show" | "float.raise" => {
                let id = self.model.float_target(float, name != "float.raise")?;
                self.model.update_float(&id, |f| {
                    f.minimized = false;
                    f.hidden = false;
                })?;
                // Back with the keyboard on the pane it last had.
                let tab = self.model.tab_of(&id).unwrap();
                let f = tab.float_of(&id).unwrap();
                let pane = std::iter::once(&tab.focused).flatten().chain(tab.before.iter().rev()).find(|p| f.root.find(p).is_some_and(Node::is_pane)).cloned()
                    .or_else(|| f.root.panes().first().map(|n| n.id.clone()));
                if let Some(p) = pane {
                    self.model.focus_pane(&p);
                }
                self.focused_pane = None;
            }
            "float.move" => {
                let id = self.model.float_target(float, false)?;
                let rect = rect_arg(a.get("rect").ok_or("float.move needs rect: [x, y, width, height]")?)?;
                self.model.update_float(&id, |f| f.rect = rect)?;
            }
            _ => return Err(format!("{name} isn't a float command")),
        }
        Ok(None)
    }

    /// The tiled panes with the shown tab's floating windows over them, and
    /// the strip of minimized ones along the bottom.
    pub(super) fn render_tab_with_floats(&self, tab: &Tab, tiled: AnyElement, focused: &HashSet<String>, rendered_dividers: &mut HashSet<(String, usize)>, cx: &mut Context<Self>) -> AnyElement {
        if tab.floats.is_empty() {
            return tiled;
        }
        let bounds = self.bounds.clone();
        let area = canvas(move |b, _, _| { bounds.borrow_mut().insert(AREA.into(), b); }, |_, _, _, _| {}).absolute().size_full();
        let top = tab.floats.iter().rev().find(|f| f.shown()).map(|f| f.id.clone());
        let windows: Vec<AnyElement> = tab.floats.iter().filter(|f| f.shown())
            .map(|f| self.render_float_window(tab, f, top.as_deref() == Some(f.id.as_str()), focused, rendered_dividers, cx))
            .collect();
        let minimized: Vec<(String, String)> = tab.floats.iter().filter(|f| f.minimized && !f.hidden).map(|f| (f.id.clone(), self.floating_title(tab, f, cx))).collect();
        let strip = (!minimized.is_empty()).then(|| {
            div().absolute().bottom(settings::z(6.)).left(settings::z(8.)).right(settings::z(8.)).h(settings::z(STRIP))
                .flex().flex_row().justify_center().gap(settings::z(6.))
                .children(minimized.into_iter().map(|(id, title)| {
                    div().id(SharedString::from(format!("float-min-{id}")))
                        .h_full().max_w(settings::z(220.)).px(settings::z(10.)).flex().items_center().gap(settings::z(6.))
                        .rounded(settings::z(6.)).border_1().border_color(c("border")).bg(c("surface").opacity(0.92)).shadow_md()
                        .text_size(settings::z(12.)).text_color(c("dim")).occlude()
                        .hover(|s| s.bg(c("hover")).text_color(c("foreground")))
                        .cursor(CursorStyle::PointingHand)
                        .on_click(cx.listener(move |this, _, window, cx| this.run("float.restore", json!({ "float": id }), window, cx)))
                        .child(div().truncate().child(title))
                }))
        });
        div().relative().size_full().child(area).child(tiled).children(windows).children(strip).into_any_element()
    }

    /// What a window's bar says: the name of the pane in it that had the keyboard last.
    fn floating_title(&self, tab: &Tab, f: &Floating, cx: &App) -> String {
        let pane = std::iter::once(&tab.focused).flatten().chain(tab.before.iter().rev()).find_map(|p| f.root.find(p))
            .or_else(|| f.root.panes().first().copied());
        let Some(n) = pane else { return String::new() };
        if let Some(t) = &n.title {
            return t.clone();
        }
        match n.content() {
            Some(Content::Mod { name, .. }) => name.clone(),
            _ => self.terms.get(&n.id).map(|t| t.view.read(cx).title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| "shell".into()),
        }
    }

    fn render_float_window(&self, tab: &Tab, f: &Floating, top: bool, focused: &HashSet<String>, rendered_dividers: &mut HashSet<(String, usize)>, cx: &mut Context<Self>) -> AnyElement {
        let [x, y, w, h] = f.rect.map(|v| v as f32);
        let frame = self.chrome.visible_blocks().into_iter().find_map(|n| match n.content() {
            Some(Content::Context { pane: Some(frame), .. }) if frame.lone || f.root.panes().len() > 1 => Some(frame),
            _ => None,
        });
        let button = |key: &str, icon: &'static [u8], command: &'static str, about: &'static str| {
            let id = f.id.clone();
            div().id(SharedString::from(format!("float-{key}-{}", f.id))).p(settings::z(3.)).rounded(settings::z(4.))
                .text_color(c("dim")).hover(|s| s.bg(c("hover")).text_color(c("foreground")))
                .tooltip(move |_, cx| cx.new(|_| Tip(about.into())).into())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.run(command, json!({ "float": id }), window, cx);
                }))
                .child(svg().data(icon).size(settings::z(13.)).text_color(c("dim")))
        };
        let (grab, resize) = (f.id.clone(), f.id.clone());
        let title = self.floating_title(tab, f, cx);
        let bar = div().id(SharedString::from(format!("float-bar-{}", f.id)))
            .flex_none().h(settings::z(BAR)).w_full().flex().items_center().pl(settings::z(10.)).pr(settings::z(4.)).gap(settings::z(2.))
            .bg(c(if top { "raised" } else { "surface" })).border_b_1().border_color(c("border"))
            .text_size(settings::z(12.)).text_color(c(if top { "foreground" } else { "dim" }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                this.grab_float_window(&grab, false, ev.position, window, cx);
                cx.stop_propagation();
            }))
            .child(div().flex_1().min_w_0().truncate().child(title))
            .child(button("min", include_bytes!("../../defaults/mods/pane/minimize.svg"), "float.minimize", "Minimize"))
            .child(button("dock", include_bytes!("../../defaults/mods/pane/dock.svg"), "pane.dock", "Back to the tiles"))
            .child(button("close", include_bytes!("../../defaults/mods/pane/close.svg"), "float.close", "Close"));
        let body = div().flex_1().min_h_0().flex().relative().child(self.render_node(tab.float_shown(f), focused, frame, rendered_dividers, cx));
        let corner = div().id(SharedString::from(format!("float-size-{}", f.id)))
            .absolute().right_0().bottom_0().size(settings::z(14.)).cursor(CursorStyle::ResizeUpLeftDownRight)
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                this.grab_float_window(&resize, true, ev.position, window, cx);
                cx.stop_propagation();
            }));
        let raise = f.id.clone();
        let (bounds, key) = (self.bounds.clone(), window_key(&f.id));
        let recorded = canvas(move |b, _, _| { bounds.borrow_mut().insert(key, b); }, |_, _, _, _| {}).absolute().size_full();
        div().id(SharedString::from(format!("float-{}", f.id)))
            .absolute().left(relative(x)).top(relative(y)).w(relative(w)).h(relative(h))
            .flex().flex_col().overflow_hidden().rounded(settings::z(8.))
            .border_1().border_color(c(if top { "accent" } else { "border" })).bg(c("background")).shadow_lg()
            .occlude()
            .on_any_mouse_down(cx.listener(move |this, _, window, cx| {
                let on_top = this.model.active_tab().and_then(|t| t.floats.iter().rev().find(|f| f.shown())).is_some_and(|f| f.id == raise);
                if !on_top {
                    this.run("float.raise", json!({ "float": raise }), window, cx);
                }
            }))
            .child(recorded).child(bar).child(body).child(corner)
            .into_any_element()
    }

    /// The shown tab's visible blocks under the pointer's reach, front first: the
    /// shown windows' (top first), then the tiled ones a window doesn't cover.
    pub(super) fn blocks_under<'a>(&self, tab: &'a Tab, at: Point<Pixels>) -> Vec<&'a Node> {
        let bounds = self.bounds.borrow();
        let shown: Vec<&Floating> = tab.floats.iter().rev().filter(|f| f.shown()).collect();
        let covered = shown.iter().any(|f| bounds.get(&window_key(&f.id)).is_some_and(|b| b.contains(&at)));
        let mut out: Vec<&Node> = shown.iter().flat_map(|f| tab.float_shown(f).visible_blocks()).collect();
        if !covered {
            out.extend(tab.shown().visible_blocks());
        }
        out
    }

    fn grab_float_window(&mut self, float: &str, resize: bool, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = self.model.tab_of(float).and_then(|t| t.float_of(float)) else { return };
        let start = f.rect;
        let on_top = self.model.tab_of(float).and_then(|t| t.floats.last()).is_some_and(|l| l.id == float);
        if !on_top {
            self.run("float.raise", json!({ "float": float }), window, cx);
        }
        self.float_window_drag = Some(Grab { float: float.to_owned(), resize, down: at, start, moved: false });
        cx.notify();
    }

    fn drag_float_window(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(g) = self.float_window_drag.as_mut() else { return };
        let Some(area) = self.bounds.borrow().get(AREA).copied() else { return };
        let (w, h) = (f32::from(area.size.width).max(1.), f32::from(area.size.height).max(1.));
        let dx = f64::from(f32::from(at.x - g.down.x) / w);
        let dy = f64::from(f32::from(at.y - g.down.y) / h);
        if !g.moved && (dx.abs() * w as f64).max(dy.abs() * h as f64) < 3. {
            return;
        }
        g.moved = true;
        let [x, y, rw, rh] = g.start;
        let rect = if g.resize { [x, y, rw + dx, rh + dy] } else { [x + dx, y + dy, rw, rh] };
        let id = g.float.clone();
        if let Some(f) = self.model.tab_of_mut(&id).and_then(|t| t.float_mut(&id)) {
            f.rect = crate::floating::clamp(rect);
        }
        cx.notify();
    }

    fn drop_float_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(g) = self.float_window_drag.take() else { return false };
        if g.moved
            && let Some(rect) = self.model.tab_of(&g.float).and_then(|t| t.float_of(&g.float)).map(|f| f.rect)
        {
            self.run("float.move", json!({ "float": g.float, "rect": rect }), window, cx);
        }
        cx.notify();
        true
    }

    /// While a window is being moved or resized: the pointer, wherever it goes.
    pub(super) fn float_window_layer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let resize = self.float_window_drag.as_ref()?.resize;
        let this = cx.entity().downgrade();
        Some(div().id("float-drag-layer").absolute().inset_0().occlude()
            .cursor(if resize { CursorStyle::ResizeUpLeftDownRight } else { CursorStyle::ClosedHand })
            .child(canvas(|_, _, _| {}, move |_, _, window, _| {
                let t = this.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = t.update(cx, |this, cx| {
                            if ev.pressed_button == Some(MouseButton::Left) {
                                this.drag_float_window(ev.position, cx);
                            }
                        });
                    }
                });
                let t = this.clone();
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && ev.button == MouseButton::Left
                        && t.update(cx, |this, cx| this.drop_float_window(window, cx)).unwrap_or(false)
                    {
                        cx.stop_propagation();
                    }
                });
            }).absolute().size_full())
            .into_any_element())
    }
}

fn window_key(float: &str) -> String {
    format!("{AREA}:{float}")
}

/// `[x, y, width, height]`, fractions of the tab's area.
fn rect_arg(v: &Value) -> Result<Rect, String> {
    let bad = || format!("rect is [x, y, width, height], fractions of the tab (0 to 1), not {v}");
    let list = v.as_array().filter(|l| l.len() == 4).ok_or_else(bad)?;
    let mut r = [0.0; 4];
    for (i, n) in list.iter().enumerate() {
        r[i] = n.as_f64().filter(|n| n.is_finite()).ok_or_else(bad)?;
    }
    Ok(r)
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px(settings::z(6.)).py(settings::z(3.)).rounded(settings::z(4.)).bg(c("raised")).border_1().border_color(c("border"))
            .text_size(settings::z(11.)).text_color(c("foreground")).child(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::rect_arg;
    use serde_json::json;

    #[test]
    fn rects_are_four_numbers() {
        assert_eq!(rect_arg(&json!([0.1, 0.2, 0.5, 0.5])).unwrap(), [0.1, 0.2, 0.5, 0.5]);
        for bad in [json!([0.1, 0.2, 0.5]), json!("0 0 1 1"), json!([0, 0, "1", 1]), json!(null)] {
            assert!(rect_arg(&bad).unwrap_err().contains("[x, y, width, height]"), "{bad}");
        }
    }
}
