//! The global pane search sits above every surface and enters targets by identity.
use ratatui::crossterm::event::{KeyEvent, KeyEventKind};

use super::{App, SessionScreens};
use crate::{
    container::Scope,
    global_search::{self, Popup, Target},
    keys, line_input,
    panels::Surface,
    state::{Level, Place},
};

impl App {
    /// Typed keys don't reach the surface beneath an open search, even if it
    /// is an insert-mode tab, frozen selection, or the private editor.
    pub(super) fn search_input(&mut self, client: u64, key: &KeyEvent) -> Result<bool, String> {
        let Some(c) = self.catalog.client(client) else {
            return Ok(false);
        };
        let k = keys::notation(key).unwrap_or_default();
        if self
            .library
            .is_search_key(c.profile.as_deref(), &self.owners[&c.session].layer, &k)
        {
            if key.kind == KeyEventKind::Press {
                if c.pane_search.is_some() {
                    self.dismiss_search(client);
                } else {
                    let nui = self.projection(Some(client));
                    if let Some(origin) = nui
                        .location()
                        .and_then(|at| Place::at(&nui, Level::Pane, at))
                    {
                        self.catalog.client_mut(client).unwrap().pane_search =
                            Some(Popup::new(origin));
                        self.cancel_pointer(client);
                        let outer = self.outer.entry(client).or_default();
                        outer.escapes.reset();
                        outer.pending_back = None;
                        self.refresh_search(client, true);
                    }
                }
            }
            return Ok(true);
        }
        if c.pane_search.is_none() {
            return Ok(false);
        }
        if key.kind == KeyEventKind::Release {
            return Ok(true);
        }
        let (_, d) = self.decoration(client, None)?;
        if k == "esc" || d.binds("back", &k) {
            self.dismiss_search(client);
        } else if k == "enter" || d.binds("enter", &k) {
            if key.kind == KeyEventKind::Press
                && let Some(popup) = self
                    .catalog
                    .client(client)
                    .and_then(|c| c.pane_search.as_ref())
                && let Some(hit) = popup.hit(&self.outer[&client].search_results)
            {
                self.portal(client, popup.origin, hit.target.clone())?;
            }
        } else {
            let popup = self
                .catalog
                .client_mut(client)
                .unwrap()
                .pane_search
                .as_mut()
                .unwrap();
            let mut refresh = false;
            if k == "tab" || k == "backtab" {
                if key.kind == KeyEventKind::Press {
                    popup.editing = !popup.editing;
                }
            } else if popup.editing {
                if matches!(k.as_str(), "up" | "down") {
                    popup.editing = false;
                    let rows = if k == "up" { -1 } else { 1 };
                    popup.step(0, rows, &self.outer[&client].search_results);
                } else {
                    refresh = line_input::key(&mut popup.query, &mut popup.caret, key);
                }
            } else if d.binds("search", &k) {
                popup.editing = true;
            } else {
                for (action, columns, rows) in [
                    ("left", -1, 0),
                    ("right", 1, 0),
                    ("previous", 0, -1),
                    ("next", 0, 1),
                ] {
                    if d.binds(action, &k) {
                        popup.step(columns, rows, &self.outer[&client].search_results);
                        break;
                    }
                }
            }
            if refresh {
                self.refresh_search(client, true);
            }
            self.dirty = true;
        }
        Ok(true)
    }

    pub(super) fn search_paste(&mut self, client: u64, text: &str) -> bool {
        let Some(popup) = self
            .catalog
            .client_mut(client)
            .and_then(|c| c.pane_search.as_mut())
        else {
            return false;
        };
        if popup.editing && line_input::insert(&mut popup.query, &mut popup.caret, text) {
            self.refresh_search(client, true);
        }
        true
    }

    /// Results are captured on query edits, not on every terminal repaint.
    pub(super) fn refresh_search(&mut self, client: u64, reset: bool) {
        let Some(popup) = self
            .catalog
            .client(client)
            .and_then(|c| c.pane_search.as_ref())
        else {
            return;
        };
        let nui = self.projection(Some(client));
        let screens = SessionScreens {
            order: &self.catalog.sessions,
            owners: &self.owners,
        };
        let results = global_search::matches(&nui, &self.catalog.panels, &screens, &popup.query);
        let popup = self
            .catalog
            .client_mut(client)
            .unwrap()
            .pane_search
            .as_mut()
            .unwrap();
        if reset {
            popup.reset_matches(&results);
        } else {
            for (at, hits) in popup.selected.iter_mut().zip(&results) {
                *at = (*at).min(hits.len().saturating_sub(1));
            }
        }
        self.outer.entry(client).or_default().search_results = results;
        self.dirty = true;
    }

    fn dismiss_search(&mut self, client: u64) {
        self.catalog.client_mut(client).unwrap().pane_search = None;
        let outer = self.outer.entry(client).or_default();
        outer.search_results = Default::default();
        outer.escapes.reset();
        self.dirty = true;
    }

    fn portal(&mut self, client: u64, origin: Place, target: Target) -> Result<(), String> {
        let mut next = self.projection(Some(client));
        let mut panel = None;
        match target {
            Target::Tab(place) => {
                let Some((session, _)) = place.resolve(&next) else {
                    return self.missing_target(client);
                };
                panel = self.catalog.panels.named(&place.container).cloned();
                let at = match place.scope {
                    Scope::Global => {
                        // Shared tabs do not point at a particular pane. Keep
                        // the origin if it belongs to the owning session.
                        (origin.session == place.session)
                            .then(|| origin.resolve(&next, Level::Pane))
                            .flatten()
                            .or_else(|| next.active_location(session))
                    }
                    Scope::Local(uid) => Place {
                        session: place.session,
                        uid,
                    }
                    .resolve(&next, Level::Pane),
                };
                let Some(at) = at.filter(|_| panel.is_some()) else {
                    return self.missing_target(client);
                };
                next.focus(at);
                let owner = &mut next.sessions[session];
                let container = owner.container_mut(&place.container).unwrap();
                container.row = place.scope.row();
                let tabs = container.tabs_mut(place.scope).unwrap();
                tabs.active = tabs.index(place.terminal).unwrap();
                owner
                    .terminals
                    .iter_mut()
                    .find(|t| t.id == place.terminal)
                    .unwrap()
                    .start();
            }
            target => {
                let Some(at) = target.pane(&next) else {
                    return self.missing_target(client);
                };
                next.enter(at);
            }
        }
        self.dismiss_search(client);
        self.end_visual(client);
        let outer = self.outer.entry(client).or_default();
        if let Some(editor) = &mut outer.editor {
            editor.suspended = true;
        }
        let c = self.catalog.client_mut(client).unwrap();
        c.direct = None;
        if panel.is_none() || c.session != next.sessions[next.attached].id {
            c.overlays = Default::default();
            c.visits.open = false;
        }
        if let Some(panel) = panel {
            c.overlays.raise(&panel.name);
            if panel.surface == Surface::Visits {
                c.visits.open = true;
            }
            let overlays = c.overlays.clone();
            if overlays
                .showing(&self.catalog.panels, Surface::Navigation)
                .is_some()
            {
                let c = self.catalog.client_mut(client).unwrap();
                if c.navigation.is_some() {
                    next.navigation = c.navigation.clone();
                } else {
                    c.nav_tabs.open(&mut next);
                }
            }
        }
        self.commit(client, next)
    }

    fn missing_target(&mut self, client: u64) -> Result<(), String> {
        self.refresh_search(client, true);
        Err("that search target is gone".into())
    }
}
