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
    pub name: String,
    /// Unset follows the default, so a later default still reaches it.
    border: Option<bool>,
    bottom: bool,
    percent: u16,
    pub surface: Surface,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Panels(pub Vec<Panel>);
impl Panel {
    /// Every container is framed unless its placement says otherwise.
    pub fn border(&self) -> bool {
        self.border.unwrap_or(true)
    }
}
impl Default for Panels {
    fn default() -> Self {
        Self(vec![
            Panel {
                name: "top".into(),
                bottom: false,
                border: None,
                percent: 50,
                surface: Surface::Navigation,
            },
            Panel {
                name: "bottom".into(),
                bottom: true,
                border: None,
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
                let mut c = node("container")
                    .arg(p.name.as_str())
                    .prop("edge", if p.bottom { "bottom" } else { "top" })
                    .prop("height", i128::from(p.percent));
                if let Some(border) = p.border {
                    c = c.prop("border", border);
                }
                n.child(
                    c.prop(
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
            check(
                p,
                "container",
                &["edge", "height", "shows", "border"],
                &[],
                1,
            )?;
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
            let border = p
                .get("border")
                .map(|v| v.as_bool().ok_or("container border must be boolean"))
                .transpose()?;
            panels.push(Panel {
                name: name.into(),
                border,
                bottom,
                percent,
                surface,
            });
        }
        // 0.5.1 wrote its defaults out, a borderless visits container among
        // them; an untouched block of those follows the defaults of today.
        let written = [
            ("top", false, 50, Surface::Navigation, true),
            ("bottom", true, 35, Surface::Visits, false),
        ];
        if panels.len() == written.len()
            && panels
                .iter()
                .zip(written)
                .all(|(p, (name, bottom, percent, surface, border))| {
                    p.name == name
                        && p.bottom == bottom
                        && p.percent == percent
                        && p.surface == surface
                        && p.border == Some(border)
                })
        {
            for p in &mut panels {
                p.border = None;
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
                let height = ((u32::from(area.height) * u32::from(p.percent) / 100) as u16)
                    .max(1)
                    .min(area.height);
                let y = if p.bottom {
                    area.bottom() - height
                } else {
                    area.y
                };
                Some((p, Rect::new(area.x, y, area.width, height)))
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
    pub fn shows(&self, panels: &Panels, surface: Surface) -> bool {
        self.0
            .iter()
            .any(|name| panels.named(name).is_some_and(|p| p.surface == surface))
    }
    pub fn toggle(&mut self, name: &str) {
        let closing = self.front() == Some(name);
        self.0.retain(|n| n != name);
        if !closing {
            self.0.push(name.into());
        }
    }
    /// Content can also open/close via a file edit, a plugin, or a terminal exit.
    /// Old catalogs have just the content state. Mount it in its first container.
    pub fn settle(&mut self, panels: &Panels, navigation: bool, visits: bool) {
        self.0.retain(|name| {
            panels.named(name).is_some_and(|p| match p.surface {
                Surface::Navigation => navigation,
                Surface::Visits => visits,
            })
        });
        for (shown, surface) in [(navigation, Surface::Navigation), (visits, Surface::Visits)] {
            if shown
                && !self.shows(panels, surface)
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
