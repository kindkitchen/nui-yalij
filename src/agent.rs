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

pub const NAMES: [&str; 2] = ["pi", "noopi"];
pub const EXTENSION: &str = include_str!("../plugins/pi-notify.ts");
pub const EXTENSION_FILE: &str = ".pi-notify.ts";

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

/// A session-owned launcher. Resolve the real program at invocation, after
/// the user's shell had a chance to set its path. Skip other sessions' shims.
pub fn launcher(provider: &str, extension: &str) -> String {
    format!(
        r#"#!/bin/sh
# nui-yalij: load the bundled notice adapter, without changing Pi settings.
agent='{provider}'
extension='{extension}'
remaining="$PATH"
while :; do
    dir=${{remaining%%:*}}
    dir=${{dir:-.}}
    real="$dir/$agent"
    if [ ! -f "$dir/.pi-notify.ts" ] && [ -f "$real" ] && [ -x "$real" ]; then
        break
    fi
    case "$remaining" in
        *:*) remaining=${{remaining#*:}} ;;
        *) printf '%s: command not found\n' "$agent" >&2; exit 127 ;;
    esac
done
if [ ! -t 1 ] || [ -z "${{NUI_YALIJ_TERMINAL:-}}" ]; then
    exec "$real" "$@"
fi
case "${{1:-}}" in
    auth|config|install|list|mcp|remove|uninstall|update|-h|--help|-v|--version)
        exec "$real" "$@" ;;
esac
for arg do
    case "$arg" in
        -ne|--no-extensions|*pi-notify.ts) exec "$real" "$@" ;;
        --) break ;;
    esac
done
NUI_YALIJ_AGENT="$agent" exec "$real" -e "$extension" "$@"
"#
    )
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
    NAMES.into_iter().find(|known| *known == name)
}

pub fn read(provider: &[u8], data: &[u8]) -> Option<Signal> {
    if data.len() > 4096 {
        return None;
    }
    let provider = NAMES.into_iter().find(|name| name.as_bytes() == provider)?;
    let event = match serde_json::from_slice(data).ok()? {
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
    };
    Some(Signal { provider, event })
}
