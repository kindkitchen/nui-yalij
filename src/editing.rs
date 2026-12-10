//! A per-instance shelf of stable placements. Paste changes the session tree once.
use crate::{
    activity::arg,
    global::check,
    kdl::node,
    panels::{places, read_places},
    state::{Level, Location, Nui, Pane, Place, Terminal, Window},
};
use ::kdl::KdlNode;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Select,
    Cut,
    Copy,
}
impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Cut => "cut",
            Self::Copy => "copy",
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shelf {
    pub level: Option<Level>,
    pub mode: Mode,
    pub list: Vec<Place>,
}
impl Shelf {
    pub fn encode(&self) -> Option<KdlNode> {
        Some(
            places(
                node("shelf")
                    .arg(self.mode.name())
                    .prop("level", self.level?.name()),
                &self.list,
            )
            .0,
        )
    }
    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "shelf", &["level"], &["place"], 1)?;
        let mode = match arg(n)? {
            "select" => Mode::Select,
            "cut" => Mode::Cut,
            "copy" => Mode::Copy,
            _ => return Err("unknown shelf mode".into()),
        };
        let level = match n.get("level").and_then(|v| v.as_string()) {
            Some("pane") => Level::Pane,
            Some("window") => Level::Window,
            _ => return Err("shelf needs a pane or window level".into()),
        };
        Ok(Self {
            mode,
            level: Some(level),
            list: read_places(n)?,
        })
    }
    pub fn settle(&mut self, nui: &Nui) {
        if let Some(level) = self.level {
            self.list.retain(|p| p.resolve(nui, level).is_some());
        }
        if self.list.is_empty() {
            *self = Self::default();
        }
    }
    pub fn mark(
        &mut self,
        nui: &Nui,
        level: Level,
        at: Location,
        mode: Mode,
    ) -> Result<(), String> {
        let p = Place::at(nui, level, at).ok_or("select a pane or window")?;
        if self.level != Some(level) || self.mode != Mode::Select {
            self.list.clear();
        }
        if mode == Mode::Select {
            if let Some(i) = self.list.iter().position(|k| *k == p) {
                self.list.remove(i);
            } else {
                self.list.push(p);
            }
        } else if self.list.is_empty() {
            self.list.push(p);
        }
        self.mode = mode;
        self.level = Some(level);
        self.settle(nui);
        Ok(())
    }
    pub fn paste(
        &self,
        nui: &mut Nui,
        focus: Level,
        at: Location,
        before: bool,
    ) -> Result<(), String> {
        let level = self
            .level
            .filter(|_| self.mode != Mode::Select)
            .ok_or("cut or copy first")?;
        if focus != level && focus != level.step(-1) {
            return Err(format!("paste at a {} or its parent", level.name()));
        }
        let dest = nui.sessions.get(at.session).ok_or("destination gone")?.id;
        let moving = self.mode == Mode::Cut;
        if moving && self.list.iter().any(|p| p.session != dest) {
            return Err(
                "cut stays in the session that owns the running terminal; use copy across sessions"
                    .into(),
            );
        }
        if moving
            && focus == level
            && Place::at(nui, level, at).is_some_and(|p| self.list.contains(&p))
        {
            return Err("choose a destination outside the cut items".into());
        }
        let active = nui
            .active_location(at.session)
            .and_then(|a| Place::at(nui, Level::Pane, a));
        let mut inserting = Vec::new();
        let mut remove = Vec::new();
        let mut terminals = HashMap::new();
        for p in &self.list {
            let src = p.resolve(nui, level).ok_or("source no longer exists")?;
            let mut item = match level {
                Level::Pane => Item::Pane(nui.pane(src).unwrap().clone()),
                Level::Window => Item::Window(nui.window(src).unwrap().clone()),
                _ => return Err("expected a pane or window".into()),
            };
            if moving {
                // Give only the old placement a temporary identity. Insert first: orphan cleanup
                // must never see a moved (possibly mirrored) terminal without its new placement.
                let session = &mut nui.sessions[src.session];
                let old = session.next_placement()?;
                let w = &mut session.workspaces[src.workspace].windows[src.window];
                if level == Level::Pane {
                    w.leave_split(p.uid);
                    w.panes[src.pane].uid = old;
                } else {
                    w.uid = old;
                }
                remove.push(Place {
                    session: dest,
                    uid: old,
                });
            } else {
                let panes = match &mut item {
                    Item::Pane(p) => std::slice::from_mut(p),
                    Item::Window(w) => {
                        w.uid = 0;
                        w.panes.as_mut_slice()
                    }
                };
                let mut ids = HashMap::new();
                for pane in panes {
                    let uid = nui.sessions[at.session].next_placement()?;
                    ids.insert(pane.uid, uid);
                    pane.uid = uid;
                    pane.pi_session = None;
                    let key = (p.session, pane.terminal);
                    if let Some(id) = terminals.get(&key) {
                        pane.terminal = *id;
                        continue;
                    }
                    let t = nui.sessions[src.session]
                        .terminal(pane.terminal)
                        .ok_or("source terminal gone")?;
                    let id = nui.next_terminal_id();
                    let fresh = Terminal {
                        args: t.args.clone(),
                        ..Terminal::new(id, &t.command, t.cwd.clone())
                    };
                    nui.sessions[at.session].terminals.push(fresh);
                    terminals.insert(key, id);
                    pane.terminal = id;
                }
                if let Item::Window(w) = &mut item {
                    w.remap_splits(&ids);
                }
            }
            inserting.push(item);
        }
        let ws = &mut nui.sessions[at.session].workspaces[at.workspace];
        let (count, active_index) = if level == Level::Pane {
            let w = &ws.windows[at.window];
            (w.panes.len(), w.active)
        } else {
            (ws.windows.len(), ws.active)
        };
        let start = if focus == level {
            at.get(level) + usize::from(!before)
        } else if before {
            0
        } else {
            count
        };
        let active_index = active_index
            + if active_index >= start {
                inserting.len()
            } else {
                0
            };
        if level == Level::Pane {
            ws.windows[at.window].active = active_index;
        } else {
            ws.active = active_index;
        }
        for (i, item) in inserting.into_iter().enumerate() {
            match item {
                Item::Window(w) => ws.windows.insert(start + i, w),
                Item::Pane(p) => ws.windows[at.window].panes.insert(start + i, p),
            }
        }
        for p in remove {
            if let Some(old) = p.resolve(nui, level) {
                nui.remove(level, old);
            }
        }
        if let Some(a) = active.and_then(|p| p.resolve(nui, Level::Pane)) {
            let s = &mut nui.sessions[a.session];
            s.active = a.workspace;
            s.workspaces[a.workspace].active = a.window;
            s.workspaces[a.workspace].windows[a.window].active = a.pane;
        }
        nui.normalize()
    }
}
enum Item {
    Pane(Pane),
    Window(Window),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multi_move_and_copy_preserve_mirrors_but_copy_new_processes() {
        let mut n = crate::state::tests::sample();
        n.normalize().unwrap();
        let at = Location::default();
        let mut shelf = Shelf::default();
        for i in [0, 1] {
            shelf
                .mark(&n, Level::Pane, Location { pane: i, ..at }, Mode::Select)
                .unwrap();
        }
        shelf.mark(&n, Level::Pane, at, Mode::Cut).unwrap();
        shelf
            .paste(&mut n, Level::Window, Location { window: 1, ..at }, false)
            .unwrap();
        assert_eq!(n.sessions[0].workspaces[0].windows.len(), 1);
        assert_eq!(
            n.window(at)
                .unwrap()
                .panes
                .iter()
                .map(|p| p.terminal)
                .collect::<Vec<_>>(),
            [2, 1, 1]
        );
        let mut shelf = Shelf::default();
        shelf.mark(&n, Level::Window, at, Mode::Copy).unwrap();
        shelf
            .paste(
                &mut n,
                Level::Workspace,
                Location { workspace: 1, ..at },
                false,
            )
            .unwrap();
        let cloned = &n.sessions[0].workspaces[1].windows[1];
        assert_eq!(cloned.panes[1].terminal, cloned.panes[2].terminal);
        assert_ne!(cloned.panes[1].terminal, 1);
        assert_ne!(cloned.uid, n.window(at).unwrap().uid);
    }
}
