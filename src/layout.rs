//! Layout strategies: how a container places its children in its area.
//!
//! `tabs` is built in: the active child takes the whole area, the others
//! wait their turn. Plugins add strategies, or replace this one, by name.

use ratatui::{
    layout::{Position, Rect},
    style::Style,
};

use std::collections::{HashMap, HashSet};

use crate::{
    split::{Axis, Divider, Split, Tile, WHOLE},
    state::{Level, Location, Nui, Place, Window},
};

/// A container about to place its children.
pub struct Container {
    /// The level of the container: a session places workspaces, and so on.
    pub kind: Level,
    pub area: Rect,
    pub active: usize,
    /// The labels of the children.
    pub children: Vec<String>,
}

/// Where the children of a container go, and what it draws around them.
#[derive(Default)]
pub struct Placement {
    /// An area for each shown child; hidden ones have none.
    pub areas: Vec<Option<Rect>>,
    pub draws: Vec<Draw>,
}

/// Text a layout draws, e.g. a bar naming the children.
pub struct Draw {
    pub x: u16,
    pub y: u16,
    pub text: String,
    pub style: Style,
    /// The width it may take: up to the edge of its container.
    pub width: u16,
}

/// The built-in strategy: only the active child, over the whole area.
pub fn tabs(container: &Container) -> Placement {
    let mut areas = vec![None; container.children.len()];
    if let Some(area) = areas.get_mut(container.active) {
        *area = Some(container.area);
    }
    Placement {
        areas,
        draws: Vec::new(),
    }
}

/// What a node shows in an area: its visible panes and what layouts drew.
#[derive(Default)]
pub struct Scene {
    pub panes: Vec<Shown>,
    pub draws: Vec<Draw>,
    pub grips: Vec<Grip>,
}

#[derive(Clone, Copy, Default)]
pub struct View {
    pub zoom: Option<Location>,
    pub resize: Option<(Divider, u16)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grip {
    pub key: Divider,
    pub axis: Axis,
    pub line: Rect,
    area: Rect,
}

impl Grip {
    pub fn share_at(self, p: Position) -> u16 {
        let (at, start, extent) = match self.axis {
            Axis::Horizontal => (p.y, self.area.y, self.area.height),
            Axis::Vertical => (p.x, self.area.x, self.area.width),
        };
        let available = extent - 1;
        let cells = at.saturating_sub(start).clamp(1, available - 1);
        (u32::from(cells) * u32::from(WHOLE)).div_ceil(u32::from(available)) as u16
    }
}

/// A visible pane.
pub struct Shown {
    pub at: Location,
    pub terminal: u64,
    pub area: Rect,
}

/// Viewer-local chrome. A single visible pane has no title row or extra cells.
#[derive(Clone, Copy)]
pub struct PaneFrame {
    pub title: Option<Rect>,
    pub body: Rect,
}

impl PaneFrame {
    fn bounds(self) -> Rect {
        self.title.map_or(self.body, |title| title.union(self.body))
    }
}

impl Scene {
    pub fn frame(&self, shown: &Shown) -> PaneFrame {
        let mut body = shown.area;
        let title = (self.panes.len() > 1 && body.height >= 2).then(|| {
            let title = Rect { height: 1, ..body };
            body.y += 1;
            body.height -= 1;
            title
        });
        PaneFrame { title, body }
    }
}

#[derive(Clone, Copy)]
pub enum Direction {
    Left,
    Down,
    Up,
    Right,
}

impl Direction {
    fn distance(self, from: Rect, to: Rect) -> Option<(u16, u32)> {
        let gap = match self {
            Self::Left => from.left().checked_sub(to.right())?,
            Self::Right => to.left().checked_sub(from.right())?,
            Self::Up => from.top().checked_sub(to.bottom())?,
            Self::Down => to.top().checked_sub(from.bottom())?,
        };
        let across = |rect: Rect| match self {
            Self::Left | Self::Right => rect.top()..rect.bottom(),
            Self::Up | Self::Down => rect.left()..rect.right(),
        };
        let (a, b) = (across(from), across(to));
        // Choose a pane across an edge, not a diagonal one. Break ties in a
        // nested split by how well the centers line up across that edge.
        if a.end <= b.start || b.end <= a.start {
            return None;
        }
        let center = |r: std::ops::Range<u16>| u32::from(r.start) + u32::from(r.end);
        Some((gap, center(a).abs_diff(center(b))))
    }
}

pub fn neighbor(
    panes: &[(PaneFrame, Place)],
    current: Place,
    direction: Direction,
) -> Option<Place> {
    let (from, _) = panes.iter().find(|(_, at)| *at == current)?;
    panes
        .iter()
        .filter_map(|(to, at)| Some((direction.distance(from.bounds(), to.bounds())?, *at)))
        .min_by_key(|&(distance, _)| distance)
        .map(|(_, at)| at)
}

/// The scene of the node at `level` of `at` in `area`; `place` runs the layout
/// strategy of each container by name.
pub fn scene(
    nui: &Nui,
    level: Level,
    at: Location,
    area: Rect,
    view: View,
    place: &mut dyn FnMut(&str, &Container) -> Placement,
) -> Scene {
    let mut scene = Scene::default();
    if let Some(at) = view.zoom {
        show(nui, at, area, &mut scene);
    } else {
        walk(nui, level, at, area, view, place, &mut scene);
    }
    scene
}

fn walk(
    nui: &Nui,
    level: Level,
    at: Location,
    area: Rect,
    view: View,
    place: &mut dyn FnMut(&str, &Container) -> Placement,
    scene: &mut Scene,
) {
    if area.is_empty() {
        return;
    }
    let (layout, active, count) = match level {
        Level::Session => match nui.sessions.get(at.session) {
            Some(session) => (&session.layout, session.active, session.workspaces.len()),
            None => return,
        },
        Level::Workspace => match nui.workspace(at) {
            Some(workspace) => (&workspace.layout, workspace.active, workspace.windows.len()),
            None => return,
        },
        Level::Window => {
            if let Some(window) = nui.window(at) {
                walk_window(nui, at, window, area, view, place, scene);
            }
            return;
        }
        Level::Pane => return show(nui, at, area, scene),
    };
    let child = level.step(1);
    let children = (0..count)
        .map(|index| nui.label(child, at.with(child, index)))
        .collect();
    let placement = place(
        layout,
        &Container {
            kind: level,
            area,
            active,
            children,
        },
    );
    keep_draws(scene, area, placement.draws);
    for (index, child_area) in placement.areas.into_iter().enumerate().take(count) {
        if let Some(child_area) = child_area {
            walk(
                nui,
                child,
                at.with(child, index),
                child_area.intersection(area),
                view,
                place,
                scene,
            );
        }
    }
}

fn show(nui: &Nui, at: Location, area: Rect, scene: &mut Scene) {
    if !area.is_empty()
        && let Some(pane) = nui.pane(at)
    {
        scene.panes.push(Shown {
            at,
            terminal: pane.terminal,
            area,
        });
    }
}

fn keep_draws(scene: &mut Scene, area: Rect, draws: Vec<Draw>) {
    scene.draws.extend(draws.into_iter().filter_map(|mut draw| {
        draw.width = draw.width.min(area.right().saturating_sub(draw.x));
        area.contains(Position::new(draw.x, draw.y)).then_some(draw)
    }));
}

/// A split group occupies one slot in the window's layout strategy, but the
/// strategy is unchanged for the other panes (or for a window without splits).
fn walk_window(
    nui: &Nui,
    at: Location,
    window: &Window,
    area: Rect,
    view: View,
    place: &mut dyn FnMut(&str, &Container) -> Placement,
    scene: &mut Scene,
) {
    let mut membership = HashMap::new();
    for (group, s) in window.splits.iter().enumerate() {
        s.visit(&mut |uid| {
            membership.insert(uid, group);
        });
    }
    let mut seen = HashSet::new();
    let groups: Vec<_> = window
        .panes
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let g = membership.get(&p.uid).copied();
            g.is_none_or(|g| seen.insert(g)).then_some((i, g))
        })
        .collect();
    let active_uid = window.panes[window.active].uid;
    let active = groups
        .iter()
        .position(|&(i, group)| {
            group.map_or(i == window.active, |g| {
                membership.get(&active_uid) == Some(&g)
            })
        })
        .unwrap_or(0);
    let children = groups
        .iter()
        .map(|&(i, _)| nui.label(Level::Pane, Location { pane: i, ..at }))
        .collect();
    let placement = place(
        &window.layout,
        &Container {
            kind: Level::Window,
            area,
            active,
            children,
        },
    );
    keep_draws(scene, area, placement.draws);
    let key = Place {
        session: nui.sessions[at.session].id,
        uid: window.uid,
    };
    let mut branch = |uid, area| {
        if let Some(i) = window.panes.iter().position(|p| p.uid == uid) {
            show(nui, Location { pane: i, ..at }, area, scene);
        }
    };
    // Collect all lines in this window after its layout draws.
    let mut grips = Vec::new();
    for ((i, group), part) in groups.into_iter().zip(placement.areas) {
        let Some(part) = part.map(|p| area.intersection(p)).filter(|p| !p.is_empty()) else {
            continue;
        };
        if let Some(group) = group {
            split(
                &window.splits[group],
                part,
                key,
                active_uid,
                view,
                &mut branch,
                &mut grips,
            );
        } else {
            branch(window.panes[i].uid, part);
        }
    }
    scene.grips.extend(grips);
}

fn split(
    tree: &Split,
    area: Rect,
    window: Place,
    active: u64,
    view: View,
    show: &mut dyn FnMut(u64, Rect),
    grips: &mut Vec<Grip>,
) {
    let key = tree.divider(window);
    let share = view
        .resize
        .filter(|&(k, _)| k == key)
        .map_or(tree.share, |(_, share)| share);
    let horizontal = tree.axis == Axis::Horizontal;
    let extent = if horizontal { area.height } else { area.width };
    let (a, b) = if extent < 3 {
        // At least one cell per pane plus one for the divider. When there
        // isn't room, retain the focused side, with no empty hit targets.
        if tree.second.contains(active) {
            (None, Some(area))
        } else {
            (Some(area), None)
        }
    } else {
        let available = extent - 1;
        let first = ((u32::from(available) * u32::from(share) / u32::from(WHOLE)) as u16)
            .clamp(1, available - 1);
        let (a, line, b) = if horizontal {
            (
                Rect {
                    height: first,
                    ..area
                },
                Rect::new(area.x, area.y + first, area.width, 1),
                Rect::new(area.x, area.y + first + 1, area.width, available - first),
            )
        } else {
            (
                Rect {
                    width: first,
                    ..area
                },
                Rect::new(area.x + first, area.y, 1, area.height),
                Rect::new(area.x + first + 1, area.y, available - first, area.height),
            )
        };
        grips.push(Grip {
            key,
            axis: tree.axis,
            area,
            line,
        });
        (Some(a), Some(b))
    };
    for (child, area) in [(&tree.first, a), (&tree.second, b)] {
        if let Some(area) = area {
            match child {
                Tile::Pane(uid) => show(*uid, area),
                Tile::Split(s) => split(s, area, window, active, view, show, grips),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::sample;

    #[test]
    fn tabs_show_the_active_path() {
        let nui = sample();
        let area = Rect::new(0, 0, 80, 24);
        let scene = scene(
            &nui,
            Level::Session,
            Location::default(),
            area,
            View::default(),
            &mut |_, container| tabs(container),
        );
        assert_eq!(scene.panes.len(), 1);
        let frame = scene.frame(&scene.panes[0]);
        assert!(frame.title.is_none());
        assert_eq!(frame.body, area);
        assert_eq!(
            (scene.panes[0].at, scene.panes[0].area),
            (Location::default(), area)
        );
        // a workspace shows its own active window, whatever the session shows
        let at = Location {
            workspace: 1,
            ..Location::default()
        };
        let scene = self::scene(
            &nui,
            Level::Workspace,
            at,
            area,
            View::default(),
            &mut |_, container| tabs(container),
        );
        assert_eq!(scene.panes[0].terminal, 3);
    }

    #[test]
    fn nested_splits_share_a_slot_and_keep_focus_when_space_runs_out() {
        let mut nui = sample();
        nui.normalize().unwrap();
        let first = Location::default();
        nui.split_pane(first, Axis::Vertical, "sh").unwrap();
        nui.split_pane(nui.location().unwrap(), Axis::Horizontal, "sh")
            .unwrap();
        let make = |nui: &Nui, area, view| {
            scene(nui, Level::Window, first, area, view, &mut |_, c| {
                assert_eq!(c.children.len(), 2, "one group and one independent pane");
                tabs(c)
            })
        };
        let area = Rect::new(0, 0, 81, 25);
        let full = make(&nui, area, View::default());
        let positions: Vec<_> = full.panes.iter().map(|pane| pane.area).collect();
        assert_eq!(
            positions,
            [
                Rect::new(0, 0, 40, 25),
                Rect::new(41, 0, 40, 12),
                Rect::new(41, 13, 40, 12)
            ]
        );
        assert_eq!(full.grips.len(), 2);
        let frame = full.frame(&full.panes[2]);
        assert_eq!(frame.title, Some(Rect::new(41, 13, 40, 1)));
        assert_eq!(frame.body, Rect::new(41, 14, 40, 11));

        let grip = full.grips[1];
        let share = grip.share_at(Position::new(42, 18));
        assert!(nui.resize_split(grip.key, share));
        let next = make(&nui, area, View::default());
        assert_eq!(next.grips[1].line.y, 18);
        let tiny = make(&nui, Rect::new(0, 0, 2, 2), View::default());
        assert!(tiny.grips.is_empty());
        assert_eq!(tiny.panes[0].at, nui.location().unwrap());
        let zoom = make(
            &nui,
            area,
            View {
                zoom: nui.location(),
                ..View::default()
            },
        );
        assert!(zoom.grips.is_empty());
        assert_eq!(zoom.panes[0].area, area);
    }

    #[test]
    fn layouts_place_children_side_by_side() {
        let nui = sample();
        let columns = |container: &Container| {
            let width = container.area.width / container.children.len() as u16;
            let areas = (0..container.children.len() as u16)
                .map(|i| {
                    Some(Rect {
                        x: container.area.x + i * width,
                        width,
                        ..container.area
                    })
                })
                .collect();
            Placement {
                areas,
                draws: Vec::new(),
            }
        };
        let area = Rect::new(0, 0, 80, 24);
        let scene = scene(
            &nui,
            Level::Window,
            Location::default(),
            area,
            View::default(),
            &mut |_, container| columns(container),
        );
        let xs: Vec<u16> = scene.panes.iter().map(|shown| shown.area.x).collect();
        assert_eq!(xs, [0, 40]);
    }
}
