//! Commands of the main view and the pane-to-pane merge gesture.
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
};

use super::App;
use crate::{
    decoration::{Decoration, Theme},
    keys,
    layout::{self, Direction},
    line_input,
    split::Axis,
    state::{Level, Nui, Place, StateRepresentation, Status},
    ui,
};

pub(super) struct PanePrompt {
    pub place: Place,
    // No input means close. Rename starts with the pane's explicit name.
    input: Option<String>,
    caret: Option<usize>,
}

impl PanePrompt {
    pub(super) fn draw(&self, frame: &mut Frame, nui: &Nui, theme: &Theme) {
        if let Some(at) = self.place.resolve(nui, Level::Pane) {
            ui::pane_prompt(
                frame,
                &nui.label(Level::Pane, at),
                self.input.as_deref().map(|text| (text, self.caret)),
                theme,
            );
        }
    }
}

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
                outer.pane_prefix = true;
                outer.nav_key.reset();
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

    pub(super) fn pane_prefix_input(
        &mut self,
        client: u64,
        key: &KeyEvent,
    ) -> Result<bool, String> {
        let outer = self.outer.entry(client).or_default();
        if !outer.pane_prefix {
            return Ok(false);
        }
        if key.kind != KeyEventKind::Press {
            return Ok(true);
        }
        outer.pane_prefix = false;
        // Don't let a held follow-up start typing in a newly focused pane or prompt.
        outer.pane_command_key = Some(key.code);
        self.dirty = true;
        let mut next = self.projection(Some(client));
        let Some(at) = next.location() else {
            return Ok(true);
        };
        let pane = next.pane(at).unwrap();
        let place = Place {
            session: next.sessions[at.session].id,
            uid: pane.uid,
        };
        let action = keys::notation(key);
        let direction = match action.as_deref() {
            Some("h" | "left") => Some(Direction::Left),
            Some("j" | "down") => Some(Direction::Down),
            Some("k" | "up") => Some(Direction::Up),
            Some("l" | "right") => Some(Direction::Right),
            _ => None,
        };
        if let Some(direction) = direction {
            if let Some(target) = layout::neighbor(&self.outer[&client].panes, place, direction) {
                self.focus_pane(client, target)?;
            }
        } else {
            match action.as_deref() {
                Some(action @ ("s" | "v")) => {
                    let axis = if action == "s" {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    };
                    next.split_pane(at, axis, &self.shell)?;
                    self.commit_view(client, next, true)?;
                }
                Some(action @ ("r" | "x")) => {
                    self.outer.get_mut(&client).unwrap().pane_prompt = Some(PanePrompt {
                        place,
                        input: (action == "r").then(|| pane.name.clone().unwrap_or_default()),
                        caret: None,
                    });
                }
                Some("y") => {
                    if let Some(report) = &pane.pi_session
                        && self.catalog.activities.tracks_pi(&report.command)
                    {
                        self.copy_pi_session(client, report.id.clone());
                    }
                }
                _ => {}
            }
        }
        Ok(true)
    }

    pub(super) fn pane_prompt_key(&mut self, client: u64, key: &KeyEvent) -> Result<bool, String> {
        let pending = &mut self.outer.get_mut(&client).unwrap().pane_prompt;
        let Some(prompt) = pending else {
            return Ok(false);
        };
        if key.kind == KeyEventKind::Release {
            return Ok(true);
        }
        match keys::notation(key).as_deref() {
            Some("esc") => *pending = None,
            Some("enter") if key.kind == KeyEventKind::Press => {
                let prompt = pending.take().unwrap();
                let mut next = self.projection(Some(client));
                if let Some(at) = prompt.place.resolve(&next, Level::Pane) {
                    if let Some(name) = prompt.input {
                        next.rename(Level::Pane, at, &name)?;
                    } else {
                        // Prefer a survivor of the same split over another window slot.
                        let sibling = next.window(at).and_then(|w| {
                            let split = &w.splits[w.split_group(prompt.place.uid)?];
                            w.panes[at.pane + 1..]
                                .iter()
                                .chain(w.panes[..at.pane].iter().rev())
                                .find(|p| split.contains(p.uid))
                                .map(|p| Place {
                                    uid: p.uid,
                                    ..prompt.place
                                })
                        });
                        next.remove(Level::Pane, at);
                        if let Some(at) = sibling.and_then(|p| p.resolve(&next, Level::Pane)) {
                            next.focus(at);
                        }
                    }
                    self.commit(client, next)?;
                }
            }
            _ => {
                if let Some(text) = &mut prompt.input {
                    line_input::key(text, &mut prompt.caret, key);
                }
            }
        }
        self.dirty = true;
        Ok(true)
    }

    pub(super) fn pane_prompt_paste(&mut self, client: u64, text: &str) -> bool {
        let Some(prompt) = &mut self.outer.get_mut(&client).unwrap().pane_prompt else {
            return false;
        };
        if let Some(input) = &mut prompt.input {
            self.dirty |= line_input::insert(input, &mut prompt.caret, text);
        }
        true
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

    pub(super) fn focus_pane(&mut self, client: u64, target: Place) -> Result<(), String> {
        let mut next = self.projection(Some(client));
        if let Some(at) = target.resolve(&next, Level::Pane)
            && Some(at) != next.location()
        {
            next.focus(at);
            self.commit(client, next)?;
        }
        Ok(())
    }
}
