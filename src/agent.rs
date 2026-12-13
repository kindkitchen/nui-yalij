//! A program adapter translates messages from its own terminal into typed facts/events.
//! No adapter can choose a destination pane, run a command, or inject terminal escapes.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiSession {
    pub command: String,
    pub id: String,
}

impl PiSession {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !crate::decoration::valid_command(&self.command) {
            return Err("invalid Pi command name");
        }
        let id = self.id.as_bytes();
        if id.len() > 255
            || !id.first().is_some_and(u8::is_ascii_alphanumeric)
            || !id.last().is_some_and(u8::is_ascii_alphanumeric)
            || !id
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(c))
        {
            return Err("invalid Pi session identifier");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Signal {
    Agent { provider: String, event: Event },
    PiSession(PiSession),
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
    #[serde(rename = "pi-session")]
    PiSession {
        id: String,
    },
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
    if [ ! -f "$dir/.pi-notify.ts" ] && [ -f "$real" ] && [ -x "$real" ] && [ ! "$real" -ef "$0" ]; then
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
    --resume|-r)
        # Pi's picker treats the next word as a message. Only reinterpret
        # a full generated session UUID, never a partial ID or ordinary prompt.
        hex='[0123456789abcdefABCDEF]'
        quad=$hex$hex$hex$hex
        uuid=$quad$quad-$quad-$quad-$quad-$quad$quad$quad
        case "$agent:${{2:-}}" in
            pi:$uuid|noopi:$uuid) shift; set -- --session "$@" ;;
        esac ;;
esac
for arg do
    case "$arg" in
        -ne|--no-extensions|*pi-notify.ts) exec "$real" "$@" ;;
        --) break ;;
    esac
done
if [ ! -r "$extension" ]; then
    printf '%s: warning: Pi adapter is not readable; running without it\n' "$agent" >&2
    exec "$real" "$@"
fi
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

pub fn read(provider: &[u8], data: &[u8]) -> Result<Signal, &'static str> {
    if data.len() > 4096 {
        return Err("Pi adapter report is too large");
    }
    let provider = std::str::from_utf8(provider)
        .ok()
        .filter(|name| crate::decoration::valid_command(name))
        .ok_or("invalid Pi command name")?;
    let event = match serde_json::from_slice(data).map_err(|_| "invalid Pi adapter report")? {
        Message::PiSession { id } => {
            let report = PiSession {
                command: provider.into(),
                id,
            };
            report.validate()?;
            return Ok(Signal::PiSession(report));
        }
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
    Ok(Signal::Agent {
        provider: provider.into(),
        event,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_reports_accept_an_identifier_not_a_path_or_terminal_string() {
        let report = |provider: &[u8], id: &str| {
            let message = serde_json::json!({ "event": "pi-session", "id": id });
            read(provider, &serde_json::to_vec(&message).unwrap())
        };
        assert_eq!(
            report(b"custom-pi", "test.01_abc-2"),
            Ok(Signal::PiSession(PiSession {
                command: "custom-pi".into(),
                id: "test.01_abc-2".into(),
            }))
        );
        for bad in [
            "",
            "-leading",
            "leading-",
            "space space",
            "../path",
            "control\x1b",
            "🦀",
        ] {
            assert_eq!(report(b"pi", bad), Err("invalid Pi session identifier"));
        }
        assert!(report(b"pi", &"a".repeat(256)).is_err());
        assert_eq!(report(b"pi;other", "abc"), Err("invalid Pi command name"));
        assert!(read(b"pi", br#"{"event":"pi-session","id":9}"#).is_err());
    }
}
