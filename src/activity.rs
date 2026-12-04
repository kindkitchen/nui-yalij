//! Catalog-owned definitions. The event, not the activity, owns the ordered list.
use std::{
    collections::BTreeMap,
    path::Path,
    process::{Command, Stdio},
};

use crate::{
    global::{check, children},
    kdl::node,
};
use ::kdl::KdlNode;

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Builtin(String),
    Script(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Activities {
    definitions: BTreeMap<String, Body>,
    routes: BTreeMap<String, Vec<String>>,
}

const BUILTINS: &[&str] = &["welcome", "vimcp", "notification"];
const EVENTS: &[&str] = &[
    "pane-created",
    "vimcp",
    "vimcp-block",
    "vimcp-terminal",
    "notice",
];

impl Default for Activities {
    fn default() -> Self {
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
            let (field, value) = match body {
                Body::Builtin(s) => ("builtin", s),
                Body::Script(s) => ("script", s),
            };
            block = block.child(
                node("activity")
                    .arg(name.as_str())
                    .prop(field, value.as_str())
                    .0,
            );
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
                check(child, "activity", &["builtin", "script"], &[], 1)?;
                let body = match (child.get("builtin"), child.get("script")) {
                    (Some(v), None) if v.as_string().is_some_and(|s| BUILTINS.contains(&s)) => {
                        Body::Builtin(v.as_string().unwrap().into())
                    }
                    (None, Some(v)) if v.as_string().is_some_and(|s| !s.is_empty()) => {
                        Body::Script(v.as_string().unwrap().into())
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
        Ok(Self {
            definitions,
            routes,
        })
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
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("activity {}: {e}", file.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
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
    }
}
