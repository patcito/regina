//! The tab overview (`tab.overview`): every tab of every space as a live
//! picture of its panes, under its space's name; and the tab preview
//! (`tab.preview`): one tab's picture under its place in a tab bar, shown
//! after the pointer rests there a moment.
//!
//! Cost: the pictures paint the screens the terminal views already keep
//! (every tab's terminals stay attached, see `sync`), so opening the overview
//! attaches nothing and resizes nothing. While one is shown, the window
//! redraws on a clock of its own (`REFRESH`), as output in a terminal that is
//! not on screen doesn't redraw the window. Closing it stops the clock.
use super::*;
use crate::terminal::Thumb;

/// How often a shown overview or preview redraws to follow its terminals.
const REFRESH: Duration = Duration::from_millis(200);
/// How long the pointer rests on a tab before its preview shows.
pub(super) const PREVIEW_DELAY: Duration = Duration::from_millis(400);

pub(super) struct Overview {
    /// The tab under the pointer.
    pub(super) hovered: Option<String>,
    /// The tab the arrow keys move and Enter shows; starts at the shown one.
    pub(super) selected: Option<String>,
    pub(super) scroll: ScrollHandle,
    /// Where each card was drawn last (window px), to scroll the selected one into view.
    pub(super) cards: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// The keys moved the selection: show it on the next draw.
    reveal: std::cell::Cell<bool>,
    _tick: Task<()>,
}

pub(super) struct Preview {
    pub(super) tab: String,
    /// Window px: the bottom left of the tab's place in its bar.
    pub(super) at: Point<Pixels>,
    pub(super) shown: bool,
    _task: Task<()>,
}

/// Where each pane of a tab's tree sits, as `[x, y, w, h]` fractions of the tab.
pub(super) fn tiles(node: &Node) -> Vec<(String, [f32; 4])> {
    fn walk(n: &Node, r: [f32; 4], out: &mut Vec<(String, [f32; 4])>) {
        if n.hidden {
            return;
        }
        if n.is_pane() {
            out.push((n.id.clone(), r));
            return;
        }
        let children: Vec<&Node> = n.children().iter().filter(|c| !c.hidden).collect();
        let Some(axis) = n.axis() else {
            // A stack shows one child.
            if let Some(c) = children.first() {
                walk(c, r, out);
            }
            return;
        };
        let weight = |c: &Node| match c.size {
            Some(Span::Weight { weight }) => weight.max(0.0),
            // A fixed size has no share of its own here: about a third of a pane.
            Some(Span::Px { px }) => (px / 300.0).max(0.05),
            None => 1.0,
        };
        let total: f32 = children
            .iter()
            .map(|c| weight(c))
            .sum::<f32>()
            .max(f32::EPSILON);
        let mut at = 0.0;
        for c in children {
            let share = weight(c) / total;
            let sub = match axis {
                Axis::Row => [r[0] + r[2] * at, r[1], r[2] * share, r[3]],
                Axis::Column => [r[0], r[1] + r[3] * at, r[2], r[3] * share],
            };
            at += share;
            walk(c, sub, out);
        }
    }
    let mut out = Vec::new();
    walk(node, [0.0, 0.0, 1.0, 1.0], &mut out);
    out
}

/// A folder as people read it: `~` for home, `~/...` under it.
pub(super) fn short_folder(cwd: &str, home: &str) -> String {
    let cwd = cwd.trim_end_matches(['/', '\\']);
    let home = home.trim_end_matches(['/', '\\']);
    if cwd.is_empty() {
        return String::new();
    }
    if !home.is_empty() && cwd == home {
        return "~".into();
    }
    match cwd
        .strip_prefix(home)
        .filter(|rest| !home.is_empty() && rest.starts_with(['/', '\\']))
    {
        Some(rest) => format!("~{rest}"),
        None => cwd.to_owned(),
    }
}

/// What a terminal is called in the overview, its preview and the tab bars:
/// where it is and what runs there, `~/src/web: pnpm dev - pnpm`; a shell at
/// its prompt is `~/src/web - fish`. `title` is what the program set,
/// `program` the app's `{key, name, shell}` for it.
pub(super) fn pane_label(
    cwd: Option<&str>,
    home: &str,
    title: &str,
    address: &str,
    program: &Value,
) -> String {
    let name = program
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .unwrap_or("Terminal");
    let key = program
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let shell = program.get("shell").and_then(Value::as_bool) == Some(true);
    // A status glyph or spinner in front of the title is dropped.
    let what = title
        .trim_start_matches(|c: char| !(c.is_alphanumeric() || "~/.[(\"'".contains(c)))
        .trim();
    let path = what.starts_with(['~', '/']) || what.get(1..3) == Some(":\\");
    let telling = !what.is_empty()
        && what != address
        && what != name
        && !what.eq_ignore_ascii_case(key)
        && !path
        && !what.contains('@');
    let where_ = cwd.map(|c| short_folder(c, home)).unwrap_or_default();
    let body = if telling {
        format!("{what} - {name}")
    } else {
        name.to_owned()
    };
    match (where_.is_empty(), shell && !telling) {
        (true, _) => body,
        (false, true) => format!("{where_} - {body}"),
        (false, false) => format!("{where_}: {body}"),
    }
}

/// The card the arrow `key` moves to. The cards are in `groups` (one per
/// space, each its count of tabs); every group starts a new row of `columns`,
/// as the overview draws them. Up and down move a row on screen, keeping the
/// column (or the row's last card); left, right, Tab, Home and End follow the
/// cards in order. `index` counts across all groups.
pub(super) fn step(index: usize, groups: &[usize], columns: usize, key: &str) -> usize {
    let len: usize = groups.iter().sum();
    if len == 0 {
        return 0;
    }
    let columns = columns.max(1);
    let last = len - 1;
    let index = index.min(last);
    // Each card's row on screen and column; each row's first card and size.
    let mut rows: Vec<(usize, usize)> = Vec::new();
    let mut at = Vec::with_capacity(len);
    let mut first = 0;
    for &n in groups {
        for start in (0..n).step_by(columns) {
            let size = columns.min(n - start);
            for c in 0..size {
                at.push((rows.len(), c));
            }
            rows.push((first + start, size));
        }
        first += n;
    }
    let (row, col) = at[index];
    let in_row = |r: usize| {
        let (start, size) = rows[r];
        start + col.min(size - 1)
    };
    match key {
        "left" => index.saturating_sub(1),
        "right" | "tab" => (index + 1).min(last),
        "up" => row.checked_sub(1).map(in_row).unwrap_or(index),
        "down" => {
            if row + 1 < rows.len() {
                in_row(row + 1)
            } else {
                index
            }
        }
        "home" => 0,
        "end" => last,
        _ => index,
    }
}

/// The scroll offset (y, 0 or less) that shows a card from `card_top` to
/// `card_bottom` in a view from `view_top` to `view_bottom`, moving as little
/// as it can; all window px as last drawn, with `margin` around the card.
pub(super) fn reveal(
    offset: f32,
    view_top: f32,
    view_bottom: f32,
    card_top: f32,
    card_bottom: f32,
    margin: f32,
) -> f32 {
    let (top, bottom) = (card_top - margin, card_bottom + margin);
    let to = if top < view_top {
        offset + (view_top - top)
    } else if bottom > view_bottom {
        // A card taller than the view shows its top.
        offset - (bottom - view_bottom).min(top - view_top)
    } else {
        offset
    };
    to.min(0.0)
}

/// What a tile of a tab's picture shows.
enum TileView {
    Terminal(Thumb),
    /// A mod pane, or a terminal not attached yet.
    Plain,
}

impl AppWindow {
    /// `tab.overview` and `tab.preview`.
    pub(super) fn overview_command(
        &mut self,
        name: &str,
        a: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match name {
            "tab.overview" => {
                let open = match a.get("open") {
                    None | Some(Value::Null) => self.overview.is_none(),
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return self.fail("tab.overview open is true or false"),
                };
                if open == self.overview.is_some() {
                    return self.answer(Ok(json!({ "open": open })));
                }
                if open {
                    self.tab_preview = None;
                    let tick = cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor().timer(REFRESH).await;
                            let alive = this.update(cx, |this, cx| {
                                cx.notify();
                                this.overview.is_some()
                            });
                            if !matches!(alive, Ok(true)) {
                                break;
                            }
                        }
                    });
                    let selected = self.model.active_tab().map(|t| t.id.clone());
                    self.overview = Some(Overview {
                        hovered: None,
                        selected,
                        scroll: ScrollHandle::new(),
                        cards: Rc::default(),
                        reveal: std::cell::Cell::new(true),
                        _tick: tick,
                    });
                    // The keys are the overview's while it's open, not the terminal's.
                    self.focus.focus(window, cx);
                } else {
                    self.overview = None;
                    self.restore_focus(window, cx);
                }
                cx.notify();
                self.answer(Ok(json!({ "open": open })));
            }
            "tab.preview" => {
                let Some(id) = Self::owned(a, "id") else {
                    if self.tab_preview.take().is_some() {
                        cx.notify();
                    }
                    return self.answer(Ok(json!({ "shown": null })));
                };
                if self.model.tab(&id).is_none() {
                    return self.fail(format!("no tab {id:?}"));
                }
                let at = match a.get("at") {
                    Some(v) if v.get("x").is_some() => {
                        point(px(num_in(v, "x")), px(num_in(v, "y")))
                    }
                    None | Some(Value::Null) => self.pointer,
                    Some(_) => return self.fail("tab.preview at is {x, y} in window px"),
                };
                if self.overview.is_some() {
                    return self.answer(Ok(json!({ "shown": null })));
                }
                if let Some(p) = self.tab_preview.as_mut().filter(|p| p.tab == id) {
                    p.at = at;
                    cx.notify();
                    return self.answer(Ok(json!({ "shown": id })));
                }
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PREVIEW_DELAY).await;
                    loop {
                        let alive = this.update(cx, |this, cx| {
                            let tab = this.tab_preview.as_ref().map(|p| p.tab.clone());
                            let Some(tab) = tab else {
                                return false;
                            };
                            // Its tab closed under the pointer: nothing to show, no clock to keep.
                            if this.model.tab(&tab).is_none() {
                                this.tab_preview = None;
                                cx.notify();
                                return false;
                            }
                            if let Some(p) = this.tab_preview.as_mut() {
                                p.shown = true;
                            }
                            cx.notify();
                            true
                        });
                        if !matches!(alive, Ok(true)) {
                            break;
                        }
                        cx.background_executor().timer(REFRESH).await;
                    }
                });
                self.tab_preview = Some(Preview {
                    tab: id.clone(),
                    at,
                    shown: false,
                    _task: task,
                });
                self.answer(Ok(json!({ "shown": id })));
            }
            _ => {}
        }
    }

    /// Whether the overview is open.
    pub(super) fn overview_open(&self) -> bool {
        self.overview.is_some()
    }

    /// The overview's keys: arrows move, Enter shows, Escape closes; others go nowhere.
    pub(super) fn overview_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(o) = &self.overview else {
            return false;
        };
        let order: Vec<String> = self.model.tabs().map(|t| t.id.clone()).collect();
        let groups: Vec<usize> = self.model.spaces.iter().map(|s| s.tabs.len()).collect();
        let key = ev.keystroke.key.as_str();
        match key {
            "escape" => {
                self.overview_command("tab.overview", &json!({ "open": false }), window, cx);
            }
            "enter" => {
                if let Some(id) = o.selected.clone().or_else(|| o.hovered.clone()) {
                    self.overview_pick(&id, window, cx);
                }
            }
            _ => {
                let columns = self.overview_columns(window.viewport_size().width).0;
                let at = o
                    .selected
                    .as_ref()
                    .and_then(|s| order.iter().position(|t| t == s))
                    .unwrap_or(0);
                let to = step(
                    at,
                    &groups,
                    columns,
                    if ev.keystroke.modifiers.shift && key == "tab" {
                        "left"
                    } else {
                        key
                    },
                );
                if let Some(o) = self.overview.as_mut() {
                    o.selected = order.get(to).cloned();
                    o.reveal.set(true);
                }
                cx.notify();
            }
        }
        true
    }

    /// Shows a tab full size and closes the overview.
    fn overview_pick(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.overview = None;
        self.run_as("tab.select", json!({ "id": id }), true, window, cx);
        self.restore_focus(window, cx);
        cx.notify();
    }

    /// How many cards fit across, and each card's width, at this window width.
    fn overview_columns(&self, width: Pixels) -> (usize, Pixels) {
        let (pad, gap) = (settings::z(32.0), settings::z(20.0));
        let room = (width - pad * 2.0).max(px(100.0));
        let columns = ((f32::from(room) + f32::from(gap))
            / (f32::from(settings::z(300.0)) + f32::from(gap)))
        .floor()
        .clamp(1.0, 4.0) as usize;
        let card = ((room - gap * (columns as f32 - 1.0)) / columns as f32).min(settings::z(520.0));
        (columns, card)
    }

    /// A tab's tab area, width over height: the shown tab's, else 16:10.
    fn tab_aspect(&self) -> f32 {
        let bounds = self.bounds.borrow();
        self.model
            .active_tab()
            .and_then(|t| bounds.get(&t.id))
            .map(|b| f32::from(b.size.width) / f32::from(b.size.height).max(1.0))
            .filter(|a| a.is_finite() && *a > 0.2)
            .unwrap_or(1.6)
            .clamp(0.6, 3.0)
    }

    /// What a tab is called in the overview and its preview: its name, else
    /// what its focused pane runs and where.
    fn tab_caption(&self, tab: &Tab, cx: &App) -> String {
        let label = tab
            .focused_pane()
            .and_then(|pane| {
                let node = tab.root.find(&pane)?;
                if let Some(Content::Mod { name, .. }) = node.content() {
                    return Some(node.title.clone().unwrap_or_else(|| name.clone()));
                }
                let addr = node.terminal()?;
                let title = self
                    .terms
                    .get(&pane)
                    .map(|t| t.view.read(cx).title.clone())
                    .or_else(|| {
                        self.live
                            .get(addr)
                            .and_then(|r| r.get("title"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_default();
                Some(pane_label(
                    self.cwds.get(addr).map(String::as_str),
                    &home(),
                    &title,
                    addr,
                    &self.program(addr),
                ))
            })
            .unwrap_or_default();
        match (tab.name.is_empty(), label.is_empty()) {
            (false, true) => tab.name.clone(),
            (false, false) => format!("{} · {label}", tab.name),
            (true, _) => label,
        }
    }

    /// A tab's panes as one picture, `w` × `h` px.
    fn tab_picture(&self, tab: &Tab, w: Pixels, h: Pixels, cx: &App) -> impl IntoElement {
        let tiles: Vec<([f32; 4], TileView)> = tiles(tab.shown())
            .into_iter()
            .map(|(pane, r)| {
                let view = self
                    .terms
                    .get(&pane)
                    .map(|t| TileView::Terminal(t.view.read(cx).thumb()))
                    .unwrap_or(TileView::Plain);
                (r, view)
            })
            .collect();
        let (edge, plain) = (c("border"), c("surface"));
        div().w(w).h(h).flex_none().child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    window.paint_quad(fill(bounds, edge));
                    for (r, view) in &tiles {
                        // A hairline between panes.
                        let inset = px(1.0);
                        let b = Bounds::new(
                            bounds.origin
                                + point(
                                    bounds.size.width * r[0] + inset,
                                    bounds.size.height * r[1] + inset,
                                ),
                            size(
                                (bounds.size.width * r[2] - inset * 2.0).max(px(1.0)),
                                (bounds.size.height * r[3] - inset * 2.0).max(px(1.0)),
                            ),
                        );
                        match view {
                            TileView::Terminal(thumb) => window
                                .with_content_mask(Some(ContentMask { bounds: b }), |window| {
                                    thumb.paint(b, window, cx)
                                }),
                            TileView::Plain => window.paint_quad(fill(b, plain)),
                        }
                    }
                },
            )
            .size_full(),
        )
    }

    /// The overview over the whole window, when open.
    pub(super) fn overview_layer(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let o = self.overview.as_ref()?;
        // The keys moved the selection: scroll it into view, from where the
        // cards were drawn last (this frame draws at the new offset).
        if o.reveal.get()
            && let Some(sel) = o.selected.as_ref()
            && let Some(at) = o.cards.borrow().get(sel)
        {
            o.reveal.set(false);
            let view = o.scroll.bounds();
            let offset = o.scroll.offset();
            let y = reveal(
                f32::from(offset.y),
                f32::from(view.top()),
                f32::from(view.bottom()),
                f32::from(at.top()),
                f32::from(at.bottom()),
                f32::from(settings::z(16.0)),
            );
            o.scroll.set_offset(point(offset.x, px(y)));
        }
        // Only keep geometry from the last layout. The canvases refill it in prepaint.
        o.cards.borrow_mut().clear();
        let card = self.overview_columns(viewport.width).1;
        let pic_h = card / self.tab_aspect();
        let home = home();
        let active = self.model.active_tab().map(|t| t.id.clone());
        let mut body = div().flex().flex_col().gap(settings::z(18.0));
        for space in &self.model.spaces {
            let mut grid = div().flex().flex_row().flex_wrap().gap(settings::z(20.0));
            for tab in &space.tabs {
                let id = tab.id.clone();
                let lit = o.hovered.as_deref() == Some(id.as_str())
                    || o.selected.as_deref() == Some(id.as_str());
                let caption = self.tab_caption(tab, cx);
                let picture = self.tab_picture(tab, card, pic_h, cx);
                let (hover_id, pick_id) = (id.clone(), id.clone());
                let (cards, card_id) = (o.cards.clone(), id.clone());
                grid = grid.child(
                    div()
                        .id(SharedString::from(format!("overview-{id}")))
                        .w(card)
                        .flex()
                        .flex_col()
                        .gap(settings::z(6.0))
                        .cursor_pointer()
                        .relative()
                        .child(
                            canvas(
                                move |b, _, _| {
                                    cards.borrow_mut().insert(card_id, b);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if let Some(o) = this.overview.as_mut() {
                                if *hovered {
                                    o.hovered = Some(hover_id.clone());
                                } else if o.hovered.as_deref() == Some(hover_id.as_str()) {
                                    o.hovered = None;
                                }
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.overview_pick(&pick_id, window, cx)
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(settings::z(6.0))
                                .text_size(settings::z(12.5))
                                .text_color(if lit { c("foreground") } else { c("muted") })
                                .when(active.as_deref() == Some(id.as_str()), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .size(settings::z(6.0))
                                            .rounded_full()
                                            .bg(c("accent")),
                                    )
                                })
                                .child(div().min_w_0().truncate().child(caption)),
                        )
                        .child(
                            div()
                                .rounded(settings::z(8.0))
                                .overflow_hidden()
                                .border_2()
                                .border_color(if lit { c("accent") } else { c("border") })
                                .when(lit, |d| d.shadow_lg())
                                .child(picture),
                        ),
                );
            }
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(settings::z(10.0))
                    .child(
                        div()
                            .text_size(settings::z(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c("muted"))
                            .child(self.model.space_name(space, &home)),
                    )
                    .child(grid),
            );
        }
        Some(
            div()
                .id("tab-overview")
                .absolute()
                .inset_0()
                .occlude()
                .bg(c("canvas"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.overview_command("tab.overview", &json!({ "open": false }), window, cx)
                    }),
                )
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id("tab-overview-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&o.scroll)
                        .p(settings::z(32.0))
                        .child(body),
                )
                .into_any_element(),
        )
    }

    /// The tab preview under a tab bar, once the pointer rested long enough.
    pub(super) fn preview_layer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self
            .tab_preview
            .as_ref()
            .filter(|p| p.shown && self.overview.is_none())?;
        let tab = self.model.tab(&p.tab)?;
        let w = settings::z(340.0);
        let h = w / self.tab_aspect();
        let card = div()
            .id("tab-preview")
            .flex()
            .flex_col()
            .gap(settings::z(6.0))
            .p(settings::z(8.0))
            .rounded(settings::z(10.0))
            .bg(c("popover"))
            .border_1()
            .border_color(c("border"))
            .shadow_lg()
            .child(
                div()
                    .w(w)
                    .text_size(settings::z(12.0))
                    .text_color(c("muted"))
                    .truncate()
                    .child(self.tab_caption(tab, cx)),
            )
            .child(
                div()
                    .rounded(settings::z(6.0))
                    .overflow_hidden()
                    .child(self.tab_picture(tab, w, h, cx)),
            );
        Some(
            anchored()
                .position(p.at + point(px(0.0), settings::z(4.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{pane_label, reveal, short_folder, step, tiles};
    use crate::layout::{Axis, Size as Span};
    use crate::model::{Tab, pane};
    use serde_json::{Value, json};

    #[test]
    fn tiles_follow_the_split_tree() {
        let mut tab = Tab::new("tb", "", "p1", "t1");
        tab.root
            .split("p1", Axis::Row, pane("p2", "t2"), "row".into());
        tab.root
            .split("p2", Axis::Column, pane("p3", "t3"), "col".into());
        let t = tiles(&tab.root);
        let ids: Vec<&str> = t.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["p1", "p2", "p3"]);
        let close = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4);
        assert!(close(t[0].1, [0.0, 0.0, 0.5, 1.0]), "{:?}", t[0].1);
        assert!(close(t[1].1, [0.5, 0.0, 0.5, 0.5]), "{:?}", t[1].1);
        assert!(close(t[2].1, [0.5, 0.5, 0.5, 0.5]), "{:?}", t[2].1);
        // Zoomed: only that pane, the whole picture.
        tab.zoomed = Some("p3".into());
        assert_eq!(
            tiles(tab.shown()),
            [("p3".to_owned(), [0.0, 0.0, 1.0, 1.0])]
        );
    }

    #[test]
    fn tiles_keep_weights() {
        let mut tab = Tab::new("tb", "", "p1", "t1");
        tab.root
            .split("p1", Axis::Row, pane("p2", "t2"), "row".into());
        if let Some(n) = tab.root.find_mut("p1") {
            n.size = Some(Span::Weight { weight: 3.0 });
        }
        if let Some(n) = tab.root.find_mut("p2") {
            n.size = Some(Span::Weight { weight: 1.0 });
        }
        let t = tiles(&tab.root);
        assert!(
            (t[0].1[2] - 0.75).abs() < 1e-4 && (t[1].1[0] - 0.75).abs() < 1e-4,
            "{t:?}"
        );
    }

    #[test]
    fn labels_say_where_and_what_runs() {
        let home = "/home/me";
        let pnpm = json!({ "key": "pnpm", "name": "pnpm", "shell": false });
        let fish = json!({ "key": "fish", "name": "fish", "shell": true });
        assert_eq!(
            pane_label(
                Some("/home/me/Apps/replay-web"),
                home,
                "pnpm dev",
                "t1",
                &pnpm
            ),
            "~/Apps/replay-web: pnpm dev - pnpm"
        );
        // A shell at its prompt titles itself with its folder or user@host: just where it is.
        assert_eq!(
            pane_label(Some("/home/me"), home, "~", "t1", &fish),
            "~ - fish"
        );
        assert_eq!(
            pane_label(Some("/home/me/src"), home, "me@box: ~/src", "t1", &fish),
            "~/src - fish"
        );
        assert_eq!(pane_label(None, home, "", "t1", &fish), "fish");
        // A program that titles itself after itself, or nothing yet.
        let lg = json!({ "key": "lazygit", "name": "lg", "shell": false });
        assert_eq!(
            pane_label(Some("/srv/app"), home, "lg", "t1", &lg),
            "/srv/app: lg"
        );
        assert_eq!(
            pane_label(Some("/srv/app"), home, "t1", "t1", &lg),
            "/srv/app: lg"
        );
        // A spinner glyph in front of an agent's title goes.
        let claude = json!({ "key": "claude", "name": "Claude", "shell": false });
        assert_eq!(
            pane_label(Some("/home/me/w"), home, "✳ Fix login", "t1", &claude),
            "~/w: Fix login - Claude"
        );
        assert_eq!(
            pane_label(Some("/home/me/w"), home, "x", "t1", &Value::Null),
            "~/w: x - Terminal"
        );
    }

    #[test]
    fn folders_shorten_under_home_only() {
        assert_eq!(short_folder("/home/me", "/home/me"), "~");
        assert_eq!(short_folder("/home/me/", "/home/me"), "~");
        assert_eq!(short_folder("/home/me/a/b", "/home/me"), "~/a/b");
        assert_eq!(short_folder("/home/meow", "/home/me"), "/home/meow");
        assert_eq!(short_folder("/", "/home/me"), "");
        assert_eq!(short_folder("/tmp", ""), "/tmp");
    }

    #[test]
    fn arrows_move_through_the_grid() {
        // One space of 7 cards, 3 across: 0 1 2 / 3 4 5 / 6
        let one = [7];
        assert_eq!(step(0, &one, 3, "right"), 1);
        assert_eq!(step(0, &one, 3, "left"), 0);
        assert_eq!(step(6, &one, 3, "right"), 6);
        assert_eq!(step(4, &one, 3, "up"), 1);
        assert_eq!(step(1, &one, 3, "up"), 1);
        assert_eq!(step(2, &one, 3, "down"), 5);
        // The last row is shorter: its last card.
        assert_eq!(step(4, &one, 3, "down"), 6);
        assert_eq!(step(3, &one, 3, "down"), 6);
        assert_eq!(step(6, &one, 3, "down"), 6);
        assert_eq!(step(5, &one, 3, "home"), 0);
        assert_eq!(step(1, &one, 3, "end"), 6);
        assert_eq!(step(1, &one, 3, "tab"), 2);
        assert_eq!(step(9, &one, 3, "x"), 6);
        assert_eq!(step(0, &[], 3, "down"), 0);
    }

    /// Every space starts its own rows: arrows move as the cards are drawn,
    /// not through one flat list (the review case: 2 across, spaces of 1 and 2).
    #[test]
    fn arrows_follow_each_spaces_own_rows() {
        let groups = [1, 2];
        // Space 1: [0]; space 2: [1 2]. Down from 0 is 1 (same column), not 2.
        assert_eq!(step(0, &groups, 2, "down"), 1);
        assert_eq!(step(2, &groups, 2, "up"), 0);
        assert_eq!(step(1, &groups, 2, "up"), 0);
        assert_eq!(step(1, &groups, 2, "down"), 1);
        // Spaces of 3 and 3, 2 across: [0 1] [2] / [3 4] [5].
        let groups = [3, 3];
        assert_eq!(step(1, &groups, 2, "down"), 2);
        assert_eq!(step(2, &groups, 2, "down"), 3);
        assert_eq!(step(4, &groups, 2, "up"), 2);
        assert_eq!(step(5, &groups, 2, "up"), 3);
        assert_eq!(step(2, &groups, 2, "right"), 3);
    }

    #[test]
    fn revealing_a_card_scrolls_as_little_as_it_can() {
        // View 100..500 on screen, offset -200 (scrolled down 200).
        assert_eq!(
            reveal(-200.0, 100.0, 500.0, 150.0, 300.0, 10.0),
            -200.0,
            "in view: stays"
        );
        assert_eq!(
            reveal(-200.0, 100.0, 500.0, 40.0, 190.0, 10.0),
            -130.0,
            "above: its top shows"
        );
        assert_eq!(
            reveal(-200.0, 100.0, 500.0, 600.0, 750.0, 10.0),
            -460.0,
            "below: its bottom shows"
        );
        assert_eq!(
            reveal(-10.0, 100.0, 500.0, 40.0, 190.0, 10.0),
            0.0,
            "never past the top"
        );
        // Taller than the view: its top.
        assert_eq!(reveal(0.0, 100.0, 200.0, 300.0, 600.0, 0.0), -200.0);
    }
}
