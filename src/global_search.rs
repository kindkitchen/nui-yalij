//! Catalog-wide search. The popup controls are presence; matches (especially
//! terminal output) are snapshots in memory, never part of a state file.
use std::{cmp::Reverse, collections::HashMap};

use ::kdl::KdlNode;
use nucleo_matcher::{Config, Matcher};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    container::{Scope, TabPlace},
    global::{check, positive},
    kdl::node,
    panels::Panels,
    runtime::{Screen, Screens, lock},
    search::Query,
    state::{Level, Location, Nui, Place, Terminal},
};

pub const COLUMNS: [&str; 3] = ["Name", "Location", "Content"];
const CONTENT: usize = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Popup {
    pub origin: Place,
    pub query: String,
    pub caret: Option<usize>,
    pub editing: bool,
    pub column: usize,
    pub selected: [usize; 3],
}

impl Popup {
    pub fn new(origin: Place) -> Self {
        Self {
            origin,
            query: String::new(),
            caret: None,
            editing: true,
            column: 0,
            selected: [0; 3],
        }
    }

    pub fn reset_matches(&mut self, results: &Results) {
        self.selected = [0; 3];
        if results[self.column].is_empty()
            && let Some(column) = results.iter().position(|hits| !hits.is_empty())
        {
            self.column = column;
        }
    }

    pub fn step(&mut self, columns: isize, rows: isize, results: &Results) {
        self.column = self
            .column
            .saturating_add_signed(columns)
            .min(COLUMNS.len() - 1);
        let at = &mut self.selected[self.column];
        *at = at
            .saturating_add_signed(rows)
            .min(results[self.column].len().saturating_sub(1));
    }

    pub fn hit<'a>(&self, results: &'a Results) -> Option<&'a Hit> {
        results[self.column].get(self.selected[self.column])
    }

    pub fn encode(&self) -> KdlNode {
        let mut n = node("pane-search")
            .arg(self.query.as_str())
            .prop("session", self.origin.session as i128)
            .prop("pane", self.origin.uid as i128)
            .option("editing", (!self.editing).then_some(false))
            .option(
                "column",
                (self.column != 0).then_some(self.column as i128 + 1),
            )
            .option("caret", self.caret.map(|p| p as i128 + 1));
        for (i, key) in ["name", "location", "content"].into_iter().enumerate() {
            n = n.option(
                key,
                (self.selected[i] != 0).then_some(self.selected[i] as i128 + 1),
            );
        }
        n.0
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(
            n,
            "pane-search",
            &[
                "session", "pane", "editing", "column", "caret", "name", "location", "content",
            ],
            &[],
            1,
        )?;
        let index = |key| {
            n.get(key)
                .map(|v| positive(Some(v), key).map(|n| n as usize - 1))
                .transpose()
        };
        Ok(Self {
            origin: Place {
                session: positive(n.get("session"), "session")?,
                uid: positive(n.get("pane"), "pane")?,
            },
            query: n
                .get(0)
                .and_then(|v| v.as_string())
                .ok_or("search needs a query string")?
                .into(),
            caret: index("caret")?,
            editing: n
                .get("editing")
                .map(|v| v.as_bool().ok_or("editing must be boolean"))
                .transpose()?
                .unwrap_or(true),
            column: index("column")?.unwrap_or(0).min(COLUMNS.len() - 1),
            selected: [
                index("name")?.unwrap_or(0),
                index("location")?.unwrap_or(0),
                index("content")?.unwrap_or(0),
            ],
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Pane(Place),
    Window(Place),
    // Workspaces have no stable identity. Check the original slot, name and
    // a stable child before using a captured result.
    Workspace {
        first_window: Place,
        index: usize,
        name: Option<String>,
    },
    Session(u64),
    Tab(TabPlace),
}

impl Target {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Pane(_) => "pane",
            Self::Window(_) => "window",
            Self::Workspace { .. } => "workspace",
            Self::Session(_) => "session",
            Self::Tab(_) => "tab",
        }
    }

    fn name_order(&self) -> u8 {
        match self {
            Self::Pane(_) => 0,
            Self::Window(_) => 1,
            Self::Workspace { .. } => 2,
            Self::Session(_) => 3,
            Self::Tab(_) => 4,
        }
    }

    pub fn pane(&self, nui: &Nui) -> Option<Location> {
        match self {
            Self::Pane(place) => place.resolve(nui, Level::Pane),
            Self::Window(place) => place.resolve(nui, Level::Window),
            Self::Workspace {
                first_window,
                index,
                name,
            } => {
                let at = first_window.resolve(nui, Level::Window)?;
                (at.workspace == *index && nui.workspace(at)?.name == *name)
                    .then(|| nui.descend(Level::Workspace, at))
            }
            Self::Session(id) => {
                nui.active_location(nui.sessions.iter().position(|s| s.id == *id)?)
            }
            Self::Tab(_) => None,
        }
    }

    pub fn terminal(&self, nui: &Nui) -> Option<(usize, u64)> {
        if let Self::Tab(place) = self {
            let (session, tab) = place.resolve(nui)?;
            return Some((session, tab.terminal));
        }
        let at = self.pane(nui)?;
        Some((at.session, nui.pane(at)?.terminal))
    }
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub target: Target,
    pub name: String,
    pub context: String,
    pub cwd: Option<String>,
    pub excerpt: Option<String>,
    /// Grapheme indices in the name, path, or excerpt of this column.
    pub marked: Vec<u32>,
}

pub type Results = [Vec<Hit>; 3];

pub fn matches(nui: &Nui, panels: &Panels, screens: &impl Screens, text: &str) -> Results {
    let query = Query::new(text);
    let needle = text.trim();
    let smart_case = needle.chars().any(char::is_uppercase);
    let needle = if smart_case {
        needle.into()
    } else {
        needle.to_lowercase()
    };
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut scratch = Vec::new();
    let mut ranked: [Vec<(u32, Hit)>; 3] = Default::default();
    // Main panes can mirror the same process, but each is a different portal.
    let mut content = HashMap::new();
    let mut add = |session, terminal: Option<&Terminal>, target, name: String, context| {
        let mut hit = Hit {
            target,
            name,
            context,
            cwd: terminal.and_then(|t| t.cwd.clone()),
            excerpt: None,
            marked: Vec::new(),
        };
        if let Some((score, marked)) = query.indexed(&hit.name, &mut matcher, &mut scratch) {
            let mut named = hit.clone();
            named.marked = marked;
            ranked[0].push((score, named));
        }
        let Some(terminal) = terminal else {
            return;
        };
        if let Some(path) = hit.cwd.as_deref()
            && let Some((score, marked)) = query.indexed(path, &mut matcher, &mut scratch)
        {
            let mut located = hit.clone();
            located.marked = marked;
            ranked[1].push((score, located));
        }
        if !needle.is_empty()
            && let Some((excerpt, marked)) = content
                .entry((session, terminal.id))
                .or_insert_with(|| {
                    let excerpt = text_match(
                        screens.screen_at(session, terminal.id)?,
                        &needle,
                        smart_case,
                    )?;
                    let marked = literal_indices(&excerpt, &needle, smart_case);
                    Some((excerpt, marked))
                })
                .clone()
        {
            hit.excerpt = Some(excerpt);
            hit.marked = marked;
            ranked[CONTENT].push((0, hit));
        }
    };
    let mut names = HashMap::new();
    for at in nui.locations() {
        if let (Some(place), Some(terminal)) = (Place::at(nui, Level::Pane, at), nui.shown(at)) {
            let name = nui.label(Level::Pane, at);
            names.insert(place, name.clone());
            add(
                at.session,
                Some(terminal),
                Target::Pane(place),
                name,
                context(nui, Level::Pane, at),
            );
        }
    }
    for (i, session) in nui.sessions.iter().enumerate() {
        add(
            i,
            None,
            Target::Session(session.id),
            session.name.clone(),
            String::new(),
        );
        for (workspace, ws) in session.workspaces.iter().enumerate() {
            let at = Location {
                session: i,
                workspace,
                ..Location::default()
            };
            if let Some(first_window) = Place::at(nui, Level::Window, at) {
                add(
                    i,
                    None,
                    Target::Workspace {
                        first_window,
                        index: workspace,
                        name: ws.name.clone(),
                    },
                    nui.label(Level::Workspace, at),
                    context(nui, Level::Workspace, at),
                );
            }
            for (window, w) in ws.windows.iter().enumerate() {
                let at = Location { window, ..at };
                add(
                    i,
                    None,
                    Target::Window(Place {
                        session: session.id,
                        uid: w.uid,
                    }),
                    nui.label(Level::Window, at),
                    context(nui, Level::Window, at),
                );
            }
        }
        for c in session
            .containers
            .iter()
            .filter(|c| panels.named(&c.name).is_some())
        {
            for (scope, tab) in c.all_tabs() {
                let Some(terminal) = session.terminal(tab.terminal) else {
                    continue;
                };
                let scope_name = match scope {
                    Scope::Global => "global".into(),
                    Scope::Local(uid) => {
                        let place = Place {
                            session: session.id,
                            uid,
                        };
                        let Some(name) = names.get(&place) else {
                            continue;
                        };
                        format!("pane {name}")
                    }
                };
                let target = Target::Tab(TabPlace {
                    session: session.id,
                    container: c.name.clone(),
                    scope,
                    terminal: tab.terminal,
                });
                add(
                    i,
                    Some(terminal),
                    target,
                    tab.name.clone(),
                    format!("{} › {} › {scope_name}", session.name, c.name),
                );
            }
        }
    }
    let [mut names, mut locations, content] = ranked;
    names.sort_by_key(|(score, hit)| (hit.target.name_order(), Reverse(*score)));
    locations.sort_by_key(|(score, _)| Reverse(*score));
    [names, locations, content].map(|hits| hits.into_iter().map(|(_, hit)| hit).collect())
}

fn context(nui: &Nui, level: Level, at: Location) -> String {
    Level::ALL[..level as usize]
        .iter()
        .map(|&parent| nui.label(parent, at))
        .collect::<Vec<_>>()
        .join(" › ")
}

fn literal_indices(text: &str, needle: &str, exact_case: bool) -> Vec<u32> {
    let folded;
    let haystack = if exact_case {
        text
    } else {
        folded = text.to_lowercase();
        &folded
    };
    let mut ranges = haystack.match_indices(needle).peekable();
    let mut end = 0;
    text.graphemes(true)
        .enumerate()
        .filter_map(|(i, grapheme)| {
            let start = end;
            end += if exact_case || grapheme.is_ascii() {
                grapheme.len()
            } else {
                grapheme
                    .chars()
                    .flat_map(char::to_lowercase)
                    .map(char::len_utf8)
                    .sum()
            };
            while ranges
                .peek()
                .is_some_and(|(at, matched)| at + matched.len() <= start)
            {
                ranges.next();
            }
            ranges
                .peek()
                .is_some_and(|(at, _)| *at < end)
                .then_some(i as u32)
        })
        .collect()
}

/// The latest matching line of the live screen or bounded history. Decode
/// styled history before matching so a color change cannot split a word.
fn text_match(screen: &Screen, needle: &str, exact_case: bool) -> Option<String> {
    let parser = lock(screen);
    let mut folded = String::new();
    let mut matches = |line: &str| {
        if exact_case {
            return line.contains(needle);
        }
        if line.is_ascii() {
            folded.clear();
            folded.push_str(line);
            folded.make_ascii_lowercase();
            folded.contains(needle)
        } else {
            line.to_lowercase().contains(needle)
        }
    };
    if let Some(line) = parser
        .screen()
        .contents()
        .lines()
        .rev()
        .find(|line| matches(line))
    {
        return Some(line.trim().into());
    }
    let mut plain = String::new();
    for line in parser.callbacks().history.recent_rows() {
        let line = if line.contains('\x1b') {
            plain.clear();
            plain.extend(vt100::capture::basic_formatted_to_plain(line));
            &plain
        } else {
            line
        };
        if matches(line) {
            return Some(line.trim().into());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        num::NonZeroU16,
        sync::{Arc, Mutex},
    };

    #[test]
    fn names_group_by_level_before_score_and_parents_open_their_active_pane() {
        struct NoScreens;
        impl Screens for NoScreens {
            fn screen_at(&self, _: usize, _: u64) -> Option<&Screen> {
                None
            }
        }

        let mut nui = Nui::default();
        nui.add_session("mark", "sh", None);
        let ws = &mut nui.sessions[0].workspaces[0];
        ws.name = Some("mark-workspace".into());
        let w = &mut ws.windows[0];
        w.name = Some("mark-window".into());
        w.panes[0].name = Some("m.a.r.k pane".into());
        w.panes.push(crate::state::Pane {
            name: Some("second".into()),
            terminal: w.panes[0].terminal,
            ..Default::default()
        });
        w.active = 1;
        nui.normalize().unwrap();

        let [names, locations, content] = matches(&nui, &Panels::default(), &NoScreens, "mark");
        assert_eq!(
            names
                .iter()
                .map(|hit| hit.target.kind())
                .collect::<Vec<_>>(),
            ["pane", "window", "workspace", "session"]
        );
        assert_eq!(names[0].marked, [0, 2, 4, 6]);
        assert_eq!(names[0].target.pane(&nui).unwrap().pane, 0);
        for hit in &names[1..] {
            assert_eq!(hit.target.pane(&nui).unwrap().pane, 1);
        }
        assert!(locations.is_empty() && content.is_empty());
    }

    #[test]
    fn name_location_and_retained_output_are_separate_and_keep_the_same_target() {
        let mut nui = Nui::default();
        nui.add_session("main", "sh", Some("/tmp/needle".into()));
        let ws = &mut nui.sessions[0].workspaces[0];
        ws.name = Some("work".into());
        ws.windows[0].name = Some("window".into());
        ws.windows[0].panes[0].name = Some("needle".into());
        nui.normalize().unwrap();
        let mut parser = vt100::Parser::new_with_callbacks(
            NonZeroU16::new(2).unwrap(),
            NonZeroU16::new(20).unwrap(),
            0,
            crate::runtime::Replies::default(),
        );
        parser.process(b"ne\x1b[31medle\x1b[0m\r\nnext\r\nlast");
        struct TestScreen(Screen);
        impl Screens for TestScreen {
            fn screen_at(&self, _: usize, _: u64) -> Option<&Screen> {
                Some(&self.0)
            }
        }
        let screens = TestScreen(Arc::new(Mutex::new(parser)));
        let panels = Panels::default();
        let found = matches(&nui, &panels, &screens, "needle");
        assert_eq!(found.each_ref().map(Vec::len), [1, 1, 1]);
        assert_eq!(found[0][0].target, found[2][0].target);
        assert_eq!(found[2][0].excerpt.as_deref(), Some("needle"));
        assert_eq!(found[0][0].marked, [0, 1, 2, 3, 4, 5]);
        assert_eq!(found[1][0].marked, [5, 6, 7, 8, 9, 10]);
        assert_eq!(found[2][0].marked, [0, 1, 2, 3, 4, 5]);
        assert_eq!(
            matches(&nui, &panels, &screens, "ndle")
                .each_ref()
                .map(Vec::len),
            [1, 1, 0]
        );
        assert!(matches(&nui, &panels, &screens, "NEEDLE")[2].is_empty());
        assert!(matches(&nui, &panels, &screens, "31m")[2].is_empty());
    }
}
