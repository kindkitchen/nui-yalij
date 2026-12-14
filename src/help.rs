//! Search the actual decorated shortcuts without sending input to the surface underneath.
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

use crate::{decoration::Decoration, keys, line_input, ui::display_key};

#[derive(Default)]
pub struct Popup {
    query: String,
    caret: Option<usize>,
    editing: bool,
    first: usize,
}

impl Popup {
    /// False closes the popup; all other keys belong to help.
    pub fn key(&mut self, key: &KeyEvent, d: &Decoration) -> bool {
        if key.kind == KeyEventKind::Release {
            return true;
        }
        let notation = keys::notation(key).unwrap_or_default();
        if notation == "esc" || (!self.editing && d.binds("help", &notation)) {
            return false;
        }
        if self.editing {
            if notation == "enter" {
                self.editing = false;
            } else if line_input::key(&mut self.query, &mut self.caret, key) {
                self.first = 0;
            }
        } else if notation == "/" {
            self.editing = true;
        } else if key.modifiers == KeyModifiers::NONE {
            let delta = match key.code {
                KeyCode::Up | KeyCode::Char('k') => -1,
                KeyCode::Down | KeyCode::Char('j') => 1,
                KeyCode::PageUp => -10,
                KeyCode::PageDown => 10,
                KeyCode::Home => isize::MIN,
                KeyCode::End => isize::MAX,
                _ => 0,
            };
            self.first = self
                .first
                .saturating_add_signed(delta)
                .min(self.rows(d).len().saturating_sub(1));
        }
        true
    }

    pub fn paste(&mut self, text: &str) {
        if self.editing && line_input::insert(&mut self.query, &mut self.caret, text) {
            self.first = 0;
        }
    }

    fn rows(&self, d: &Decoration) -> Vec<(String, String)> {
        let terms = self.query.to_lowercase();
        let mut rows: Vec<_> = d
            .bindings()
            .filter(|(_, keys)| !keys.is_empty())
            .map(|(action, keys)| {
                let mut keys = keys
                    .iter()
                    .map(|k| display_key(k))
                    .collect::<Vec<_>>()
                    .join(" / ");
                if action == "split-merge" {
                    keys.push_str(" then Enter");
                }
                (keys, description(action))
            })
            .collect();
        let prefix = d.hint("split");
        if prefix != "unbound" {
            let prefix = display_key(prefix);
            for (key, action) in [
                ("s / v", "Split top/bottom or left/right"),
                ("h / j / k / l", "Focus the pane left / down / up / right"),
                ("r / x", "Rename / close the focused pane"),
                ("y", "Copy and show this pane's saved Pi session"),
            ] {
                rows.push((format!("{prefix} then {key}"), action.into()));
            }
        }
        rows.push(("Click a pane frame".into(), "Focus its pane".into()));
        rows.push((
            display_key(keys::PASSTHROUGH_KEY),
            "Toggle keyboard pass-through".into(),
        ));
        let chord = display_key(keys::NORMAL_KEY);
        if d.gestures.double_escape_ms != 0 {
            rows.push((format!("{chord} twice"), "Open navigation".into()));
        }
        if d.gestures.hold_escape_ms != 0 {
            rows.push((
                format!("Hold {chord}"),
                "Open navigation from the main pane".into(),
            ));
        }
        rows.push(("Drag a border".into(), "Resize a split or container".into()));
        rows.push((
            "Drag across text".into(),
            "Select and copy terminal output".into(),
        ));
        rows.retain(|(key, label)| {
            let text = format!("{key} {label}").to_lowercase();
            terms.split_whitespace().all(|word| text.contains(word))
        });
        rows
    }

    pub fn draw(&self, frame: &mut Frame, d: &Decoration) {
        let screen = frame.area();
        let w = screen.width.min(78);
        let h = screen.height.min(26);
        if w < 4 || h < 4 {
            return;
        }
        let area = Rect::new(
            screen.x + (screen.width - w) / 2,
            screen.y + (screen.height - h) / 2,
            w,
            h,
        );
        let block = Block::bordered()
            .title(" Shortcut help ")
            .title_bottom(" /: search · ↑↓: scroll · Esc: close ")
            .border_style(Style::new().fg(d.theme.accent));
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let (query, caret) =
            line_input::view(&self.query, self.caret, inner.width.saturating_sub(2));
        frame.buffer_mut().set_stringn(
            inner.x,
            inner.y,
            format!("/ {query}"),
            usize::from(inner.width),
            d.theme.active,
        );
        if self.editing && inner.width > 2 {
            frame.set_cursor_position(Position::new(inner.x + 2 + caret, inner.y));
        }
        let list = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
        let height = usize::from(list.height);
        let rows = self.rows(d);
        let start = self.first.min(rows.len().saturating_sub(height));
        let lines: Vec<_> = if rows.is_empty() {
            vec![Line::styled("No matching shortcuts", d.theme.muted)]
        } else {
            rows.iter()
                .skip(start)
                .take(height)
                .map(|(key, label)| {
                    Line::from(vec![
                        Span::styled(
                            key,
                            Style::new().fg(d.theme.accent).add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("  "),
                        Span::raw(label),
                    ])
                })
                .collect()
        };
        frame.render_widget(Paragraph::new(lines), list);
    }
}

fn description(action: &str) -> String {
    let label = match action {
        "edit-config" => "Edit settings",
        "global-search" => "Search panes and output",
        "help" => "Show searchable shortcut help",
        "normal" => "Leave Insert mode in a terminal",
        "send-escape" => "Send Escape to the program in the main pane",
        "insert" => "Enter Insert mode in a terminal",
        "split" => "Open pane commands",
        "split-fullscreen" => "Toggle fullscreen for the focused split pane",
        "split-detach" => "Detach the pane from its split group",
        "split-merge" => "Merge a pane into a split in native navigation",
        "scroll-up" => "Scroll terminal history up a page",
        "scroll-down" => "Scroll terminal history down a page",
        "direct-nav" => "Open native navigation fullscreen",
        "direct-files" => "Open file navigation fullscreen",
        "direct-ls-all" => "Open LsAll fullscreen (all panes or frames)",
        "direct-visits" => "Open visits fullscreen",
        "panel" => "Toggle navigation container",
        "visits" => "Toggle visits container",
        "restart" => "Restart a stopped terminal",
        "enter" => "Enter pane or confirm",
        "back" => "Go back or cancel",
        "search" => "Search navigation",
        "vimcp" => "Freeze screen for copy",
        "vimcp-block" => "Freeze screen and select a rectangle",
        "vimcp-terminal" => "Copy from the terminal and its history",
        "detach" => "Disconnect this viewer",
        "quit" => "Shut down the whole catalog",
        _ => {
            if let Some(name) = action.strip_prefix("container:") {
                return format!("Toggle {name} container");
            }
            return action.replace('-', " ");
        }
    };
    label.into()
}
