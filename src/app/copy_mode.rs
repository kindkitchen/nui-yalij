//! One frozen scene, optionally with a scrollable terminal document inside it.
use std::time::{Duration, Instant};

use ratatui::{
    crossterm::event::{KeyEvent, KeyEventKind},
    layout::{Position, Rect},
};

use super::{App, Outer};
use crate::{
    decoration::Decoration,
    keys,
    panels::Panel,
    state::Place,
    ui,
    visual::{Snapshot, Visual, clipboard},
};

pub(super) enum Entry {
    Screen,
    Block,
    Terminal,
    Mouse(Position),
}

#[derive(Clone, Copy)]
enum Source {
    Pane(Place),
    Tab(u64, u64),
}

#[derive(Clone, Copy)]
struct Region {
    area: Rect,
    source: Source,
}

pub(super) struct TerminalCopy {
    pub snapshot: Snapshot,
    source: Source,
}

pub(super) struct Drag {
    start: Position,
    press: Position,
    point: Position,
    was_visual: bool,
    click: Option<Place>,
    moved: bool,
    edge: i16,
    due: Instant,
}

const EDGE_STEP: i16 = 3;
const EDGE_DELAY: Duration = Duration::from_millis(80);

impl App {
    fn tab_region(&self, client: u64, panel: &Panel, area: Rect) -> Option<Region> {
        let session = self.catalog.client(client)?.session;
        let state = &self.owners.get(&session)?.state;
        let container = state.container(&panel.name)?;
        let scope = container.row.scope(state.active_pane()?.uid)?;
        let tab = container.tabs(scope)?.selected()?;
        let body = ui::terminal_body(
            ui::container_rows(area, panel, container.row)[container.row as usize],
        );
        (!body.is_empty()).then_some(Region {
            area: body,
            source: Source::Tab(session, tab.terminal),
        })
    }

    fn copy_region(&self, client: u64, area: Rect, pointer: Option<Position>) -> Option<Region> {
        let c = self.catalog.client(client)?;
        if c.direct.is_some() {
            return None;
        }
        let visible = &self.outer.get(&client)?.panes;
        if let Some(p) = pointer {
            if let Some((panel, at)) = self.panel_at(client, area, p) {
                return self
                    .tab_region(client, &panel, at)
                    .filter(|r| r.area.contains(p));
            }
            let &(frame, place) = visible
                .iter()
                .rev()
                .find(|(frame, _)| frame.body.contains(p))?;
            return Some(Region {
                area: frame.body,
                source: Source::Pane(place),
            });
        }
        if let Some(front) = self.catalog.front(client) {
            let panels = self.panels(client);
            let panel = panels.named(&front.name)?;
            return self.tab_region(client, panel, panel.area(area));
        }
        let uid = self.owners.get(&c.session)?.state.active_pane()?.uid;
        let &(frame, place) = visible
            .iter()
            .find(|(_, p)| p.session == c.session && p.uid == uid)?;
        Some(Region {
            area: frame.body,
            source: Source::Pane(place),
        })
    }

    fn freeze_terminal(
        &self,
        client: u64,
        region: Region,
        from_mouse: bool,
    ) -> Option<TerminalCopy> {
        if region.area.is_empty() {
            return None;
        }
        let outer = self.outer.get(&client)?;
        let (owner, terminal, mark) = match region.source {
            Source::Pane(place) => {
                let owner = self.owners.get(&place.session)?;
                let pane = owner
                    .state
                    .windows()
                    .flat_map(|w| &w.panes)
                    .find(|p| p.uid == place.uid)?;
                let marks = if from_mouse {
                    &outer.pane_tops
                } else {
                    &outer.scrolls
                };
                (owner, pane.terminal, marks.get(&place))
            }
            Source::Tab(session, terminal) => {
                let marks = if from_mouse {
                    &outer.tab_tops
                } else {
                    &outer.tab_scrolls
                };
                (
                    self.owners.get(&session)?,
                    terminal,
                    marks.get(&(session, terminal)),
                )
            }
        };
        let screen = owner.runtime.screen(terminal)?;
        Some(TerminalCopy {
            snapshot: Snapshot::capture(screen, region.area, mark.copied()),
            source: region.source,
        })
    }

    pub(super) fn begin_visual(&mut self, id: u64, entry: Entry) {
        let Some(render) = self.peers.get(&id).and_then(|p| p.render.as_ref()) else {
            return;
        };
        let point = match entry {
            Entry::Mouse(p) => p,
            _ => Position::new(0, 0),
        };
        let region = match entry {
            Entry::Terminal => self.copy_region(id, render.cells().area, None),
            Entry::Mouse(p) => self.copy_region(id, render.cells().area, Some(p)),
            _ => None,
        };
        let terminal =
            region.and_then(|r| self.freeze_terminal(id, r, matches!(entry, Entry::Mouse(_))));
        let cursor = terminal.as_ref().map_or(point, |c| c.snapshot.point(point));
        let outer = self.outer.entry(id).or_default();
        outer.nav_key.reset();
        outer.glass = Some(render.cells().clone());
        outer.terminal_copy = terminal;
        if let Some(c) = self.catalog.client_mut(id) {
            let mut visual = Visual::new(cursor);
            if matches!(entry, Entry::Block) {
                visual.select(true);
            }
            c.visual = Some(visual);
        }
        self.dirty = true;
    }

    pub(super) fn end_visual(&mut self, id: u64) {
        if let Some(c) = self.catalog.client_mut(id) {
            c.visual = None;
        }
        if let Some(o) = self.outer.get_mut(&id) {
            o.glass = None;
            o.terminal_copy = None;
            o.drag = None;
            o.nav_key.reset();
        }
        self.dirty = true;
    }

    /// Drop a missed release without leaving a temporary selection or resize active.
    pub(super) fn cancel_pointer(&mut self, client: u64) {
        let outer = self.outer.entry(client).or_default();
        self.dirty |= outer.resize.take().is_some();
        if outer.drag.take().is_some_and(|drag| !drag.was_visual) {
            self.end_visual(client);
        }
    }

    // A keyboard event can recover from a release lost outside the terminal.
    // Don't exit Vimcp if the viewer explicitly entered it.
    pub(super) fn finish_mouse_copy(&mut self, client: u64) {
        if self
            .outer
            .get(&client)
            .and_then(|o| o.drag.as_ref())
            .is_some_and(|d| !d.was_visual)
        {
            self.keep_drag_scroll(client);
            self.end_visual(client);
        }
    }

    fn copy_visual(&mut self, id: u64) {
        let Some(visual) = self.catalog.client(id).and_then(|c| c.visual.as_ref()) else {
            return;
        };
        let Some(outer) = self.outer.get_mut(&id) else {
            return;
        };
        let text = if let Some(c) = &outer.terminal_copy {
            c.snapshot.text(visual)
        } else {
            outer.glass.as_ref().and_then(|glass| visual.text(glass))
        };
        if let Some(text) = text {
            outer.bytes.extend(clipboard(&text));
            self.dirty = true;
        }
    }

    pub(super) fn visual_key(&mut self, client: u64, key: &KeyEvent, d: &Decoration) -> bool {
        let Some(visual) = self
            .catalog
            .client_mut(client)
            .and_then(|c| c.visual.as_mut())
        else {
            return false;
        };
        let k = keys::notation(key).unwrap_or_default();
        if d.binds("back", &k) {
            if key.kind == KeyEventKind::Press {
                let dragging = self.outer.get_mut(&client).and_then(|o| o.drag.take());
                if !visual.cancel() || dragging.is_some_and(|d| !d.was_visual) {
                    self.end_visual(client);
                }
            }
        } else if d.binds("copy-text", &k) {
            self.copy_visual(client);
        } else if d.binds("select-text", &k) {
            visual.select(false);
        } else if d.binds("select-block", &k) {
            visual.select(true);
        } else if let Some(o) = self.outer.get_mut(&client) {
            let step = [
                ("left", -1, 0),
                ("right", 1, 0),
                ("previous", 0, -1),
                ("next", 0, 1),
            ]
            .into_iter()
            .find(|(action, _, _)| d.binds(action, &k));
            if let Some(c) = &mut o.terminal_copy {
                let page = c
                    .snapshot
                    .area
                    .height
                    .saturating_sub(1)
                    .clamp(1, i16::MAX as u16) as i16;
                if let Some((_, x, y)) = step.or_else(|| {
                    if d.binds("scroll-up", &k) {
                        Some(("", 0, -page))
                    } else if d.binds("scroll-down", &k) {
                        Some(("", 0, page))
                    } else {
                        None
                    }
                }) {
                    visual.step(x, y, c.snapshot.bounds());
                    c.snapshot.reveal(visual.cursor);
                }
            } else if let (Some((_, x, y)), Some(glass)) = (step, &o.glass) {
                visual.step(x, y, glass.area);
            }
        }
        self.dirty = true;
        true
    }

    pub(super) fn visual_wheel(&mut self, client: u64, up: bool) -> bool {
        let Some(visual) = self
            .catalog
            .client_mut(client)
            .and_then(|c| c.visual.as_mut())
        else {
            return false;
        };
        if let Some(o) = self.outer.get_mut(&client)
            && let Some(copy) = &mut o.terminal_copy
            && copy
                .snapshot
                .scroll(if up { -EDGE_STEP } else { EDGE_STEP })
        {
            if let Some(drag) = &mut o.drag {
                drag.moved = true;
                visual.anchor = Some(drag.start);
                visual.cursor = copy.snapshot.point(drag.point);
            } else {
                visual.cursor.y = visual.cursor.y.clamp(
                    copy.snapshot.top,
                    copy.snapshot.top + copy.snapshot.area.height - 1,
                );
            }
            self.dirty = true;
        }
        true
    }

    pub(super) fn begin_drag(&mut self, client: u64, p: Position, was_visual: bool) {
        let click = if !was_visual {
            let area = self.peers[&client].render.as_ref().map(|r| r.cells().area);
            let hit = area
                .and_then(|a| self.copy_region(client, a, Some(p)))
                .and_then(|r| match r.source {
                    Source::Pane(place) => Some(place),
                    Source::Tab(..) => None,
                });
            self.begin_visual(client, Entry::Mouse(p));
            hit
        } else {
            None
        };
        let o = self.outer.entry(client).or_default();
        let start = o.terminal_copy.as_ref().map_or(p, |c| c.snapshot.point(p));
        o.drag = Some(Drag {
            start,
            press: p,
            point: p,
            was_visual,
            click,
            moved: false,
            edge: 0,
            due: Instant::now(),
        });
    }

    pub(super) fn drag_mouse(&mut self, client: u64, p: Position, released: bool) -> Option<Place> {
        let o = self.outer.get_mut(&client)?;
        let drag = o.drag.as_mut()?;
        let Some(visual) = self
            .catalog
            .client_mut(client)
            .and_then(|c| c.visual.as_mut())
        else {
            o.drag = None;
            return None;
        };
        drag.moved |= !released || drag.press != p;
        if drag.moved {
            visual.anchor = Some(drag.start);
            if let Some(copy) = &mut o.terminal_copy {
                let area = copy.snapshot.area;
                let top = area.y;
                let bottom = area.bottom() - 1;
                // The outer terminal can only report its edge row when the
                // pointer goes past the window. Don't scroll a horizontal
                // drag that started and stayed on that same row.
                let edge = if p.y <= top
                    && (p.y < top || drag.press.y > top || drag.point.y > top || drag.edge < 0)
                {
                    -1
                } else if p.y >= bottom
                    && (p.y > bottom
                        || drag.press.y < bottom
                        || drag.point.y < bottom
                        || drag.edge > 0)
                {
                    1
                } else {
                    0
                };
                let now = Instant::now();
                if edge != drag.edge {
                    drag.edge = edge;
                    drag.due = now;
                }
                drag.point = p;
                if !released {
                    advance(copy, drag, visual, now);
                }
                visual.cursor = copy.snapshot.point(p);
            } else if let Some(glass) = &o.glass {
                visual.point(p, glass.area);
            }
        }
        self.dirty = true;
        if released {
            let drag = o.drag.take().unwrap();
            if drag.moved {
                self.copy_visual(client);
            }
            if !drag.was_visual {
                self.keep_drag_scroll(client);
                self.end_visual(client);
            }
            return drag.click.filter(|_| !drag.moved);
        }
        None
    }

    fn keep_drag_scroll(&mut self, client: u64) {
        let o = self.outer.get_mut(&client).unwrap();
        let Some(copy) = &o.terminal_copy else {
            return;
        };
        let Some(mark) = copy.snapshot.bookmark() else {
            return;
        };
        match copy.source {
            Source::Pane(place) => {
                if let Some(mark) = mark {
                    o.scrolls.insert(place, mark);
                    o.welcome.remove(&place);
                } else {
                    o.scrolls.remove(&place);
                }
            }
            Source::Tab(session, terminal) => {
                if let Some(mark) = mark {
                    o.tab_scrolls.insert((session, terminal), mark);
                } else {
                    o.tab_scrolls.remove(&(session, terminal));
                }
            }
        }
    }
}

fn advance(copy: &mut TerminalCopy, drag: &mut Drag, visual: &mut Visual, now: Instant) -> bool {
    if drag.edge != 0 && now >= drag.due {
        drag.due = now + EDGE_DELAY;
        if copy.snapshot.scroll(drag.edge * EDGE_STEP) {
            visual.cursor = copy.snapshot.point(drag.point);
            return true;
        }
    }
    false
}

pub(super) fn poll_drag(o: &mut Outer, visual: &mut Visual, now: Instant) -> bool {
    match (&mut o.terminal_copy, &mut o.drag) {
        (Some(copy), Some(drag)) => advance(copy, drag, visual, now),
        _ => false,
    }
}
