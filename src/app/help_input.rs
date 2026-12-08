//! Help is private to this viewer and leaves the surface beneath it in place.
use ratatui::crossterm::event::{KeyEvent, KeyEventKind};

use super::App;
use crate::{container::Row, help, keys, panels::Surface, state::Operation};

impl App {
    pub(super) fn help_input(&mut self, client: u64, key: &KeyEvent) -> Result<bool, String> {
        let open = self.outer.get(&client).is_some_and(|o| o.help.is_some());
        if !open && !self.can_help(client) {
            return Ok(false);
        }
        let (_, d) = self.decoration(client, self.key_surface(client))?;
        let o = self.outer.entry(client).or_default();
        if let Some(help) = &mut o.help {
            if !help.key(key, &d) {
                o.help = None;
            }
            self.dirty = true;
            return Ok(true);
        }
        if keys::notation(key).is_some_and(|k| d.binds("help", &k)) {
            if key.kind == KeyEventKind::Press {
                self.cancel_pointer(client);
                let o = self.outer.get_mut(&client).unwrap();
                o.help = Some(help::Popup::default());
                o.escapes.reset();
                o.pending_back = None;
                self.dirty = true;
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn can_help(&self, client: u64) -> bool {
        let Some(c) = self.catalog.client(client) else {
            return false;
        };
        if self.editor_terminal(client).is_some() || self.outer[&client].split_prefix {
            return false;
        }
        if let Some(search) = &c.pane_search {
            return !search.editing;
        }
        if c.visual.is_some() {
            return true;
        }
        if let Some(p) = self.catalog.front(client)
            && self.container_row(client, &p.name) != Row::Content
        {
            return self.front_insert_tab(client).is_none()
                && c.tab_prompt
                    .as_ref()
                    .is_none_or(|prompt| prompt.target.container != p.name);
        }
        let surface = self.key_surface(client);
        if surface == Some(Surface::Navigation)
            && let Some(nav) = &c.navigation
            && (matches!(
                nav.operation,
                Some(Operation::Create { .. } | Operation::Rename { .. })
            ) || nav.search.as_ref().is_some_and(|search| search.editing))
        {
            return false;
        }
        surface.is_some() || self.outer[&client].normal
    }

    pub(super) fn key_surface(&self, client: u64) -> Option<Surface> {
        self.catalog.client(client)?.direct.or_else(|| {
            self.catalog
                .front(client)
                .filter(|p| self.container_row(client, &p.name) == Row::Content)
                .map(|p| p.surface)
        })
    }
}
