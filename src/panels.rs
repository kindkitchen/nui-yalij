//! Catalog-owned panel placements and one instance's ordered history of pane visits.
use crate::{
    activity::arg,
    container::Container,
    global::{check, children, positive},
    kdl::{Node, node},
    state::{Level, Nui, Place},
};
use ::kdl::KdlNode;
use ratatui::layout::{Position, Rect};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Navigation,
    Visits,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    fn name(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    fn dimension(self) -> &'static str {
        match self {
            Self::Top | Self::Bottom => "height",
            Self::Left | Self::Right => "width",
        }
    }

    /// The size of this edge's containers among the ones of a session.
    fn height(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub name: String,
    border: Option<bool>,
    edge: Edge,
    percent: u16,
    pub surface: Surface,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Panels(pub Vec<Panel>);

/// A container is a drawer: flush with every screen edge it touches. Only
/// the line facing the terminal is drawn, and that line is its grip. The
/// title is the first row, written on the line when that is the first row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chrome {
    pub edge: Edge,
    /// Where its rows go.
    pub inner: Rect,
    /// Where its title goes.
    pub title: Rect,
    /// The line facing the terminal, unless `border=#false`.
    pub line: Option<Rect>,
}

impl Panel {
    pub fn border(&self) -> bool {
        self.border.unwrap_or(true)
    }

    pub fn chrome(&self, area: Rect) -> Chrome {
        let border = u16::from(self.border());
        let Rect {
            x,
            y,
            width: w,
            height: h,
        } = area;
        // The line facing the terminal and the rest. A top container keeps
        // its first row for the title, so its line needs a second row.
        let (line, body) = match self.edge {
            Edge::Top => {
                let n = border.min(h.saturating_sub(1));
                (Rect::new(x, y + h - n, w, n), Rect::new(x, y, w, h - n))
            }
            Edge::Bottom => {
                let n = border.min(h);
                (Rect::new(x, y, w, n), Rect::new(x, y + n, w, h - n))
            }
            Edge::Left => {
                let n = border.min(w);
                (Rect::new(x + w - n, y, n, h), Rect::new(x, y, w - n, h))
            }
            Edge::Right => {
                let n = border.min(w);
                (Rect::new(x, y, n, h), Rect::new(x + n, y, w - n, h))
            }
        };
        let line = (!line.is_empty()).then_some(line);
        let (title, inner) = match line {
            Some(line) if self.edge == Edge::Bottom => (line, body),
            _ => {
                let n = body.height.min(1);
                let title = Rect { height: n, ..body };
                (
                    title,
                    Rect::new(body.x, body.y + n, body.width, body.height - n),
                )
            }
        };
        Chrome {
            edge: self.edge,
            inner,
            title,
            line,
        }
    }

    /// The row or column facing the terminal, where it is dragged by.
    pub fn grip(&self, at: Rect, p: Position) -> bool {
        at.contains(p)
            && match self.edge {
                Edge::Top => p.y == at.bottom() - 1,
                Edge::Bottom => p.y == at.y,
                Edge::Left => p.x == at.right() - 1,
                Edge::Right => p.x == at.x,
            }
    }

    /// The percentage that brings its grip to `p`: the least one scaling to
    /// that many cells of `area`.
    pub fn percent_at(&self, area: Rect, p: Position) -> u16 {
        let (cells, size) = match self.edge {
            Edge::Top => ((p.y + 1).saturating_sub(area.y), area.height),
            Edge::Bottom => (area.bottom().saturating_sub(p.y), area.height),
            Edge::Left => ((p.x + 1).saturating_sub(area.x), area.width),
            Edge::Right => (area.right().saturating_sub(p.x), area.width),
        };
        (u32::from(cells) * 100)
            .div_ceil(u32::from(size.max(1)))
            .clamp(1, 100) as u16
    }

    /// Keep `percent` as its size in a session.
    pub fn remember(&self, states: &mut Vec<Container>, percent: u16) {
        let at = states
            .iter()
            .position(|s| s.name == self.name)
            .unwrap_or_else(|| {
                states.push(Container {
                    name: self.name.clone(),
                    ..Default::default()
                });
                states.len() - 1
            });
        if self.edge.height() {
            states[at].height = Some(percent);
        } else {
            states[at].width = Some(percent);
        }
    }

    pub fn area(&self, area: Rect) -> Rect {
        let scale = |size| {
            ((u32::from(size) * u32::from(self.percent) / 100) as u16)
                .max(1)
                .min(size)
        };
        let (w, h) = match self.edge {
            Edge::Top | Edge::Bottom => (area.width, scale(area.height)),
            Edge::Left | Edge::Right => (scale(area.width), area.height),
        };
        let x = if self.edge == Edge::Right {
            area.right() - w
        } else {
            area.x
        };
        let y = if self.edge == Edge::Bottom {
            area.bottom() - h
        } else {
            area.y
        };
        Rect::new(x, y, w, h)
    }
}

impl Default for Panels {
    fn default() -> Self {
        Self(
            [
                (Edge::Top, 50, Surface::Navigation),
                (Edge::Bottom, 35, Surface::Visits),
                (Edge::Left, 35, Surface::Empty),
                (Edge::Right, 35, Surface::Empty),
            ]
            .into_iter()
            .map(|(edge, percent, surface)| Panel {
                name: edge.name().into(),
                edge,
                border: None,
                percent,
                surface,
            })
            .collect(),
        )
    }
}
impl Panels {
    pub fn encode(&self) -> KdlNode {
        self.0
            .iter()
            .fold(node("containers"), |n, p| {
                let mut c = node("container")
                    .arg(p.name.as_str())
                    .prop("edge", p.edge.name())
                    .prop(p.edge.dimension(), i128::from(p.percent));
                if let Some(border) = p.border {
                    c = c.prop("border", border);
                }
                n.child(
                    c.prop(
                        "shows",
                        match p.surface {
                            Surface::Navigation => "navigation",
                            Surface::Visits => "visits",
                            Surface::Empty => "empty",
                        },
                    )
                    .0,
                )
            })
            .0
    }
    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "containers", &[], &["container"], 0)?;
        let mut panels = Vec::new();
        let mut names = HashSet::new();
        for p in children(n) {
            let edge = match p.get("edge").and_then(|v| v.as_string()) {
                Some("top") => Edge::Top,
                Some("bottom") => Edge::Bottom,
                Some("left") => Edge::Left,
                Some("right") => Edge::Right,
                _ => return Err("container edge must be top, bottom, left or right".into()),
            };
            let size = edge.dimension();
            check(p, "container", &["edge", size, "shows", "border"], &[], 1)?;
            let name = arg(p)?;
            if !names.insert(name) {
                return Err(format!("duplicate container {name}"));
            }
            let percent = p
                .get(size)
                .and_then(|v| v.as_integer())
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| format!("container {size} is a percentage from 1 to 100"))?
                as u16;
            let surface = match p.get("shows") {
                None => Surface::Empty,
                Some(v) => match v.as_string() {
                    Some("navigation") => Surface::Navigation,
                    Some("visits") => Surface::Visits,
                    Some("empty") => Surface::Empty,
                    _ => return Err("container shows navigation, visits or empty".into()),
                },
            };
            let border = p
                .get("border")
                .map(|v| v.as_bool().ok_or("container border must be boolean"))
                .transpose()?;
            panels.push(Panel {
                name: name.into(),
                border,
                edge,
                percent,
                surface,
            });
        }
        // 0.5.1 and 0.5.2 wrote their two defaults out. Only an untouched
        // block of either kind follows today's four sides.
        let defaults = Self::default();
        if let [top, bottom] = panels.as_slice() {
            let borders = (top.border, bottom.border);
            if (borders == (None, None) || borders == (Some(true), Some(false)))
                && panels.iter().zip(&defaults.0).all(|(p, d)| {
                    p.name == d.name
                        && p.edge == d.edge
                        && p.percent == d.percent
                        && p.surface == d.surface
                })
            {
                return Ok(defaults);
            }
        }
        Ok(Self(panels))
    }
    /// As a session dragged them.
    pub fn sized(&self, states: &[Container]) -> Self {
        let mut panels = self.clone();
        for p in &mut panels.0 {
            if let Some(s) = states.iter().find(|s| s.name == p.name)
                && let Some(percent) = if p.edge.height() { s.height } else { s.width }
            {
                p.percent = percent;
            }
        }
        panels
    }

    pub fn resize(&mut self, name: &str, percent: u16) {
        if let Some(p) = self.0.iter_mut().find(|p| p.name == name) {
            p.percent = percent;
        }
    }
    pub fn named(&self, name: &str) -> Option<&Panel> {
        self.0.iter().find(|p| p.name == name)
    }
    pub fn first(&self, surface: Surface) -> Option<&Panel> {
        self.0.iter().find(|p| p.surface == surface)
    }
    pub fn areas(&self, area: Rect, open: &Open) -> Vec<(&Panel, Rect)> {
        open.0
            .iter()
            .filter_map(|name| {
                let p = self.named(name)?;
                Some((p, p.area(area)))
            })
            .collect()
    }
}

/// Per viewer, back to front. A container stays anchored even when others overlap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Open(Vec<String>);

impl Open {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }
    pub fn front(&self) -> Option<&str> {
        self.0.last().map(String::as_str)
    }
    pub fn showing<'a>(&self, panels: &'a Panels, surface: Surface) -> Option<&'a Panel> {
        self.0
            .iter()
            .rev()
            .filter_map(|name| panels.named(name))
            .find(|p| p.surface == surface)
    }
    pub fn raise(&mut self, name: &str) {
        self.0.retain(|n| n != name);
        self.0.push(name.into());
    }
    pub fn toggle(&mut self, name: &str) {
        if self.front() == Some(name) {
            self.0.pop();
        } else {
            self.raise(name);
        }
    }
    /// Content can also open/close via a file edit, a plugin, or a terminal exit.
    /// Old catalogs have just the content state. Mount it in its first container.
    pub fn settle(&mut self, panels: &Panels, navigation: bool, visits: bool) {
        self.0.retain(|name| {
            panels.named(name).is_some_and(|p| match p.surface {
                Surface::Navigation => navigation,
                Surface::Visits => visits,
                Surface::Empty => true,
            })
        });
        for (shown, surface) in [(navigation, Surface::Navigation), (visits, Surface::Visits)] {
            if shown
                && self.showing(panels, surface).is_none()
                && let Some(p) = panels.first(surface)
            {
                self.0.push(p.name.clone());
            }
        }
    }
    pub fn encode(&self) -> Option<KdlNode> {
        (!self.0.is_empty()).then(|| {
            self.0
                .iter()
                .fold(node("overlays"), |n, name| n.arg(name.as_str()))
                .0
        })
    }
    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "overlays", &[], &[], n.entries().len())?;
        let mut order = Vec::new();
        for entry in n.entries() {
            let name = entry
                .value()
                .as_string()
                .filter(|s| !s.is_empty())
                .ok_or("overlays needs container names")?
                .to_owned();
            if order.contains(&name) {
                return Err(format!("duplicate overlay {name}"));
            }
            order.push(name);
        }
        Ok(Self(order))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Visits {
    pub list: Vec<Place>,
    pub open: bool,
    pub selected: usize,
}
impl Visits {
    pub fn touch(&mut self, p: Place) {
        if self.list.first() != Some(&p) {
            self.list.retain(|i| *i != p);
            self.list.insert(0, p);
        }
        self.selected = 0;
    }
    pub fn step(&mut self, delta: isize, reorder: bool) {
        let next = self
            .selected
            .saturating_add_signed(delta)
            .min(self.list.len().saturating_sub(1));
        if reorder && self.selected < self.list.len() {
            self.list.swap(self.selected, next);
        }
        self.selected = next;
    }
    pub fn settle(&mut self, nui: &Nui) {
        let selected = self.list.get(self.selected).copied();
        self.list.retain(|p| p.resolve(nui, Level::Pane).is_some());
        self.selected = selected
            .and_then(|p| self.list.iter().position(|i| *i == p))
            .unwrap_or_else(|| self.selected.min(self.list.len().saturating_sub(1)));
    }
    pub fn encode(&self) -> KdlNode {
        let mut n = node("visits");
        if self.open {
            n = n.prop("open", true);
        }
        if self.selected > 0 {
            n = n.prop("active", self.selected as i128 + 1);
        }
        places(n, &self.list).0
    }
    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "visits", &["open", "active"], &["place"], 0)?;
        let open = n
            .get("open")
            .map(|v| v.as_bool().ok_or("visits open must be boolean"))
            .transpose()?
            .unwrap_or(false);
        let selected = n
            .get("active")
            .map(|v| positive(Some(v), "active"))
            .transpose()?
            .unwrap_or(1) as usize
            - 1;
        Ok(Self {
            open,
            selected,
            list: read_places(n)?,
        })
    }
}
pub fn places(n: Node, list: &[Place]) -> Node {
    list.iter().fold(n, |n, p| {
        n.child(
            node("place")
                .arg(p.uid as i128)
                .prop("session", p.session as i128)
                .0,
        )
    })
}
pub fn read_places(n: &KdlNode) -> Result<Vec<Place>, String> {
    let mut list = Vec::new();
    let mut seen = HashSet::new();
    for p in children(n) {
        check(p, "place", &["session"], &[], 1)?;
        let place = Place {
            session: positive(p.get("session"), "session")?,
            uid: positive(p.get(0), "placement")?,
        };
        if !seen.insert(place) {
            return Err("duplicate place".into());
        }
        list.push(place);
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containers_are_dragged_by_the_edge_facing_the_terminal() {
        let area = Rect::new(0, 0, 80, 20);
        let panels = Panels::default();
        let at = |name, x, y| {
            let p = panels.named(name).unwrap();
            p.grip(p.area(area), Position::new(x, y))
        };
        // top: 10 rows, gripped by the last; bottom: 7 rows, by the first
        assert!(at("top", 40, 9) && !at("top", 40, 0) && !at("top", 40, 10));
        assert!(at("bottom", 3, 13) && !at("bottom", 3, 19));
        // sides: 28 columns, by the inner one
        assert!(at("left", 27, 5) && !at("left", 0, 5));
        assert!(at("right", 52, 5) && !at("right", 79, 5));
        // the percentage of the least size reaching the pointer
        for (name, x, y, percent, cells) in [
            ("top", 0, 14, 75, 15),
            ("bottom", 0, 14, 30, 6),
            ("left", 39, 0, 50, 40),
            ("right", 79, 0, 2, 1),
            ("top", 0, 19, 100, 20),
        ] {
            let p = panels.named(name).unwrap();
            let dragged = p.percent_at(area, Position::new(x, y));
            assert_eq!(dragged, percent, "{name}");
            let mut sizes = Vec::new();
            p.remember(&mut sizes, dragged);
            let sized = panels.sized(&sizes);
            let r = sized.named(name).unwrap().area(area);
            assert_eq!(
                if name == "top" || name == "bottom" {
                    r.height
                } else {
                    r.width
                },
                cells,
                "{name}"
            );
        }
    }

    #[test]
    fn sessions_keep_a_size_per_dimension() {
        let mut sizes = Vec::new();
        let top = Panels::default().named("top").unwrap().clone();
        top.remember(&mut sizes, 70);
        top.remember(&mut sizes, 60);
        assert_eq!(
            sizes,
            [Container {
                name: "top".into(),
                height: Some(60),
                ..Default::default()
            }]
        );
        // moved to a side, it takes the default width there
        let moved = Panels::decode(
            &"containers { container top edge=left width=20 }"
                .parse::<::kdl::KdlDocument>()
                .unwrap()
                .nodes()[0],
        )
        .unwrap();
        let area = Rect::new(0, 0, 100, 10);
        assert_eq!(moved.sized(&sizes).0[0].area(area).width, 20);
        moved.0[0].remember(&mut sizes, 30);
        assert_eq!(moved.sized(&sizes).0[0].area(area).width, 30);
        assert_eq!((sizes[0].height, sizes[0].width), (Some(60), Some(30)));
    }
}
