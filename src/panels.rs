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
}
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    name: String,
    bottom: bool,
    percent: u16,
    pub surface: Surface,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Panels(pub Vec<Panel>);
impl Default for Panels {
    fn default() -> Self {
        Self(vec![
            Panel {
                name: "top".into(),
                bottom: false,
                percent: 50,
                surface: Surface::Navigation,
            },
            Panel {
                name: "bottom".into(),
                bottom: true,
                percent: 35,
                surface: Surface::Visits,
            },
        ])
    }
}
impl Panels {
    pub fn encode(&self) -> KdlNode {
        self.0
            .iter()
            .fold(node("containers"), |n, p| {
                n.child(
                    node("container")
                        .arg(p.name.as_str())
                        .prop("edge", if p.bottom { "bottom" } else { "top" })
                        .prop("height", i128::from(p.percent))
                        .prop(
                            "shows",
                            match p.surface {
                                Surface::Navigation => "navigation",
                                Surface::Visits => "visits",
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
            check(p, "container", &["edge", "height", "shows"], &[], 1)?;
            let name = arg(p)?;
            if !names.insert(name) {
                return Err(format!("duplicate container {name}"));
            }
            let bottom = match p.get("edge").and_then(|v| v.as_string()) {
                Some("top") => false,
                Some("bottom") => true,
                _ => return Err("container edge must be top or bottom".into()),
            };
            let percent = p
                .get("height")
                .and_then(|v| v.as_integer())
                .filter(|n| (1..=100).contains(n))
                .ok_or("container height is a percentage from 1 to 100")?
                as u16;
            let surface = match p.get("shows").and_then(|v| v.as_string()) {
                Some("navigation") => Surface::Navigation,
                Some("visits") => Surface::Visits,
                _ => return Err("container shows navigation or visits".into()),
            };
            panels.push(Panel {
                name: name.into(),
                bottom,
                percent,
                surface,
            });
        }
        Ok(Self(panels))
    }
    pub fn areas(&self, area: Rect, navigation: bool, visits: bool) -> Vec<(Surface, Rect)> {
        let (mut top, mut bottom) = (area.y, area.bottom());
        let mut visible = Vec::new();
        for p in &self.0 {
            if !match p.surface {
                Surface::Navigation => navigation,
                Surface::Visits => visits,
            } {
                continue;
            }
            let height = ((u32::from(area.height) * u32::from(p.percent) / 100) as u16)
                .max(1)
                .min(bottom - top);
            let y = if p.bottom {
                bottom -= height;
                bottom
            } else {
                let y = top;
                top += height;
                y
            };
            if height > 0 {
                visible.push((p.surface, Rect::new(area.x, y, area.width, height)));
            }
        }
        visible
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
