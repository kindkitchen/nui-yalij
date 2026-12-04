//! Copy-mode geometry. The cursor and anchor are state; frozen terminal rows are not.
use std::sync::Arc;

use crate::{
    global::check,
    kdl::node,
    runtime::{Mark, Screen, lock},
    ui,
};
use ::kdl::KdlNode;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier},
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Visual {
    pub cursor: Position,
    pub anchor: Option<Position>,
    pub block: bool,
}
impl Visual {
    pub fn new(cursor: Position) -> Self {
        Self {
            cursor,
            ..Self::default()
        }
    }
    pub fn encode(&self) -> KdlNode {
        let mut n = node("vimcp")
            .prop("x", i128::from(self.cursor.x) + 1)
            .prop("y", i128::from(self.cursor.y) + 1);
        if self.block {
            n = n.prop("block", true);
        }
        if let Some(a) = self.anchor {
            n = n
                .prop("anchor-x", i128::from(a.x) + 1)
                .prop("anchor-y", i128::from(a.y) + 1);
        }
        n.0
    }
    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(
            n,
            "vimcp",
            &["x", "y", "anchor-x", "anchor-y", "block"],
            &[],
            0,
        )?;
        let pos = |x, y| -> Result<Position, String> {
            let get = |k: &str| {
                n.get(k)
                    .and_then(|v| v.as_integer())
                    .and_then(|v| v.checked_sub(1).and_then(|v| u16::try_from(v).ok()))
                    .ok_or_else(|| format!("bad vimcp {k}"))
            };
            Ok(Position::new(get(x)?, get(y)?))
        };
        let block = n
            .get("block")
            .map(|v| v.as_bool().ok_or("block must be boolean"))
            .transpose()?
            .unwrap_or(false);
        Ok(Self {
            cursor: pos("x", "y")?,
            anchor: (n.get("anchor-x").is_some() || n.get("anchor-y").is_some())
                .then(|| pos("anchor-x", "anchor-y"))
                .transpose()?,
            block,
        })
    }
    pub fn point(&mut self, p: Position, area: Rect) {
        if !area.is_empty() {
            self.cursor = Position::new(
                p.x.clamp(area.x, area.right() - 1),
                p.y.clamp(area.y, area.bottom() - 1),
            );
        }
    }
    pub fn step(&mut self, x: i16, y: i16, area: Rect) {
        self.point(
            Position::new(
                self.cursor.x.saturating_add_signed(x),
                self.cursor.y.saturating_add_signed(y),
            ),
            area,
        );
    }
    /// Set the shape without moving an existing anchor or dropping a selection.
    pub fn select(&mut self, block: bool) {
        self.anchor.get_or_insert(self.cursor);
        self.block = block;
    }
    /// True if Escape cleared a selection. Otherwise the caller leaves Vimcp.
    pub fn cancel(&mut self) -> bool {
        self.block = false;
        self.anchor.take().is_some()
    }
    fn contains(&self, p: Position) -> bool {
        let Some(a) = self.anchor else { return false };
        let b = self.cursor;
        if self.block {
            return (a.x.min(b.x)..=a.x.max(b.x)).contains(&p.x)
                && (a.y.min(b.y)..=a.y.max(b.y)).contains(&p.y);
        }
        let (a, b) = ((a.y, a.x), (b.y, b.x));
        (a.min(b)..=a.max(b)).contains(&(p.y, p.x))
    }
    pub fn text(&self, cells: &Buffer) -> Option<String> {
        self.anchor?;
        let mut lines = Vec::new();
        self.collect(cells, &mut lines);
        Some(lines.join("\n"))
    }

    fn collect(&self, cells: &Buffer, lines: &mut Vec<String>) {
        let Some(a) = self.anchor else { return };
        let top = a.y.min(self.cursor.y).max(cells.area.y);
        let bottom =
            a.y.max(self.cursor.y)
                .saturating_add(1)
                .min(cells.area.bottom());
        for y in top..bottom {
            let mut line = String::new();
            let mut x = cells.area.x;
            while x < cells.area.right() {
                let symbol = cells[(x, y)].symbol();
                let end = glyph_end(symbol, x, cells.area.right());
                if (x..end).any(|x| self.contains(Position::new(x, y))) {
                    line.push_str(symbol);
                }
                x = end;
            }
            if !self.block {
                line.truncate(line.trim_end_matches(' ').len());
            }
            lines.push(line);
        }
    }

    pub fn draw(&self, frame: &mut Frame, cells: &Buffer) {
        self.draw_at(frame, cells, Position::new(cells.area.x, cells.area.y));
    }

    fn draw_at(&self, frame: &mut Frame, cells: &Buffer, at: Position) {
        let area =
            Rect::new(at.x, at.y, cells.area.width, cells.area.height).intersection(frame.area());
        let buffer = frame.buffer_mut();
        for y in area.y..area.bottom() {
            let row = cells.area.y + (y - at.y);
            let mut x = area.x;
            while x < area.right() {
                let col = cells.area.x + (x - at.x);
                let end = glyph_end(cells[(col, row)].symbol(), col, col + (area.right() - x));
                // A wide glyph is selected by either half, just as when copying.
                let selected = (col..end).any(|x| self.contains(Position::new(x, row)));
                let cursor = self.cursor.y == row && (col..end).contains(&self.cursor.x);
                for i in col..end {
                    let cell = &mut buffer[(x + (i - col), y)];
                    cell.clone_from(&cells[(i, row)]);
                    if selected {
                        cell.set_bg(Color::Blue).set_fg(Color::White);
                        cell.modifier.remove(Modifier::REVERSED);
                    }
                    if cursor {
                        cell.modifier.insert(Modifier::REVERSED | Modifier::BOLD);
                    }
                }
                x += end - col;
            }
        }
        if cells.area.contains(self.cursor) {
            let pos = Position::new(
                at.x + (self.cursor.x - cells.area.x),
                at.y + (self.cursor.y - cells.area.y),
            );
            if area.contains(pos) {
                frame.set_cursor_position(pos);
            }
        }
    }
}

/// A terminal's history and live screen as they were when copy mode began.
/// History rows are shared with the runtime, and only the rows being shown or
/// copied are decoded. Cursor and anchor use document coordinates.
pub struct Snapshot {
    pub area: Rect,
    screen: vt100::Screen,
    history: Vec<Arc<str>>,
    base: Mark,
    live: u16,
    initial: u16,
    pub top: u16,
}

impl Snapshot {
    pub fn capture(screen: &Screen, area: Rect, mark: Option<Mark>) -> Self {
        let parser = lock(screen);
        let screen = parser.screen();
        let history = &parser.callbacks().history;
        let keep = if screen.alternate_screen() {
            0
        } else {
            u16::MAX - screen.size().0.get()
        };
        let rows = history.freeze_rows(usize::from(keep));
        let base = history.mark(history.count() - rows.len() as u64);
        let top = |mark| {
            let view = history.viewport(screen, area.height, mark);
            (rows.len().saturating_sub(view.history_offset()) as u16) + view.screen_top()
        };
        let live = top(None);
        let initial = top(mark);
        Self {
            area,
            screen: screen.clone(),
            history: rows,
            base,
            live,
            initial,
            top: initial,
        }
    }

    pub fn bounds(&self) -> Rect {
        let rows = self.history.len() as u16 + self.screen.size().0.get();
        Rect::new(0, 0, self.area.width, rows.max(self.area.height))
    }

    pub fn point(&self, pointer: Position) -> Position {
        Position::new(
            pointer.x.clamp(self.area.x, self.area.right() - 1) - self.area.x,
            self.top + (pointer.y.clamp(self.area.y, self.area.bottom() - 1) - self.area.y),
        )
    }

    fn max_top(&self) -> u16 {
        self.bounds().height - self.area.height
    }

    pub fn scroll(&mut self, step: i16) -> bool {
        let before = self.top;
        self.top = before.saturating_add_signed(step).min(self.max_top());
        self.top != before
    }

    pub fn reveal(&mut self, cursor: Position) {
        let top = cursor.y.saturating_sub(self.area.height - 1);
        self.top = self.top.clamp(top, cursor.y).min(self.max_top());
    }

    /// Keep a changed mouse-scroll position after releasing the selection.
    pub fn bookmark(&self) -> Option<Option<Mark>> {
        (self.top != self.initial)
            .then(|| (self.top != self.live).then(|| self.base.advance(self.top)))
    }

    fn cells(&self, from: u16, height: u16) -> Buffer {
        let area = Rect::new(0, from, self.area.width, height);
        let mut buffer = Buffer::empty(area);
        let kept = self.history.len() as u16;
        let older = kept.saturating_sub(from).min(height);
        let rows = self.history.iter().skip(usize::from(from)).map(Arc::as_ref);
        ui::draw_rows(
            &mut buffer,
            Rect {
                height: older,
                ..area
            },
            rows,
            false,
        );
        let screen_top = from.saturating_sub(kept);
        if older < height && screen_top < self.screen.size().0.get() {
            ui::draw_screen_at(
                &mut buffer,
                Rect {
                    y: from + older,
                    height: height - older,
                    ..area
                },
                &self.screen,
                false,
                screen_top,
            );
        }
        buffer
    }

    pub fn draw(&self, frame: &mut Frame, visual: &Visual) {
        let cells = self.cells(self.top, self.area.height);
        visual.draw_at(frame, &cells, Position::new(self.area.x, self.area.y));
    }

    pub fn text(&self, visual: &Visual) -> Option<String> {
        let anchor = visual.anchor?;
        let start = anchor.y.min(visual.cursor.y);
        let end = anchor
            .y
            .max(visual.cursor.y)
            .saturating_add(1)
            .min(self.bounds().height);
        let mut lines = Vec::new();
        // Keep memory proportional to a small viewport, not to the selection size.
        for from in (start..end).step_by(32) {
            visual.collect(&self.cells(from, (end - from).min(32)), &mut lines);
        }
        Some(lines.join("\n"))
    }
}

fn glyph_end(symbol: &str, x: u16, right: u16) -> u16 {
    x.saturating_add((symbol.width() as u16).max(1)).min(right)
}

/// OSC 52 writes to this viewer's clipboard, never to the server's desktop.
pub fn clipboard(text: &str) -> Vec<u8> {
    const B: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = b"\x1b]52;c;".to_vec();
    for c in text.as_bytes().chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i > c.len() {
                b'='
            } else {
                B[((n >> (18 - 6 * i)) & 63) as usize]
            });
        }
    }
    out.push(7);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn block_line_and_wide_cells() {
        let mut b = Buffer::empty(Rect::new(0, 0, 6, 2));
        b.set_string(0, 0, "ab猫d", Color::White);
        b.set_string(0, 1, "123456", Color::White);
        let mut v = Visual::new(Position::new(1, 0));
        v.select(true);
        v.cursor = Position::new(3, 1);
        assert_eq!(v.text(&b).unwrap(), "b猫\n234");
        v.select(false);
        v.select(false);
        assert_eq!(v.text(&b).unwrap(), "b猫d\n1234");
        assert!(v.cancel());
        assert!(v.text(&b).is_none());
        assert!(!v.cancel());
        assert_eq!(clipboard("ab"), b"\x1b]52;c;YWI=\x07");
    }

    #[test]
    fn selecting_the_second_half_of_a_wide_cell_highlights_the_glyph() {
        let mut b = Buffer::empty(Rect::new(0, 0, 6, 1));
        b.set_string(0, 0, "ab猫d", Color::White);
        let mut v = Visual::new(Position::new(3, 0));
        v.select(false);
        assert_eq!(v.text(&b).as_deref(), Some("猫"));
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(6, 1)).unwrap();
        let frame = t.draw(|f| v.draw(f, &b)).unwrap();
        assert_eq!(frame.buffer[(2, 0)].bg, Color::Blue);
    }
}
