//! A program adapter translates messages from its own terminal into typed facts/events.
//! No adapter can choose a destination pane, run a command, or inject terminal escapes.
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub provider: &'static str,
    pub event: Event,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Start,
    End,
    Answer {
        error: bool,
        user: String,
        answer: String,
    },
}

trait Adapter {
    fn name(&self) -> &'static str;
    fn read(&self, data: &[u8]) -> Option<Event>;
}
struct Pi;
impl Adapter for Pi {
    fn name(&self) -> &'static str {
        "pi"
    }
    fn read(&self, data: &[u8]) -> Option<Event> {
        #[derive(Deserialize)]
        #[serde(tag = "event", rename_all = "lowercase")]
        enum Message {
            Start,
            End,
            Settled {
                error: bool,
                user: String,
                answer: String,
            },
        }
        Some(match serde_json::from_slice(data).ok()? {
            Message::Start => Event::Start,
            Message::End => Event::End,
            Message::Settled {
                error,
                user,
                answer,
            } => Event::Answer {
                error,
                user: excerpt(&user),
                answer: excerpt(&answer),
            },
        })
    }
}
pub fn excerpt(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .take(300)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
/// A named foreground executable is recognizable even without event support.
pub fn recognize(program: &str) -> Option<&'static str> {
    let name = program.rsplit('/').next()?;
    adapters()
        .into_iter()
        .find(|a| a.name() == name)
        .map(|a| a.name())
}

fn adapters() -> [&'static dyn Adapter; 1] {
    [&Pi]
}

pub fn read(provider: &[u8], data: &[u8]) -> Option<Signal> {
    if data.len() > 4096 {
        return None;
    }
    let a = adapters()
        .into_iter()
        .find(|a| a.name().as_bytes() == provider)?;
    Some(Signal {
        provider: a.name(),
        event: a.read(data)?,
    })
}
