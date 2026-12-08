//! Commands of the main view and the pane-to-pane merge gesture.
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::App;
use crate::{
    decoration::Decoration,
    keys,
    split::Axis,
    state::{Level, Nui, Place, StateRepresentation, Status},
};

impl App {
    pub(super) fn main_key(
        &mut self,
        client: u64,
        key: &KeyEvent,
        notation: &str,
        nui: &Nui,
        d: &Decoration,
    ) -> Result<bool, String> {
        if d.binds("normal", notation) {
            if key.kind == KeyEventKind::Press {
                // Sending a bare Escape to a line editor makes its next
                // key a Meta chord instead of text. Reserve it for Normal.
                self.outer.entry(client).or_default().normal = true;
                self.dirty = true;
            }
            return Ok(true);
        }
        if d.binds("send-escape", notation) {
            if let Some(at) = nui.location()
                && let Some(t) = nui.shown(at).filter(|t| t.status == Status::Running)
            {
                let session = nui.sessions[at.session].id;
                self.input_owner(session, t.id, client);
                let rt = &self.owners[&session].runtime;
                let escape = KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, key.kind);
                rt.write(t.id, &keys::encode(&escape, rt.keys(t.id)));
            }
            return Ok(true);
        }
        if self.outer[&client].normal && d.binds("insert", notation) {
            if key.kind == KeyEventKind::Press {
                self.outer.get_mut(&client).unwrap().normal = false;
                self.dirty = true;
            }
            return Ok(true);
        }
        let Some(at) = nui.location() else {
            return Ok(false);
        };
        let Some(place) = Place::at(nui, Level::Pane, at) else {
            return Ok(false);
        };
        let split = nui
            .window(at)
            .is_some_and(|w| w.split_group(place.uid).is_some());
        if d.binds("split", notation) {
            if key.kind == KeyEventKind::Press {
                let outer = self.outer.get_mut(&client).unwrap();
                outer.split_prefix = true;
                outer.escapes.reset();
                self.dirty = true;
            }
        } else if d.binds("split-fullscreen", notation) {
            if split && key.kind == KeyEventKind::Press {
                let outer = self.outer.get_mut(&client).unwrap();
                outer.zoom = (outer.zoom != Some(place)).then_some(place);
                self.dirty = true;
            }
        } else if d.binds("split-detach", notation) {
            if split && key.kind == KeyEventKind::Press {
                let mut next = nui.clone();
                next.detach_split(at)?;
                self.outer.get_mut(&client).unwrap().zoom = None;
                self.commit(client, next)?;
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn split_input(&mut self, client: u64, key: &KeyEvent) -> Result<bool, String> {
        let o = self.outer.entry(client).or_default();
        if !o.split_prefix {
            return Ok(false);
        }
        if key.kind != KeyEventKind::Press {
            return Ok(true);
        }
        o.split_prefix = false;
        self.dirty = true;
        let axis = match keys::notation(key).as_deref() {
            Some("s") => Axis::Horizontal,
            Some("v") => Axis::Vertical,
            _ => return Ok(true),
        };
        let mut next = self.projection(Some(client));
        let Some(at) = next.location() else {
            return Ok(true);
        };
        next.split_pane(at, axis, &self.shell)?;
        self.commit_view(client, next, true)?;
        Ok(true)
    }

    pub(super) fn merge_input(
        &mut self,
        client: u64,
        notation: &str,
        next: &mut Nui,
        d: &Decoration,
    ) -> Result<bool, String> {
        let Some(nav) = &next.navigation else {
            return Ok(false);
        };
        if next.representation != StateRepresentation::Native
            || nav.operation.is_some()
            || nav.search.is_some()
        {
            return Ok(false);
        }
        let outer = self.outer.get_mut(&client).unwrap();
        if let Some(source) = outer.merge_source {
            if d.binds("back", notation) {
                outer.merge_source = None;
                next.message = None;
                self.commit(client, std::mem::take(next))?;
                return Ok(true);
            }
            if d.binds("enter", notation) {
                let target = Place::at(next, nav.focus, nav.cursor)
                    .filter(|_| nav.focus == Level::Pane)
                    .ok_or("choose a pane as the split target")?;
                let at = next.merge_pane(source, target)?;
                next.navigation.as_mut().unwrap().cursor = at;
                outer.merge_source = None;
                next.message = None;
                self.commit(client, std::mem::take(next))?;
                return Ok(true);
            }
            // Keep the source while the cursor moves. Don't start a second
            // operation on it or change representation mid-gesture.
            return Ok(!["left", "right", "next", "previous", "workspace", "pane"]
                .into_iter()
                .any(|a| d.binds(a, notation)));
        }
        if d.binds("split-merge", notation) && nav.focus == Level::Pane {
            outer.merge_source = Place::at(next, Level::Pane, nav.cursor);
            next.message = None;
            self.commit(client, std::mem::take(next))?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn focus_split_click(&mut self, client: u64, target: Place) -> Result<(), String> {
        let mut next = self.projection(Some(client));
        if let Some(at) = target.resolve(&next, Level::Pane)
            && Some(at) != next.location()
            && next
                .window(at)
                .is_some_and(|w| w.split_group(target.uid).is_some())
        {
            next.focus(at);
            self.commit(client, next)?;
        }
        Ok(())
    }
}
