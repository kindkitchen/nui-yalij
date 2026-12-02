//! Transient, per-viewer notification. Source identity, not screen coordinates, selects a pane.
use crate::state::Place;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const MAX_WAITING: usize = 8;
const COMPLETION: Duration = Duration::from_secs(8);
const NOTICE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Notices {
    current: Option<Toast>,
    waiting: VecDeque<(Alert, Option<Place>)>,
}

impl Notices {
    pub fn push(&mut self, alert: Alert, source: Option<Place>) {
        if self.current.is_none() {
            self.current = Some(Toast::new(alert, source, Instant::now()));
        } else {
            if self.waiting.len() == MAX_WAITING {
                self.waiting.pop_front();
            }
            self.waiting.push_back((alert, source));
        }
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
