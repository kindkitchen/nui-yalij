//! Transient, per-viewer notification. Source identity, not screen coordinates, selects a pane.
use crate::state::Place;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};
use std::time::{Duration, Instant};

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
    pub alert: Alert,
    pub source: Option<Place>,
    pub expires: Instant,
}
impl Toast {
    pub fn new(alert: Alert, source: Option<Place>) -> Self {
        Self {
            alert,
            source,
            expires: Instant::now() + Duration::from_secs(2),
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
        let block = Block::bordered()
            .title(format!(" {} ", a.title))
            .border_style(if a.error { Color::Red } else { Color::Cyan });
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
