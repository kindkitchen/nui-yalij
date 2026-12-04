//! A container has session-wide terminals, a content surface, and terminals
//! owned by each main pane. The session owns all of their processes.
use std::collections::{BTreeMap, HashSet};

use ::kdl::KdlNode;
use serde::{Deserialize, Serialize};

use crate::{
    activity::arg,
    global::{check, children, optional_string, positive},
    kdl::{Node, node},
    state::{Nui, Operation, Session, Terminal},
};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Container {
    pub name: String,
    pub height: Option<u16>,
    pub width: Option<u16>,
    pub row: Row,
    /// None means not opened yet. An empty row stays empty until a tab is added.
    pub global: Option<Tabs>,
    pub local: BTreeMap<u64, Tabs>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Row {
    Global,
    #[default]
    Content,
    Local,
}

impl Row {
    pub const ALL: [Self; 3] = [Self::Global, Self::Content, Self::Local];

    pub fn name(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Content => "content",
            Self::Local => "local",
        }
    }

    pub fn step(self, delta: isize) -> Self {
        Self::ALL[(self as isize + delta).rem_euclid(3) as usize]
    }

    pub fn scope(self, pane: u64) -> Option<Scope> {
        match self {
            Self::Global => Some(Scope::Global),
            Self::Content => None,
            Self::Local => Some(Scope::Local(pane)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Global,
    Local(u64),
}

impl Scope {
    pub fn row(self) -> Row {
        match self {
            Self::Global => Row::Global,
            Self::Local(_) => Row::Local,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tabs {
    #[serde(with = "crate::state::one_based")]
    pub active: usize,
    pub tabs: Vec<Tab>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub name: String,
    pub terminal: u64,
    #[serde(default)]
    pub insert: bool,
}

impl Tabs {
    pub fn selected(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn index(&self, terminal: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.terminal == terminal)
    }

    pub fn step(&mut self, delta: isize) {
        if !self.tabs.is_empty() {
            self.active =
                (self.active as isize + delta).rem_euclid(self.tabs.len() as isize) as usize;
        }
    }

    pub fn reorder(&mut self, delta: isize) {
        let at = self.active.saturating_add_signed(delta);
        if at < self.tabs.len() {
            self.tabs.swap(self.active, at);
            self.active = at;
        }
    }

    pub fn move_here(&mut self, terminal: u64, before: bool) {
        if let Some(from) = self.index(terminal).filter(|from| *from != self.active) {
            let tab = self.tabs.remove(from);
            self.active = self.active - usize::from(from < self.active) + usize::from(!before);
            self.tabs.insert(self.active, tab);
        }
    }

    fn add(&mut self, terminal: u64) {
        let name = (self.tabs.len() + 1..)
            .map(|n| format!("terminal-{n}"))
            .find(|name| !self.tabs.iter().any(|tab| &tab.name == name))
            .unwrap();
        self.active = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(
            self.active,
            Tab {
                name,
                terminal,
                insert: false,
            },
        );
    }

    fn remove(&mut self, terminal: u64) -> bool {
        let Some(at) = self.index(terminal) else {
            return false;
        };
        self.tabs.remove(at);
        self.active =
            (self.active - usize::from(at < self.active)).min(self.tabs.len().saturating_sub(1));
        true
    }

    fn encode(&self, mut n: Node) -> KdlNode {
        if self.active != 0 {
            n = n.prop("active", self.active as i128 + 1);
        }
        for tab in &self.tabs {
            n = n.child(
                node("tab")
                    .arg(tab.name.as_str())
                    .prop("terminal", tab.terminal as i128)
                    .option("insert", tab.insert.then_some(true))
                    .0,
            );
        }
        n.0
    }

    fn decode(n: &KdlNode, row: &str, args: usize) -> Result<Self, String> {
        check(n, row, &["active"], &["tab"], args)?;
        let active = n
            .get("active")
            .map(|v| positive(Some(v), "active"))
            .transpose()?
            .unwrap_or(1) as usize
            - 1;
        let tabs = children(n)
            .iter()
            .map(|tab| {
                check(tab, "tab", &["terminal", "insert"], &[], 1)?;
                Ok(Tab {
                    name: arg(tab)?.into(),
                    terminal: positive(tab.get("terminal"), "terminal")?,
                    insert: tab
                        .get("insert")
                        .map(|v| v.as_bool().ok_or("insert must be boolean"))
                        .transpose()?
                        .unwrap_or(false),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self { active, tabs })
    }
}

impl Container {
    pub fn tabs(&self, scope: Scope) -> Option<&Tabs> {
        match scope {
            Scope::Global => self.global.as_ref(),
            Scope::Local(pane) => self.local.get(&pane),
        }
    }

    pub fn tabs_mut(&mut self, scope: Scope) -> Option<&mut Tabs> {
        match scope {
            Scope::Global => self.global.as_mut(),
            Scope::Local(pane) => self.local.get_mut(&pane),
        }
    }

    pub fn all_tabs(&self) -> impl Iterator<Item = (Scope, &Tab)> {
        self.global
            .iter()
            .map(|tabs| (Scope::Global, tabs))
            .chain(
                self.local
                    .iter()
                    .map(|(&pane, tabs)| (Scope::Local(pane), tabs)),
            )
            .flat_map(|(scope, tabs)| tabs.tabs.iter().map(move |tab| (scope, tab)))
    }

    fn rows_mut(&mut self) -> impl Iterator<Item = &mut Tabs> {
        self.global.iter_mut().chain(self.local.values_mut())
    }

    pub fn encode(&self) -> KdlNode {
        let mut n = node("container")
            .arg(self.name.as_str())
            .option("height", self.height.map(i128::from))
            .option("width", self.width.map(i128::from))
            .option(
                "focus",
                (self.row != Row::Content).then_some(self.row.name()),
            );
        if let Some(tabs) = &self.global {
            n = n.child(tabs.encode(node("global")));
        }
        for (&pane, tabs) in &self.local {
            n = n.child(tabs.encode(node("local").arg(pane as i128)));
        }
        n.0
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(
            n,
            "container",
            &["height", "width", "focus"],
            &["global", "local"],
            1,
        )?;
        let percent = |key| {
            n.get(key)
                .map(|v| {
                    v.as_integer()
                        .filter(|n| (1..=100).contains(n))
                        .map(|n| n as u16)
                        .ok_or_else(|| format!("container {key} is a percentage from 1 to 100"))
                })
                .transpose()
        };
        let row = match optional_string(n.get("focus"), "container focus")? {
            Some(row) => Row::ALL
                .into_iter()
                .find(|r| r.name() == row)
                .ok_or("unknown container row")?,
            None => Row::Content,
        };
        let mut container = Self {
            name: arg(n)?.into(),
            height: percent("height")?,
            width: percent("width")?,
            row,
            ..Self::default()
        };
        for child in children(n) {
            if child.name().value() == "global" {
                if container
                    .global
                    .replace(Tabs::decode(child, "global", 0)?)
                    .is_some()
                {
                    return Err("duplicate global row".into());
                }
            } else {
                let tabs = Tabs::decode(child, "local", 1)?;
                let pane = positive(child.get(0), "pane placement")?;
                if container.local.insert(pane, tabs).is_some() {
                    return Err(format!("duplicate local row for pane {pane}"));
                }
            }
        }
        Ok(container)
    }
}

impl Session {
    pub fn container(&self, name: &str) -> Option<&Container> {
        self.containers.iter().find(|c| c.name == name)
    }

    pub fn container_mut(&mut self, name: &str) -> Option<&mut Container> {
        self.containers.iter_mut().find(|c| c.name == name)
    }

    pub fn need_container(&self, name: &str, pane: u64) -> bool {
        self.container(name)
            .is_none_or(|c| c.global.is_none() || !c.local.contains_key(&pane))
    }

    pub fn open_container(&mut self, name: &str, pane: u64, shell: &str) -> Result<(), String> {
        for scope in [Scope::Global, Scope::Local(pane)] {
            if self.container(name).and_then(|c| c.tabs(scope)).is_none() {
                self.add_tab(name, scope, shell)?;
            }
        }
        Ok(())
    }

    pub fn add_tab(&mut self, name: &str, scope: Scope, shell: &str) -> Result<u64, String> {
        let from = self
            .container(name)
            .and_then(|c| c.tabs(scope))
            .and_then(Tabs::selected)
            .and_then(|t| self.terminal(t.terminal))
            .and_then(|t| t.cwd.clone());
        let cwd = from.or_else(|| match scope {
            Scope::Global => Some("/".into()),
            Scope::Local(uid) => self
                .windows()
                .flat_map(|w| &w.panes)
                .find(|p| p.uid == uid)
                .and_then(|p| self.terminal(p.terminal))
                .and_then(|t| t.cwd.clone()),
        });
        // Tab targets outlive their list positions. Never reuse a removed tab's id.
        let terminal = self
            .terminals
            .iter()
            .map(|t| t.id)
            .max()
            .unwrap_or(0)
            .max(self.sequence)
            .checked_add(1)
            .ok_or("too many terminals")?;
        self.sequence = terminal;
        self.terminals.push(Terminal::new(terminal, shell, cwd));
        let at = self
            .containers
            .iter()
            .position(|c| c.name == name)
            .unwrap_or_else(|| {
                self.containers.push(Container {
                    name: name.into(),
                    ..Default::default()
                });
                self.containers.len() - 1
            });
        let c = &mut self.containers[at];
        let tabs = match scope {
            Scope::Global => c.global.get_or_insert_with(Tabs::default),
            Scope::Local(uid) => c.local.entry(uid).or_default(),
        };
        tabs.add(terminal);
        Ok(terminal)
    }

    pub fn remove_tab(&mut self, place: &TabPlace) {
        if self
            .container_mut(&place.container)
            .and_then(|c| c.tabs_mut(place.scope))
            .is_some_and(|tabs| tabs.remove(place.terminal))
        {
            self.terminals.retain(|t| t.id != place.terminal);
        }
    }

    pub(crate) fn prune_local_rows(&mut self) {
        if self.containers.iter().all(|c| c.local.is_empty()) {
            return;
        }
        let panes: HashSet<_> = self
            .windows()
            .flat_map(|w| &w.panes)
            .map(|p| p.uid)
            .collect();
        let mut removed = HashSet::new();
        for c in &mut self.containers {
            c.local.retain(|uid, tabs| {
                if panes.contains(uid) {
                    return true;
                }
                removed.extend(tabs.tabs.iter().map(|tab| tab.terminal));
                false
            });
        }
        if !removed.is_empty() {
            let shown = self.shown();
            self.terminals
                .retain(|t| !removed.contains(&t.id) || shown.contains(&t.id));
        }
    }

    pub(crate) fn normalize_containers(&mut self) -> Result<(), String> {
        self.prune_local_rows();
        let mut names = HashSet::new();
        let mut used: HashSet<_> = self
            .windows()
            .flat_map(|w| &w.panes)
            .map(|p| p.terminal)
            .collect();
        let known: HashSet<_> = self.terminals.iter().map(|t| t.id).collect();
        for c in &mut self.containers {
            if c.name.trim().is_empty() || !names.insert(c.name.clone()) {
                return Err("containers need unique names".into());
            }
            if [c.height, c.width]
                .into_iter()
                .flatten()
                .any(|n| !(1..=100).contains(&n))
            {
                return Err(format!(
                    "container {}: height or width is a percentage from 1 to 100",
                    c.name
                ));
            }
            for tabs in c.rows_mut() {
                tabs.active = tabs.active.min(tabs.tabs.len().saturating_sub(1));
                for tab in &tabs.tabs {
                    if tab.name.trim().is_empty()
                        || tab.terminal == 0
                        || !known.contains(&tab.terminal)
                        || !used.insert(tab.terminal)
                    {
                        return Err(format!(
                            "tab {} needs a name and a terminal of its own in the session",
                            tab.name
                        ));
                    }
                    self.sequence = self.sequence.max(tab.terminal);
                }
            }
        }
        Ok(())
    }
}

/// Stable address: reordering panes and tabs cannot change where this points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabPlace {
    pub session: u64,
    pub container: String,
    pub scope: Scope,
    pub terminal: u64,
}

impl TabPlace {
    pub fn matches(&self, session: u64, container: &str, scope: Scope) -> bool {
        self.session == session && self.container == container && self.scope == scope
    }

    pub fn resolve<'a>(&self, nui: &'a Nui) -> Option<(usize, &'a Tab)> {
        let session = nui.sessions.iter().position(|s| s.id == self.session)?;
        let tabs = nui.sessions[session]
            .container(&self.container)?
            .tabs(self.scope)?;
        Some((session, &tabs.tabs[tabs.index(self.terminal)?]))
    }

    fn node(&self, name: &str) -> Node {
        let pane = match self.scope {
            Scope::Global => None,
            Scope::Local(uid) => Some(uid as i128),
        };
        node(name)
            .arg(self.container.as_str())
            .prop("session", self.session as i128)
            .prop("terminal", self.terminal as i128)
            .option("pane", pane)
    }

    fn read(n: &KdlNode) -> Result<Self, String> {
        Ok(Self {
            session: positive(n.get("session"), "session")?,
            container: arg(n)?.into(),
            scope: n
                .get("pane")
                .map(|v| positive(Some(v), "pane placement").map(Scope::Local))
                .transpose()?
                .unwrap_or(Scope::Global),
            terminal: positive(n.get("terminal"), "terminal")?,
        })
    }

    pub fn encode(&self) -> KdlNode {
        self.node("tab-cut").0
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "tab-cut", &["session", "pane", "terminal"], &[], 1)?;
        Self::read(n)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    pub target: TabPlace,
    pub operation: Operation,
    pub caret: Option<usize>,
}

impl Prompt {
    pub fn encode(&self) -> KdlNode {
        let (kind, input) = match &self.operation {
            Operation::Create { input } => ("create", Some(input.as_str())),
            Operation::Rename { input } => ("rename", Some(input.as_str())),
            Operation::Remove => ("remove", None),
            Operation::Stop => ("stop", None),
        };
        self.target
            .node("tab-prompt")
            .prop("kind", kind)
            .option("input", input)
            .option("caret", self.caret.map(|p| p as i128 + 1))
            .0
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(
            n,
            "tab-prompt",
            &["session", "pane", "terminal", "kind", "input", "caret"],
            &[],
            1,
        )?;
        let target = TabPlace::read(n)?;
        let input = optional_string(n.get("input"), "tab name")?.unwrap_or_default();
        let operation = match n.get("kind").and_then(|v| v.as_string()) {
            Some("create") => Operation::Create { input },
            Some("rename") => Operation::Rename { input },
            Some("remove") => Operation::Remove,
            Some("stop") => Operation::Stop,
            _ => return Err("unknown tab operation".into()),
        };
        let caret = n
            .get("caret")
            .map(|v| positive(Some(v), "caret").map(|p| p as usize - 1))
            .transpose()?;
        Ok(Self {
            target,
            operation,
            caret,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        session,
        state::{Level, Location, tests::sample},
    };

    #[test]
    fn rows_follow_the_session_and_stable_pane_placements() {
        let mut nui = sample();
        nui.normalize().unwrap();
        let session = &mut nui.sessions[0];
        let first = session.active_pane().unwrap().uid;
        let mirror = session.workspaces[0].windows[0].panes[1].uid;
        session.terminals[0].cwd = Some("/pane".into());
        session.open_container("top", first, "sh").unwrap();
        session.open_container("top", mirror, "sh").unwrap();
        let c = session.container("top").unwrap();
        let global = c.tabs(Scope::Global).unwrap().selected().unwrap().terminal;
        let a = c
            .tabs(Scope::Local(first))
            .unwrap()
            .selected()
            .unwrap()
            .terminal;
        let b = c
            .tabs(Scope::Local(mirror))
            .unwrap()
            .selected()
            .unwrap()
            .terminal;
        assert_ne!(a, b);
        assert_eq!(session.terminal(global).unwrap().cwd.as_deref(), Some("/"));
        assert_eq!(session.terminal(a).unwrap().cwd.as_deref(), Some("/pane"));
        assert_eq!(session.terminal(b).unwrap().cwd.as_deref(), Some("/pane"));

        let added = session.add_tab("top", Scope::Global, "sh").unwrap();
        let c = session.container_mut("top").unwrap();
        c.row = Row::Global;
        let tabs = c.tabs_mut(Scope::Global).unwrap();
        tabs.tabs[tabs.active].insert = true;
        assert_eq!(tabs.selected().unwrap().terminal, added);
        let id = session.id;
        let text = crate::kdl::encode_session(session);
        assert_eq!(session::decode(&text, id).unwrap(), *session);

        nui.remove(Level::Pane, Location::default());
        let session = &nui.sessions[0];
        assert!(!session.container("top").unwrap().local.contains_key(&first));
        assert!(session.terminal(a).is_none());
        for kept in [1, global, b, added] {
            assert!(session.terminal(kept).is_some());
        }
    }

    #[test]
    fn empty_rows_stay_empty_and_deleted_ids_are_not_reused() {
        let mut nui = sample();
        nui.normalize().unwrap();
        let session = &mut nui.sessions[0];
        let pane = session.active_pane().unwrap().uid;
        session.open_container("left", pane, "sh").unwrap();
        let scope = Scope::Local(pane);
        let terminal = session
            .container("left")
            .unwrap()
            .tabs(scope)
            .unwrap()
            .selected()
            .unwrap()
            .terminal;
        session.remove_tab(&TabPlace {
            session: session.id,
            container: "left".into(),
            scope,
            terminal,
        });
        let text = crate::kdl::encode_session(session);
        let mut session = session::decode(&text, session.id).unwrap();
        session.open_container("left", pane, "sh").unwrap();
        assert!(
            session
                .container("left")
                .unwrap()
                .tabs(scope)
                .unwrap()
                .tabs
                .is_empty()
        );
        assert_ne!(session.add_tab("left", scope, "sh").unwrap(), terminal);
    }
}
