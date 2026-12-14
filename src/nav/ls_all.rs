//! A flat view of placements, not terminals. Both the drawer and navigation
//! use the same ordering and cursor movement.
use std::collections::HashMap;

use ::kdl::KdlNode;
use ratatui::crossterm::event::KeyCode;
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthStr;

use crate::{
    global::check,
    kdl::{Node, node},
    panels,
    split::frame_map,
    state::{Level, Location, Nui, Place},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub workspace: bool,
    modes: [Mode; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mode {
    pub descending: bool,
    pub frames: bool,
}

impl Settings {
    pub fn mode(self) -> Mode {
        self.modes[usize::from(self.workspace)]
    }

    pub fn key(&mut self, nui: &Nui, cursor: Location, code: KeyCode) -> Location {
        let mode = &mut self.modes[usize::from(self.workspace)];
        match code {
            KeyCode::Char('[' | ']') => self.workspace = !self.workspace,
            KeyCode::Char('h') | KeyCode::Left => mode.descending = !mode.descending,
            KeyCode::Char('l') | KeyCode::Right => mode.frames = !mode.frames,
            KeyCode::Char('j' | 'k') | KeyCode::Up | KeyCode::Down => {
                let table = self.table(nui, cursor);
                let delta = if matches!(code, KeyCode::Char('j') | KeyCode::Down) {
                    1
                } else {
                    -1
                };
                if let Some(row) = table.rows.get(table.selected.saturating_add_signed(delta)) {
                    return row.at;
                }
            }
            _ => {}
        }
        cursor
    }

    /// A pane cursor can point to a different member than its frame's preview.
    pub fn target(self, nui: &Nui, cursor: Location) -> Location {
        if self.mode().frames {
            let table = self.table(nui, cursor);
            if let Some(row) = table.rows.get(table.selected) {
                return row.at;
            }
        }
        cursor
    }

    pub fn table(self, nui: &Nui, cursor: Location) -> Table {
        let mode = self.mode();
        let frames = if mode.frames {
            frame_map(&nui.sessions)
        } else {
            HashMap::new()
        };
        let mut rows = Vec::new();
        let mut widths = Vec::new();
        for at in nui.locations() {
            let Some(place) = Place::at(nui, Level::Pane, at) else {
                continue;
            };
            if let Some(&root) = frames.get(&place) {
                // Use the focused split member, or the first leaf in an inactive frame.
                let active = nui.descend(Level::Window, at);
                let representative = Place::at(nui, Level::Pane, active)
                    .filter(|p| frames.get(p) == Some(&root))
                    .unwrap_or(root);
                if place != representative {
                    continue;
                }
            }
            let segments = if self.workspace {
                vec![
                    nui.label(Level::Workspace, at),
                    nui.label(Level::Window, at),
                ]
            } else {
                path(nui.shown(at).and_then(|t| t.cwd.as_deref()))
            };
            widths.resize(widths.len().max(segments.len()), 0);
            for (width, segment) in widths.iter_mut().zip(&segments) {
                *width = (*width).max(segment.width());
            }
            rows.push(Row {
                at,
                segments,
                place,
            });
        }
        // Stable ties retain the catalog order, including two placements of
        // the same terminal. A missing directory always goes last.
        rows.sort_by(|a, b| {
            let order = a
                .segments
                .len()
                .cmp(&b.segments.len())
                .then_with(|| a.segments.cmp(&b.segments));
            a.segments
                .is_empty()
                .cmp(&b.segments.is_empty())
                .then(if mode.descending {
                    order.reverse()
                } else {
                    order
                })
        });
        let frame = |p: Place| frames.get(&p).copied().unwrap_or(p);
        let selected = Place::at(nui, Level::Pane, cursor)
            .and_then(|p| rows.iter().position(|row| frame(row.place) == frame(p)))
            .unwrap_or(0);
        Table {
            rows,
            selected,
            widths,
        }
    }

    pub fn encode(self, name: &str) -> Node {
        let [fs, ws] = self.modes;
        node(name)
            .option("workspace", self.workspace.then_some(true))
            .option("fs-desc", fs.descending.then_some(true))
            .option("fs-frames", fs.frames.then_some(true))
            .option("workspace-desc", ws.descending.then_some(true))
            .option("workspace-frames", ws.frames.then_some(true))
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        let name = n.name().value();
        let children: &[_] = if name == "ls-all" { &["place"] } else { &[] };
        check(
            n,
            name,
            &[
                "workspace",
                "fs-desc",
                "fs-frames",
                "workspace-desc",
                "workspace-frames",
            ],
            children,
            0,
        )?;
        let flag = |k: &str| {
            n.get(k)
                .map(|v| {
                    v.as_bool()
                        .ok_or_else(|| format!("{name}: {k} must be boolean"))
                })
                .transpose()
                .map(Option::unwrap_or_default)
        };
        Ok(Self {
            workspace: flag("workspace")?,
            modes: [
                Mode {
                    descending: flag("fs-desc")?,
                    frames: flag("fs-frames")?,
                },
                Mode {
                    descending: flag("workspace-desc")?,
                    frames: flag("workspace-frames")?,
                },
            ],
        })
    }
}

/// The standalone drawer/fullscreen cursor must not displace a parked top panel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Browser {
    pub settings: Settings,
    pub cursor: Option<Place>,
}

impl Browser {
    pub fn location(&self, nui: &Nui) -> Option<Location> {
        self.cursor
            .and_then(|p| p.resolve(nui, Level::Pane))
            .or_else(|| nui.location())
    }

    pub fn encode(&self) -> KdlNode {
        panels::places(self.settings.encode("ls-all"), self.cursor.as_slice()).0
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        let settings = Settings::decode(n)?;
        let places = panels::read_places(n)?;
        if places.len() > 1 {
            return Err("ls-all needs at most one cursor".into());
        }
        Ok(Self {
            settings,
            cursor: places.first().copied(),
        })
    }
}

fn path(cwd: Option<&str>) -> Vec<String> {
    let Some(cwd) = cwd.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let mut parts: Vec<_> = cwd
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if cwd.starts_with('/') {
        if let Some(first) = parts.first_mut() {
            first.insert(0, '/');
        } else {
            parts.push("/".into());
        }
    }
    parts
}

pub struct Row {
    pub at: Location,
    place: Place,
    segments: Vec<String>,
}

pub struct Table {
    pub rows: Vec<Row>,
    pub selected: usize,
    widths: Vec<usize>,
}

impl Table {
    /// Pad by terminal cells, not bytes or characters, only for visible rows.
    pub fn title(&self, index: usize) -> String {
        let segments = &self.rows[index].segments;
        if segments.is_empty() {
            return "?".into();
        }
        let mut title = String::new();
        for (i, segment) in segments.iter().enumerate() {
            if i != 0 {
                title.push('/');
            }
            title.extend(
                segment
                    .chars()
                    .map(|c| if c.is_control() { '�' } else { c }),
            );
            title.extend(std::iter::repeat_n(' ', self.widths[i] - segment.width()));
        }
        title
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{split::Axis, state::tests::sample};

    #[test]
    fn depth_precedes_names_and_columns_use_display_width() {
        let mut nui = sample();
        nui.normalize().unwrap();
        for (t, cwd) in
            nui.sessions[0]
                .terminals
                .iter_mut()
                .zip(["/ex/海", "/ex/first/x", "/ex/apple/y/z"])
        {
            t.cwd = Some(cwd.into());
        }
        let mut settings = Settings::default();
        let cursor = nui.location().unwrap();
        let table = settings.table(&nui, cursor);
        assert_eq!(table.rows.len(), 4);
        assert_eq!(table.title(0), "/ex/海   ");
        assert_eq!(table.title(2), "/ex/first/x");
        assert_eq!(table.title(3), "/ex/apple/y/z");
        settings.key(&nui, cursor, KeyCode::Left);
        assert_eq!(settings.table(&nui, cursor).title(0), "/ex/apple/y/z");
        settings.key(&nui, cursor, KeyCode::Char(']'));
        assert_eq!(settings.mode(), Mode::default());
        let table = settings.table(&nui, cursor);
        assert_eq!(table.title(0), "sh /sh ");
        settings.key(&nui, cursor, KeyCode::Right);
        assert_eq!(
            Settings::decode(&settings.encode("nav-list").0).unwrap(),
            settings
        );
        settings.key(&nui, cursor, KeyCode::Char('['));
        assert!(settings.mode().descending && !settings.mode().frames);
    }

    #[test]
    fn nested_frame_has_one_row_and_tracks_focus_not_terminal_identity() {
        let mut nui = sample();
        nui.normalize().unwrap();
        let root = nui.location().unwrap();
        nui.split_pane(root, Axis::Vertical, "sh").unwrap();
        nui.split_pane(nui.location().unwrap(), Axis::Horizontal, "sh")
            .unwrap();
        let cursor = nui.location().unwrap();
        let mut settings = Settings::default();
        assert_eq!(settings.table(&nui, root).rows.len(), 6);
        settings.key(&nui, root, KeyCode::Right);
        let table = settings.table(&nui, root);
        assert_eq!(table.rows.len(), 4);
        assert_eq!(table.rows[table.selected].at, cursor);
        assert_eq!(settings.target(&nui, root), cursor);
        assert_ne!(settings.key(&nui, root, KeyCode::Down), cursor);
    }
}
