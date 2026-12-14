//! One live navigation projection; other tabs keep their own cursors and prompts.
use ::kdl::KdlNode;

use crate::{
    global::{check, children, optional_string, positive},
    kdl::{self, node},
    state::{Level, Navigation, Nui, Place, StateRepresentation},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Tabs {
    active: usize,
    slots: Vec<Option<Tab>>,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            active: 0,
            slots: vec![None],
        }
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    New,
    Close,
    Previous,
    Next,
}

impl Action {
    pub const KEYS: [(&'static str, Self); 4] = [
        ("nav-new-tab", Self::New),
        ("nav-close-tab", Self::Close),
        ("nav-previous-tab", Self::Previous),
        ("nav-next-tab", Self::Next),
    ];
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    nav: Navigation,
    session: u64,
    window: Option<u64>,
    pane: Option<u64>,
    representation: StateRepresentation,
    nav_list: super::ls_all::Settings,
    message: Option<String>,
}

impl Tab {
    pub fn capture(nui: &Nui) -> Option<Self> {
        Self::at(nui, nui.navigation.clone()?, nui.message.clone())
    }

    pub fn arrival(nui: &Nui) -> Option<Self> {
        Self::at(nui, super::at_pane(nui.location()?), None)
    }

    fn at(nui: &Nui, nav: Navigation, message: Option<String>) -> Option<Self> {
        let session = nui.sessions.get(nav.cursor.session)?.id;
        let window = nui.window(nav.cursor).map(|w| w.uid);
        let pane = nui.pane(nav.cursor).map(|p| p.uid);
        Some(Self {
            nav,
            session,
            window,
            pane,
            representation: nui.representation,
            nav_list: nui.nav_list,
            message,
        })
    }

    pub fn restore(self, nui: &mut Nui) {
        let Self {
            mut nav,
            session,
            window,
            pane,
            representation,
            nav_list,
            message,
        } = self;
        let mut at = nav.cursor;
        let mut valid = false;
        if let Some(index) = nui.sessions.iter().position(|s| s.id == session) {
            at.session = index;
            valid = nav.focus == Level::Session;
            if let Some(found) =
                window.and_then(|uid| Place { session, uid }.resolve(nui, Level::Window))
                && (nav.focus >= Level::Window || found.workspace == at.workspace)
            {
                valid |= nav.focus == Level::Workspace || nav.focus == Level::Window;
                (at.workspace, at.window) = (found.workspace, found.window);
                if let Some(p) = nui
                    .window(at)
                    .and_then(|w| w.panes.iter().position(|p| Some(p.uid) == pane))
                {
                    at.pane = p;
                    valid = true;
                }
            }
        } else if let Some(active) = nui.location() {
            at = active;
        }
        // Never follow a cut pane out of the source window. A gone target
        // leaves the cursor on its old slot, clamped by the projection.
        if !valid {
            nav.folder = None;
            if nav.operation.take().is_some() {
                nav.caret = None;
            }
        }
        nav.cursor = at;
        nui.navigation = Some(nav);
        nui.representation = representation;
        nui.nav_list = nav_list;
        nui.message = message;
    }

    fn encode(&self) -> KdlNode {
        let mut nav = self.nav.clone();
        nav.cursor.session = self.session as usize - 1;
        let mut out = node("tab")
            .option("window-id", self.window.map(i128::from))
            .option("pane-id", self.pane.map(i128::from))
            .option(
                "representation",
                (self.representation != StateRepresentation::Native)
                    .then_some(self.representation.name()),
            )
            .child(kdl::navigation(&nav));
        if self.nav_list != Default::default() {
            out = out.child(self.nav_list.encode("nav-list").0);
        }
        if let Some(message) = &self.message {
            out = out.child(node("message").arg(message.as_str()).0);
        }
        out.0
    }

    fn decode(n: &KdlNode) -> Result<Option<Self>, String> {
        check(
            n,
            "tab",
            &["window-id", "pane-id", "representation"],
            &["navigation", "message", "nav-list"],
            0,
        )?;
        if n.entries().is_empty() && children(n).is_empty() {
            return Ok(None);
        }
        if children(n)
            .iter()
            .filter(|n| n.name().value() == "navigation")
            .count()
            != 1
            || children(n)
                .iter()
                .filter(|n| n.name().value() == "message")
                .count()
                > 1
        {
            return Err("a saved tab needs one navigation and at most one message".into());
        }
        let mut lists = children(n)
            .iter()
            .filter(|n| n.name().value() == "nav-list");
        let nav_list = lists
            .next()
            .map(super::ls_all::Settings::decode)
            .transpose()?
            .unwrap_or_default();
        if lists.next().is_some() {
            return Err("duplicate nav-list".into());
        }
        let text = children(n)
            .iter()
            .filter(|n| n.name().value() != "nav-list")
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let nui = kdl::decode(&text)?;
        let mut nav = nui.navigation.ok_or("saved tab needs navigation")?;
        let session = nav.cursor.session as u64 + 1;
        // The session index is derived on restore; the ID is authoritative.
        nav.cursor.session = 0;
        let representation = optional_string(n.get("representation"), "representation")?
            .map(|r| StateRepresentation::parse(&r).ok_or("unknown tab representation"))
            .transpose()?
            .unwrap_or_default();
        let id = |key| n.get(key).map(|v| positive(Some(v), key)).transpose();
        Ok(Some(Self {
            nav,
            session,
            window: id("window-id")?,
            pane: id("pane-id")?,
            representation,
            nav_list,
            message: nui.message,
        }))
    }
}

impl Tabs {
    pub fn summary(&self) -> (usize, usize) {
        (self.active, self.slots.len())
    }

    pub fn apply(&mut self, nui: &mut Nui, action: Action) {
        let count = self.slots.len();
        if matches!(action, Action::Close) {
            if count > 1 {
                self.slots.remove(self.active);
                self.active = self.active.min(count - 2);
                self.open(nui);
            }
            return;
        }
        let Some(mut tab) = Tab::capture(nui) else {
            return;
        };
        // The active index is not part of a parked cursor's identity.
        tab.nav.cursor.session = 0;
        let target = match action {
            Action::New => count,
            Action::Previous => self.active.checked_sub(1).unwrap_or(count - 1),
            Action::Next => (self.active + 1) % count,
            Action::Close => unreachable!(),
        };
        if target == self.active {
            return;
        }
        self.slots[self.active] = Some(tab);
        self.active = target;
        if matches!(action, Action::New) {
            self.slots.push(None);
            if let Some(nav) = &mut nui.navigation {
                nav.operation = None;
                nav.search = None;
                nav.caret = None;
            }
            nui.message = None;
        } else {
            self.open(nui);
        }
    }

    pub fn hide(&mut self, mut tab: Tab) {
        if self.slots.len() > 1 {
            tab.nav.cursor.session = 0;
            self.slots[self.active] = Some(tab);
        }
    }

    pub fn open(&mut self, nui: &mut Nui) {
        if let Some(tab) = self.slots[self.active].take() {
            tab.restore(nui);
        } else {
            super::open(nui);
        }
    }

    pub fn encode(&self) -> Option<KdlNode> {
        (self.slots.len() > 1).then(|| {
            let n = node("nav-tabs").prop("active", self.active as i128 + 1);
            self.slots
                .iter()
                .fold(n, |n, tab| {
                    n.child(tab.as_ref().map_or_else(|| node("tab").0, Tab::encode))
                })
                .0
        })
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "nav-tabs", &["active"], &["tab"], 0)?;
        let active = positive(n.get("active"), "active")? as usize - 1;
        let slots = children(n)
            .iter()
            .map(Tab::decode)
            .collect::<Result<Vec<_>, _>>()?;
        if slots.len() < 2
            || active >= slots.len()
            || slots
                .iter()
                .enumerate()
                .any(|(i, tab)| i != active && tab.is_none())
        {
            return Err("invalid navigation tabs".into());
        }
        Ok(Self { active, slots })
    }
}
