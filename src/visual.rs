//! Screen-space selection. Only cursor/anchor are state; the captured cells are runtime data.
use crate::{global::check, kdl::node};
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
        let a = self.anchor?;
        let mut lines = Vec::new();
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
        Some(lines.join("\n"))
    }
    pub fn draw(&self, frame: &mut Frame, cells: &Buffer) {
        let area = frame.area().intersection(cells.area);
        let buffer = frame.buffer_mut();
        for y in area.y..area.bottom() {
            let mut x = area.x;
            while x < area.right() {
                let end = glyph_end(cells[(x, y)].symbol(), x, area.right());
                // A wide glyph is selected by either half, just as when copying.
                let selected = (x..end).any(|x| self.contains(Position::new(x, y)));
                let cursor = self.cursor.y == y && (x..end).contains(&self.cursor.x);
                for col in x..end {
                    let cell = &mut buffer[(col, y)];
                    cell.clone_from(&cells[(col, y)]);
                    if selected {
                        cell.set_bg(Color::Blue).set_fg(Color::White);
                        cell.modifier.remove(Modifier::REVERSED);
                    }
                    if cursor {
                        cell.modifier.insert(Modifier::REVERSED | Modifier::BOLD);
                    }
                }
                x = end;
            }
        }
        if area.contains(self.cursor) {
            frame.set_cursor_position(self.cursor);
        }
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
