//! Catalog-owned definitions. The event, not the activity, owns the ordered list.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::{Command, Stdio},
};

use crate::{
    agent::PiSession,
    decoration::valid_command,
    global::{check, children},
    kdl::node,
};
use ::kdl::KdlNode;

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Builtin(String),
    Script(String),
    // The value opts a command into the bundled Pi adapter.
    PiLastSession(BTreeMap<String, bool>),
}

#[derive(Clone, Copy)]
pub enum Payload<'a> {
    None,
    Notice(&'a crate::notification::Alert),
    PiSession {
        terminal: u64,
        report: &'a PiSession,
    },
}

impl Payload<'_> {
    pub fn pi_session(&self) -> Option<&PiSession> {
        match self {
            Self::PiSession { report, .. } => Some(report),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Activities {
    definitions: BTreeMap<String, Body>,
    routes: BTreeMap<String, Vec<String>>,
}

const BUILTINS: &[&str] = &["welcome", "vimcp", "notification", "git-status"];
const PI_BUILTIN: &str = "pi-last-session-by-pane";
const PI_ACTIVITY: &str = "PiLastSession";
pub const PI_EVENT: &str = "pi-session";
const EVENTS: &[&str] = &[
    "pane-created",
    "vimcp",
    "vimcp-block",
    "vimcp-terminal",
    "notice",
    PI_EVENT,
];

impl Default for Activities {
    fn default() -> Self {
        let mut activities = Self::previous_default();
        activities.add_pi_default();
        activities.add_git_default();
        activities
    }
}

impl Activities {
    fn previous_default() -> Self {
        let definitions = [
            ("Welcome", "welcome"),
            ("Vimcp", "vimcp"),
            ("Notification", "notification"),
        ]
        .into_iter()
        .map(|(name, kind)| (name.into(), Body::Builtin(kind.into())))
        .collect();
        let routes = [
            ("pane-created", "Welcome"),
            ("vimcp", "Vimcp"),
            ("vimcp-block", "Vimcp"),
            ("vimcp-terminal", "Vimcp"),
            ("notice", "Notification"),
        ]
        .into_iter()
        .map(|(event, name)| (event.into(), vec![name.into()]))
        .collect();
        Self {
            definitions,
            routes,
        }
    }

    fn add_git_default(&mut self) {
        self.definitions
            .insert("GitStatus".into(), Body::Builtin("git-status".into()));
        self.routes
            .entry("pane-created".into())
            .or_default()
            .push("GitStatus".into());
    }

    /// This ongoing activity also applies to panes restored from disk.
    pub fn tracks_git(&self) -> bool {
        self.handlers("pane-created")
            .any(|(_, body)| matches!(body, Body::Builtin(kind) if kind == "git-status"))
    }

    fn add_pi_default(&mut self) {
        self.definitions.insert(
            PI_ACTIVITY.into(),
            Body::PiLastSession(BTreeMap::from([("pi".into(), false)])),
        );
        self.routes
            .insert(PI_EVENT.into(), vec![PI_ACTIVITY.into()]);
    }

    fn pi_commands(&self) -> impl Iterator<Item = (&str, bool)> {
        self.handlers(PI_EVENT).flat_map(|(_, body)| {
            match body {
                Body::PiLastSession(commands) => Some(commands),
                _ => None,
            }
            .into_iter()
            .flatten()
            .map(|(name, &wrap)| (name.as_str(), wrap))
        })
    }

    pub fn tracks_pi(&self, command: &str) -> bool {
        self.pi_commands().any(|(name, _)| name == command)
    }

    pub fn pi_launchers(&self) -> BTreeSet<&str> {
        crate::agent::NAMES
            .into_iter()
            .chain(
                self.pi_commands()
                    .filter_map(|(name, wrap)| wrap.then_some(name)),
            )
            .collect()
    }

    /// A command that doesn't opt in can still report with its own adapter.
    pub fn warn_manual_pi_commands(&self) {
        let launchers = self.pi_launchers();
        for command in self
            .pi_commands()
            .map(|(name, _)| name)
            .collect::<BTreeSet<_>>()
        {
            if !launchers.contains(command) {
                eprintln!(
                    "warning: activity {PI_BUILTIN}: {command} has no automatic Pi adapter; \
                     leaving the command unchanged"
                );
            }
        }
    }
}

pub(crate) fn arg(n: &KdlNode) -> Result<&str, String> {
    n.get(0)
        .and_then(|v| v.as_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{} needs a name", n.name().value()))
}

impl Activities {
    pub fn handlers(&self, event: &str) -> impl Iterator<Item = (&str, &Body)> {
        self.routes
            .get(event)
            // Older catalogs already store their Vimcp route on disk.
            .or_else(|| {
                (event == "vimcp-terminal")
                    .then(|| self.routes.get("vimcp"))
                    .flatten()
            })
            .into_iter()
            .flatten()
            .filter_map(|name| Some((name.as_str(), self.definitions.get(name)?)))
    }
    pub fn encode(&self) -> KdlNode {
        let mut block = node("activities");
        for (name, body) in &self.definitions {
            let definition = node("activity").arg(name.as_str());
            let definition = match body {
                Body::Builtin(s) => definition.prop("builtin", s.as_str()),
                Body::Script(s) => definition.prop("script", s.as_str()),
                Body::PiLastSession(commands) => commands.iter().fold(
                    definition.prop("builtin", PI_BUILTIN),
                    |n, (name, &wrap)| {
                        let command = node("command").arg(name.as_str());
                        n.child(
                            if wrap {
                                command.prop("adapter", "pi")
                            } else {
                                command
                            }
                            .0,
                        )
                    },
                ),
            };
            block = block.child(definition.0);
        }
        for (event, list) in &self.routes {
            let mut on = node("on").arg(event.as_str());
            for name in list {
                on = on.child(node("run").arg(name.as_str()).0);
            }
            block = block.child(on.0);
        }
        block.0
    }
    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "activities", &[], &["activity", "on"], 0)?;
        let mut definitions = BTreeMap::new();
        let mut routes = BTreeMap::new();
        for child in children(n) {
            let name = arg(child)?.to_string();
            if child.name().value() == "activity" {
                let builtin = child.get("builtin").and_then(|v| v.as_string());
                let script = child.get("script").and_then(|v| v.as_string());
                let commands: &[_] = if builtin == Some(PI_BUILTIN) {
                    &["command"]
                } else {
                    &[]
                };
                check(child, "activity", &["builtin", "script"], commands, 1)?;
                let body = match (builtin, script) {
                    (Some(PI_BUILTIN), None) if child.get("script").is_none() => {
                        let mut commands = BTreeMap::new();
                        for command in children(child) {
                            check(command, "command", &["adapter"], &[], 1)?;
                            let executable = arg(command)?;
                            let wrap = match command.get("adapter") {
                                None => false,
                                Some(value) if value.as_string() == Some("pi") => true,
                                Some(_) => {
                                    return Err(format!("activity {name}: adapter must be pi"));
                                }
                            };
                            if !valid_command(executable)
                                || commands.insert(executable.to_string(), wrap).is_some()
                            {
                                return Err(format!(
                                    "activity {name}: invalid or duplicate command name"
                                ));
                            }
                        }
                        if commands.is_empty() {
                            commands.insert("pi".into(), false);
                        }
                        Body::PiLastSession(commands)
                    }
                    (Some(kind), None)
                        if BUILTINS.contains(&kind) && child.get("script").is_none() =>
                    {
                        Body::Builtin(kind.into())
                    }
                    (None, Some(path)) if !path.is_empty() && child.get("builtin").is_none() => {
                        Body::Script(path.into())
                    }
                    _ => {
                        return Err(format!(
                            "activity {name}: expected one known builtin or a script path"
                        ));
                    }
                };
                if definitions.insert(name.clone(), body).is_some() {
                    return Err(format!("duplicate activity {name}"));
                }
            } else {
                check(child, "on", &[], &["run"], 1)?;
                if !EVENTS.contains(&name.as_str()) {
                    return Err(format!("unknown activity event {name}"));
                }
                let mut runs = Vec::new();
                for run in children(child) {
                    check(run, "run", &[], &[], 1)?;
                    runs.push(arg(run)?.to_string());
                }
                if routes.insert(name.clone(), runs).is_some() {
                    return Err(format!("duplicate on {name}"));
                }
            }
        }
        for name in routes.values().flatten() {
            if !definitions.contains_key(name) {
                return Err(format!("undefined activity {name}"));
            }
        }
        let mut activities = Self {
            definitions,
            routes,
        };
        // Add the new default to untouched catalogs. Leave custom and empty blocks alone.
        let mut previous = Self::previous_default();
        let mut with_pi = previous.clone();
        with_pi.add_pi_default();
        for _ in 0..2 {
            if activities == previous {
                activities.add_pi_default();
            }
            if activities == with_pi {
                activities.add_git_default();
                break;
            }
            previous.routes.remove("vimcp-terminal");
            with_pi.routes.remove("vimcp-terminal");
        }
        Ok(activities)
    }
}

/// Start in declaration order. Completion is independent of the coordinator loop.
/// No shell evaluation; the script must be an executable file.
pub fn launch(
    path: &str,
    catalog: &Path,
    config: &Path,
    event: &str,
    place: crate::state::Place,
    terminal: Option<u64>,
    pi_session: Option<&PiSession>,
) -> Result<(), String> {
    let base = catalog.parent().unwrap_or(Path::new("."));
    let file = if let Some(rest) = path.strip_prefix("~/") {
        std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest)
    } else {
        base.join(path)
    };
    let mut cmd = Command::new(&file);
    cmd.env("NUI_YALIJ_STATE", catalog)
        .env("NUI_YALIJ_CONFIG", config)
        .env("NUI_YALIJ_EVENT", event);
    for (name, value) in [
        (
            "NUI_YALIJ_SESSION",
            (place.session != 0).then_some(place.session),
        ),
        ("NUI_YALIJ_PANE", (place.uid != 0).then_some(place.uid)),
        ("NUI_YALIJ_TERMINAL", terminal),
    ] {
        if let Some(value) = value {
            cmd.env(name, value.to_string());
        } else {
            cmd.env_remove(name);
        }
    }
    if let Some(report) = pi_session {
        cmd.env("NUI_YALIJ_PI_COMMAND", &report.command)
            .env("NUI_YALIJ_PI_SESSION_ID", &report.id);
    } else {
        cmd.env_remove("NUI_YALIJ_PI_COMMAND")
            .env_remove("NUI_YALIJ_PI_SESSION_ID");
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("activity {}: {e}", file.display()))?;
    std::thread::spawn(move || match child.wait() {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("warning: activity {}: {status}", file.display()),
        Err(error) => eprintln!("warning: activity {}: {error}", file.display()),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routes_order_calls_not_definitions() {
        let text = "activities { on pane-created { run B; run A }; activity A builtin=welcome; activity B script=missing }";
        let doc: ::kdl::KdlDocument = text.parse().unwrap();
        let a = Activities::decode(&doc.nodes()[0]).unwrap();
        assert_eq!(
            a.handlers("pane-created")
                .map(|(n, _)| n)
                .collect::<Vec<_>>(),
            ["B", "A"]
        );
        assert_eq!(Activities::decode(&a.encode()).unwrap(), a);
        assert!(!a.tracks_pi("pi"));
    }

    #[test]
    fn only_untouched_defaults_gain_the_pi_route() {
        let mut old = Activities::previous_default();
        for had_terminal_route in [true, false] {
            if !had_terminal_route {
                old.routes.remove("vimcp-terminal");
            }
            let upgraded = Activities::decode(&old.encode()).unwrap();
            assert!(upgraded.tracks_pi("pi"));
            assert!(!upgraded.tracks_pi("noopi"));
            assert_eq!(Activities::decode(&upgraded.encode()).unwrap(), upgraded);
        }
        let empty = Activities::decode(&node("activities").0).unwrap();
        assert!(!empty.tracks_pi("pi"));
    }

    #[test]
    fn only_stock_routes_gain_the_git_watcher() {
        let mut previous = Activities::previous_default();
        previous.add_pi_default();
        assert_eq!(
            Activities::decode(&previous.encode()).unwrap(),
            Activities::default()
        );
        assert!(Activities::default().tracks_git());
        for text in ["activities", "activities { activity G builtin=git-status }"] {
            assert!(
                !Activities::decode(&text.parse().unwrap())
                    .unwrap()
                    .tracks_git()
            );
        }
        let custom = "activities { activity G builtin=git-status; on pane-created { run G } }";
        assert!(
            Activities::decode(&custom.parse().unwrap())
                .unwrap()
                .tracks_git()
        );
    }

    #[test]
    fn pi_commands_are_literal_and_belong_to_the_activity() {
        let text = "activities { activity Track builtin=pi-last-session-by-pane { command pi; command manual; command work-pi adapter=pi }; on pi-session { run Track } }";
        let decode = |text: &str| Activities::decode(&text.parse().unwrap());
        let a = decode(text).unwrap();
        assert!(a.tracks_pi("manual"));
        assert!(a.tracks_pi("work-pi"));
        assert!(!a.tracks_pi("other"));
        assert!(!a.pi_launchers().contains("manual"));
        assert!(a.pi_launchers().contains("work-pi"));
        let inactive = decode(&text.replace("; on pi-session { run Track }", "")).unwrap();
        assert!(!inactive.pi_launchers().contains("work-pi"));
        assert_eq!(Activities::decode(&a.encode()).unwrap(), a);
        for bad in ["../path", "-h", "pi -e", "$HOME"] {
            assert!(
                decode(&text.replace("command manual", &format!("command \"{bad}\""))).is_err()
            );
        }
        for bad in ["unknown", "#true"] {
            assert!(decode(&text.replace("adapter=pi", &format!("adapter={bad}"))).is_err());
        }
    }
}
