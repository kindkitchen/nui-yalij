//! Persistent split trees. Leaves point to stable pane identities; pane order,
//! names, navigation and terminal ownership remain in the regular window.
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::state::{Level, Location, Nui, Pane, Place, Session, Terminal, Window};

/// A frame is one slot of a window: a standalone pane or an entire split tree.
/// The first leaf stays put when any leaf is split. Singles are their own keys.
pub fn frame_map<'a>(sessions: impl IntoIterator<Item = &'a Session>) -> HashMap<Place, Place> {
    let mut frames = HashMap::new();
    for session in sessions {
        let place = |uid| Place {
            session: session.id,
            uid,
        };
        for split in session.windows().flat_map(|w| &w.splits) {
            let root = place(split.first.first_pane());
            split.visit(&mut |uid| {
                frames.insert(place(uid), root);
            });
        }
    }
    frames
}

pub const WHOLE: u16 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    /// Top and bottom, with a horizontal border.
    Horizontal,
    /// Left and right, with a vertical border.
    Vertical,
}
impl Axis {
    pub fn name(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Tile {
    Pane(u64),
    Split(Box<Split>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Split {
    pub axis: Axis,
    /// Share of the usable extent that goes to the first child, in thousandths.
    pub share: u16,
    pub first: Tile,
    pub second: Tile,
}

/// Two leaves on opposite sides identify exactly one divider in a window.
/// Transient drags check the key again before committing to the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Divider {
    pub window: Place,
    pub first: u64,
    pub second: u64,
}

impl Tile {
    pub fn first_pane(&self) -> u64 {
        match self {
            Self::Pane(uid) => *uid,
            Self::Split(s) => s.first.first_pane(),
        }
    }

    pub fn contains(&self, uid: u64) -> bool {
        match self {
            Self::Pane(p) => *p == uid,
            Self::Split(s) => s.contains(uid),
        }
    }

    fn visit(&self, f: &mut impl FnMut(u64)) {
        match self {
            Self::Pane(uid) => f(*uid),
            Self::Split(s) => s.visit(f),
        }
    }

    fn insert(&mut self, target: u64, new: u64, axis: Axis) -> bool {
        match self {
            Self::Pane(uid) if *uid == target => {
                *self = Self::Split(Box::new(Split::new(axis, target, new)));
                true
            }
            Self::Pane(_) => false,
            Self::Split(s) => s.insert(target, new, axis),
        }
    }

    fn keep(self, kept: &impl Fn(u64) -> bool) -> Option<Self> {
        match self {
            Self::Pane(uid) => kept(uid).then_some(Self::Pane(uid)),
            Self::Split(s) => s.keep(kept),
        }
    }

    fn remap(&mut self, ids: &HashMap<u64, u64>) {
        match self {
            Self::Pane(uid) => *uid = ids[uid],
            Self::Split(s) => s.remap(ids),
        }
    }

    fn resize(&mut self, key: Divider, share: u16) -> bool {
        match self {
            Self::Pane(_) => false,
            Self::Split(s) => s.resize(key, share),
        }
    }
}

impl Split {
    pub fn new(axis: Axis, first: u64, second: u64) -> Self {
        Self {
            axis,
            share: WHOLE / 2,
            first: Tile::Pane(first),
            second: Tile::Pane(second),
        }
    }

    pub fn contains(&self, uid: u64) -> bool {
        self.first.contains(uid) || self.second.contains(uid)
    }

    pub fn visit(&self, f: &mut impl FnMut(u64)) {
        self.first.visit(f);
        self.second.visit(f);
    }

    pub fn divider(&self, window: Place) -> Divider {
        Divider {
            window,
            first: self.first.first_pane(),
            second: self.second.first_pane(),
        }
    }

    fn insert(&mut self, target: u64, new: u64, axis: Axis) -> bool {
        self.first.insert(target, new, axis) || self.second.insert(target, new, axis)
    }

    fn keep(self, kept: &impl Fn(u64) -> bool) -> Option<Tile> {
        match (self.first.keep(kept), self.second.keep(kept)) {
            (Some(first), Some(second)) => Some(Tile::Split(Box::new(Self {
                axis: self.axis,
                share: self.share,
                first,
                second,
            }))),
            (a, b) => a.or(b),
        }
    }

    fn remap(&mut self, ids: &HashMap<u64, u64>) {
        self.first.remap(ids);
        self.second.remap(ids);
    }

    fn resize(&mut self, key: Divider, share: u16) -> bool {
        if self.divider(key.window) == key {
            self.share = share;
            true
        } else {
            self.first.resize(key, share) || self.second.resize(key, share)
        }
    }

    fn validate(&self, depth: u8) -> Result<(), String> {
        if !(1..WHOLE).contains(&self.share) {
            return Err("split share must be 1 to 999".into());
        }
        if depth >= 64 {
            return Err("split nesting is too deep".into());
        }
        for tile in [&self.first, &self.second] {
            if let Tile::Split(s) = tile {
                s.validate(depth + 1)?;
            }
        }
        Ok(())
    }
}

impl Window {
    /// Groups are disjoint, and a missing pane collapses only its own branch.
    pub(crate) fn settle_splits(&mut self) -> Result<(), String> {
        let panes: HashSet<_> = self.panes.iter().map(|p| p.uid).collect();
        let mut seen = HashSet::new();
        for split in &self.splits {
            split.validate(0)?;
            let mut unique = true;
            split.visit(&mut |uid| unique &= uid != 0 && seen.insert(uid));
            if !unique {
                return Err("a split leaf needs a unique, positive pane identity".into());
            }
        }
        self.retain_splits(|uid| panes.contains(&uid));
        Ok(())
    }

    fn retain_splits(&mut self, keep: impl Fn(u64) -> bool) {
        self.splits = std::mem::take(&mut self.splits)
            .into_iter()
            .filter_map(|s| match s.keep(&keep) {
                Some(Tile::Split(s)) => Some(*s),
                _ => None,
            })
            .collect();
    }

    pub(crate) fn leave_split(&mut self, uid: u64) {
        if self.split_group(uid).is_some() {
            self.retain_splits(|p| p != uid);
        }
    }

    pub(crate) fn remap_splits(&mut self, ids: &HashMap<u64, u64>) {
        for s in &mut self.splits {
            s.remap(ids);
        }
    }

    pub fn split_group(&self, uid: u64) -> Option<usize> {
        self.splits.iter().position(|s| s.contains(uid))
    }

    fn insert_split(&mut self, target: usize, pane: Pane, axis: Axis) {
        let pivot = self.panes[target].uid;
        if !self
            .splits
            .iter_mut()
            .any(|s| s.insert(pivot, pane.uid, axis))
        {
            self.splits.push(Split::new(axis, pivot, pane.uid));
        }
        self.panes.insert(target + 1, pane);
        if self.active > target {
            self.active += 1;
        }
    }
}

impl Nui {
    pub fn split_pane(&mut self, at: Location, axis: Axis, shell: &str) -> Result<(), String> {
        let cwd = self.shown(at).ok_or("pane is gone")?.cwd.clone();
        let id = self.next_terminal_id();
        let session = &mut self.sessions[at.session];
        let uid = session.next_placement()?;
        session.terminals.push(Terminal::new(id, shell, cwd));
        let window = &mut session.workspaces[at.workspace].windows[at.window];
        window.insert_split(
            at.pane,
            Pane {
                uid,
                terminal: id,
                ..Pane::default()
            },
            axis,
        );
        self.focus(Location {
            pane: at.pane + 1,
            ..at
        });
        Ok(())
    }

    pub fn detach_split(&mut self, at: Location) -> Result<bool, String> {
        let uid = self.pane(at).ok_or("pane is gone")?.uid;
        let window = &mut self.sessions[at.session].workspaces[at.workspace].windows[at.window];
        let Some(group) = window.split_group(uid) else {
            return Ok(false);
        };
        let last = window
            .panes
            .iter()
            .rposition(|p| window.splits[group].contains(p.uid))
            .unwrap();
        window.leave_split(uid);
        let pane = window.panes.remove(at.pane);
        window.panes.insert(last, pane);
        self.focus(Location { pane: last, ..at });
        Ok(true)
    }

    /// Move the pane, not its process. Both ends are resolved by identity,
    /// since removing the source may also remove a window or workspace.
    pub fn merge_pane(&mut self, source: Place, target: Place) -> Result<Location, String> {
        if source == target {
            return Err("choose another pane as the split target".into());
        }
        if source.session != target.session {
            return Err("merge panes in the same session".into());
        }
        let src = source
            .resolve(self, Level::Pane)
            .ok_or("source pane is gone")?;
        target
            .resolve(self, Level::Pane)
            .ok_or("target pane is gone")?;
        let active = self
            .active_location(src.session)
            .and_then(|at| Place::at(self, Level::Pane, at));
        let pane = self.pane(src).unwrap().clone();
        self.sessions[src.session].remove(Level::Pane, src);
        let dest = target
            .resolve(self, Level::Pane)
            .ok_or("target pane is gone")?;
        let session = &mut self.sessions[dest.session];
        session.workspaces[dest.workspace].windows[dest.window].insert_split(
            dest.pane,
            pane,
            Axis::Vertical,
        );
        if let Some(at) = active.and_then(|p| p.resolve(self, Level::Pane)) {
            self.activate(at);
        }
        Ok(Location {
            pane: dest.pane + 1,
            ..dest
        })
    }

    pub fn resize_split(&mut self, key: Divider, share: u16) -> bool {
        if !(1..WHOLE).contains(&share) {
            return false;
        }
        let Some(at) = key.window.resolve(self, Level::Window) else {
            return false;
        };
        self.sessions[at.session].workspaces[at.workspace].windows[at.window]
            .splits
            .iter_mut()
            .any(|s| s.resize(key, share))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editing::{Mode, Shelf},
        kdl,
        session::decode,
    };

    #[test]
    fn splits_round_trip_and_copy_remaps_the_leaves() {
        let mut nui = crate::state::tests::sample();
        nui.normalize().unwrap();
        let at = nui.location().unwrap();
        nui.split_pane(at, Axis::Vertical, "sh").unwrap();
        nui.split_pane(nui.location().unwrap(), Axis::Horizontal, "sh")
            .unwrap();
        let session = &nui.sessions[0];
        let saved = kdl::encode_session(session);
        assert_eq!(decode(&saved, session.id).unwrap(), *session);

        let mut shelf = Shelf::default();
        shelf.mark(&nui, Level::Window, at, Mode::Copy).unwrap();
        shelf.paste(&mut nui, Level::Window, at, false).unwrap();
        let w = &nui.sessions[0].workspaces[0].windows;
        let mut ids = Vec::new();
        w[1].splits[0].visit(&mut |uid| ids.push(uid));
        assert_eq!(
            ids,
            w[1].panes[..3].iter().map(|p| p.uid).collect::<Vec<_>>()
        );
        assert!(
            ids.iter()
                .all(|uid| w[0].panes.iter().all(|p| p.uid != *uid))
        );
        assert_eq!(w[1].splits[0].axis, Axis::Vertical);
    }

    #[test]
    fn moving_between_windows_preserves_ids_and_collapses_only_the_old_branch() {
        let mut nui = crate::state::tests::sample();
        nui.normalize().unwrap();
        let dest = Place::at(&nui, Level::Pane, Location::default()).unwrap();
        let origin = Location {
            workspace: 1,
            ..Location::default()
        };
        let source = Place::at(&nui, Level::Pane, origin).unwrap();
        let terminal = nui.pane(origin).unwrap().terminal;
        let at = nui.merge_pane(source, dest).unwrap();
        assert_eq!(nui.sessions[0].workspaces.len(), 1);
        assert_eq!(nui.pane(at).unwrap().terminal, terminal);
        assert_eq!(Place::at(&nui, Level::Pane, at), Some(source));
        assert_eq!(nui.window(at).unwrap().split_group(source.uid), Some(0));
        assert!(nui.detach_split(at).unwrap());
        assert!(nui.window(at).unwrap().splits.is_empty());
        assert_eq!(Place::at(&nui, Level::Pane, at), Some(source));
    }
}
