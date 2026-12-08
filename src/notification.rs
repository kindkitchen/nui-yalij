//! Transient, per-viewer notification. Source identity, not screen coordinates, selects a pane.
use crate::{decoration::Decoration, state::Place};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const MAX_WAITING: usize = 8;
const MAX_RECENT: usize = 50;
const COMPLETION: Duration = Duration::from_secs(8);
const NOTICE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Notices {
    current: Option<Toast>,
    waiting: VecDeque<(Alert, Option<Place>)>,
    recent: VecDeque<(Alert, Option<Place>)>,
    selected: usize,
}

impl Notices {
    pub fn push(&mut self, alert: Alert, source: Option<Place>) {
        self.recent.push_front((alert.clone(), source));
        self.recent.truncate(MAX_RECENT);
        if self.selected > 0 {
            self.selected = (self.selected + 1).min(self.recent.len() - 1);
        }
        if self.current.is_none() {
            self.current = Some(Toast::new(alert, source, Instant::now()));
        } else {
            if self.waiting.len() == MAX_WAITING {
                self.waiting.pop_front();
            }
            self.waiting.push_back((alert, source));
        }
    }

    pub fn step(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.recent.len().saturating_sub(1));
    }

    pub fn source(&self) -> Option<Place> {
        self.recent
            .get(self.selected)
            .and_then(|(_, source)| *source)
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, d: &Decoration, active: bool) {
        let header = format!(" Notifications · {} ", self.recent.len());
        let mut lines = vec![Line::styled(
            header,
            Style::default()
                .fg(d.theme.accent)
                .add_modifier(Modifier::BOLD),
        )];
        if self.recent.is_empty() {
            lines.push(Line::styled(" No notifications yet", d.theme.muted));
        } else {
            let details = if area.height >= 8 { 3 } else { 0 };
            let count = usize::from(area.height.saturating_sub(1 + details));
            let first = self.selected.saturating_add(1).saturating_sub(count);
            for (i, (alert, _)) in self.recent.iter().enumerate().skip(first).take(count) {
                let tag = Span::styled(
                    format!(" {} ", alert.title),
                    if alert.error {
                        d.theme.error
                    } else {
                        d.theme.accent
                    },
                );
                let answer = Span::raw(&alert.text);
                let mut row = Line::from(vec![tag, answer]);
                if active && i == self.selected {
                    row = row.style(Style::new().add_modifier(Modifier::REVERSED));
                }
                lines.push(row);
            }
            if details > 0
                && let Some((alert, source)) = self.recent.get(self.selected)
            {
                lines.resize(usize::from(area.height - details), Line::default());
                lines.push(Line::styled(
                    alert.user.as_deref().unwrap_or_default(),
                    Color::Blue,
                ));
                lines.push(Line::styled(
                    &alert.text,
                    if alert.error {
                        d.theme.error
                    } else {
                        Color::Green
                    },
                ));
                let mut hint = format!(" {} / {} browse", d.hint("previous"), d.hint("next"));
                if source.is_some() {
                    hint.push_str(&format!(" · {} focus pane", d.hint("enter")));
                }
                lines.push(Line::styled(hint, d.theme.muted));
            }
        }
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(lines), area);
    }

    pub fn current(&self) -> Option<&Toast> {
        self.current.as_ref()
    }

    pub fn dismiss(&mut self) {
        self.advance(Instant::now());
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        if self.current.as_ref().is_some_and(|t| t.expires <= now) {
            self.advance(now);
            true
        } else {
            false
        }
    }

    fn advance(&mut self, now: Instant) {
        self.current = self
            .waiting
            .pop_front()
            .map(|(alert, source)| Toast::new(alert, source, now));
    }
}

#[derive(Clone, Debug)]
pub struct Alert {
    pub title: String,
    pub error: bool,
    pub user: Option<String>,
    pub text: String,
}
impl Alert {
    pub fn warning(text: &str) -> Self {
        Self {
            title: "Warning".into(),
            error: true,
            user: None,
            text: crate::agent::excerpt(text),
        }
    }
}
pub struct Toast {
    alert: Alert,
    pub source: Option<Place>,
    pub expires: Instant,
}
impl Toast {
    fn new(alert: Alert, source: Option<Place>, now: Instant) -> Self {
        let duration = if alert.user.is_some() {
            COMPLETION
        } else {
            NOTICE
        };
        Self {
            alert,
            source,
            expires: now + duration,
        }
    }
    pub fn area(&self, screen: Rect) -> Rect {
        let w = screen.width.min(72);
        let h = screen
            .height
            .min(if self.alert.user.is_some() { 4 } else { 3 });
        Rect::new(screen.right() - w, screen.y, w, h)
    }
    pub fn draw(&self, frame: &mut Frame) {
        let a = &self.alert;
        let area = self.area(frame.area());
        let mut block = Block::bordered()
            .title(format!(" {} ", a.title))
            .border_style(if a.error { Color::Red } else { Color::Cyan });
        if self.source.is_some() && area.width >= 32 {
            block = block.title(Line::from(" click to focus ").right_aligned());
        }
        frame.render_widget(Clear, area);
        let mut lines = Vec::new();
        if let Some(user) = &a.user {
            lines.push(Line::styled(user.as_str(), Color::Blue));
        }
        lines.push(Line::styled(
            a.text.as_str(),
            if a.user.is_some() {
                Style::new().fg(Color::Green)
            } else {
                Style::new()
            },
        ));
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_has_eight_seconds_even_after_waiting() {
        let mut notices = Notices::default();
        notices.push(Alert::warning("first"), None);
        let when = notices.current().unwrap().expires;
        let place = Place { session: 1, uid: 2 };
        notices.push(
            Alert {
                title: "Noopi".into(),
                user: Some("prompt".into()),
                text: "answer".into(),
                error: false,
            },
            Some(place),
        );
        assert!(notices.expire(when));
        assert_eq!(notices.current().unwrap().source, Some(place));
        assert!(!notices.expire(when + Duration::from_secs(7)));
        assert!(notices.expire(when + Duration::from_secs(8)));
        assert!(notices.current().is_none());
    }
}
