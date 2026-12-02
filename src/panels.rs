//! Catalog-owned panel placements and one instance's ordered history of pane visits.
use crate::{
    activity::arg,
    global::{check, children, positive},
    kdl::{Node, node},
    state::{Level, Nui, Place},
};
use ::kdl::KdlNode;
use ratatui::layout::Rect;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Navigation,
    Visits,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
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

impl Panel {
    pub fn border(&self) -> bool {
        self.border.unwrap_or(true)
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
    pub fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|n| n == name)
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
