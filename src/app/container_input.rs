//! Route the input of the container's focused row, not of its content surface.
use std::collections::{BTreeMap, BTreeSet};

use ratatui::crossterm::event::{KeyEvent, KeyEventKind};

use super::App;
use crate::{
    container::{Prompt, Row, Scope, Tab, TabPlace, Tabs},
    decoration::Decoration,
    keys, line_input,
    panels::Panel,
    runtime::Scroll,
    state::{Fact, Nui, Operation, Status},
};

impl App {
    /// A file edit, another viewer entering a pane, or a terminal exit can
    /// open a container too. Initialize its missing rows through the owner.
    pub(super) fn ensure_containers(&mut self) {
        let mut missing = BTreeMap::<_, BTreeSet<_>>::new();
        for c in &self.catalog.clients {
            let Some(owner) = self.owners.get(&c.session) else {
                continue;
            };
            let Some(pane) = owner.state.active_pane() else {
                continue;
            };
            for name in c.overlays.names() {
                if owner.state.need_container(name, pane.uid) {
                    missing
                        .entry((c.session, pane.uid))
                        .or_default()
                        .insert(name);
                }
            }
        }
        let mut errors = Vec::new();
        for ((session, pane), names) in missing {
            let owner = self.owners.get_mut(&session).unwrap();
            let mut nui = Nui {
                sessions: vec![owner.state.clone()],
                ..Nui::default()
            };
            // Use the pane's current directory even if it just changed between ticks.
            if let Some(id) = owner.state.active_terminal()
                && let Some(seen) = owner.runtime.observe(id)
            {
                nui.apply(Fact::Observed(id, seen));
            }
            let mut next = nui.sessions.remove(0);
            let result = names
                .into_iter()
                .try_for_each(|name| next.open_container(name, pane, &self.shell))
                .and_then(|()| owner.commit(next, &self.library));
            if let Err(error) = result {
                errors.push(error);
            }
        }
        for error in errors {
            self.broadcast(error);
        }
    }

    pub(super) fn container_row(&self, client: u64, panel: &str) -> Row {
        self.catalog
            .client(client)
            .and_then(|c| self.owners.get(&c.session))
            .and_then(|owner| owner.state.container(panel))
            .map_or(Row::Content, |c| c.row)
    }

    fn focused_tabs(&self, client: u64, name: &str) -> Option<(u64, Scope, &Tabs)> {
        let c = self.catalog.client(client)?;
        let session = &self.owners.get(&c.session)?.state;
        let container = session.container(name)?;
        let scope = container.row.scope(session.active_pane()?.uid)?;
        Some((c.session, scope, container.tabs(scope)?))
    }

    pub(super) fn front_tab(&self, client: u64) -> Option<(u64, &Tab)> {
        let panel = self.catalog.front(client)?;
        let (session, _, tabs) = self.focused_tabs(client, &panel.name)?;
        Some((session, tabs.selected()?))
    }

    pub(super) fn front_insert_tab(&self, client: u64) -> Option<(u64, u64)> {
        let (session, tab) = self.front_tab(client)?;
        tab.insert.then_some((session, tab.terminal))
    }

    pub(super) fn row_step(d: &Decoration, key: &str) -> Option<isize> {
        if d.binds("next-row", key) {
            Some(1)
        } else if d.binds("previous-row", key) {
            Some(-1)
        } else {
            None
        }
    }

    pub(super) fn terminal_row_key(
        &mut self,
        client: u64,
        panel: &Panel,
        mut next: Nui,
        key: KeyEvent,
        notation: &str,
        d: &Decoration,
    ) -> Result<(), String> {
        let Some((id, scope, tabs)) = self.focused_tabs(client, &panel.name) else {
            return Ok(());
        };
        let selected = tabs.selected().cloned();
        let attached = next.attached;
        let session = &mut next.sessions[attached];
        let is_here = |target: &TabPlace| target.matches(id, &panel.name, scope);
        if self
            .catalog
            .client(client)
            .unwrap()
            .tab_prompt
            .as_ref()
            .is_some_and(|p| is_here(&p.target))
        {
            return self.tab_prompt_key(client, next, &key, notation);
        }
        let place = selected.as_ref().map(|tab| TabPlace {
            session: id,
            container: panel.name.clone(),
            scope,
            terminal: tab.terminal,
        });
        if let Some(tab) = &selected {
            let running = session
                .terminal(tab.terminal)
                .is_some_and(|t| t.status == Status::Running);
            if d.binds("scroll-up", notation) || d.binds("scroll-down", notation) {
                let panels = self.panels(client);
                if let Some(panel) = panels.named(&panel.name)
                    && let Some(render) = self.peers[&client].render.as_ref()
                {
                    let row = scope.row();
                    let rows =
                        crate::ui::container_rows(panel.area(render.cells().area), panel, row);
                    let body = crate::ui::terminal_body(rows[row as usize]);
                    if !body.is_empty() {
                        self.scroll_tab(
                            client,
                            id,
                            tab.terminal,
                            body.height,
                            Scroll::Page {
                                up: d.binds("scroll-up", notation),
                            },
                        );
                    }
                }
                return Ok(());
            }
            if tab.insert && d.binds("normal", notation) {
                if key.kind == KeyEventKind::Press {
                    let tabs = session
                        .container_mut(&panel.name)
                        .unwrap()
                        .tabs_mut(scope)
                        .unwrap();
                    tabs.tabs[tabs.active].insert = false;
                    return self.commit(client, next);
                }
                return Ok(());
            }
            if !running && d.binds("enter", notation) {
                session
                    .terminals
                    .iter_mut()
                    .find(|t| t.id == tab.terminal)
                    .unwrap()
                    .start();
                return self.commit(client, next);
            }
            if tab.insert {
                if running {
                    self.input_tab(client, id, tab.terminal);
                    let runtime = &self.owners[&id].runtime;
                    runtime.write(
                        tab.terminal,
                        &keys::encode(&key, runtime.keys(tab.terminal)),
                    );
                }
                return Ok(());
            }
        }
        let container = session.container_mut(&panel.name).unwrap();
        if let Some(step) = Self::row_step(d, notation) {
            container.row = container.row.step(step);
            return self.commit(client, next);
        }
        let tabs = container.tabs_mut(scope).unwrap();
        let has = |action| d.binds(action, notation);
        if has("previous-tab") || has("next-tab") {
            tabs.step(if has("previous-tab") { -1 } else { 1 });
        } else if has("raise") || has("lower") {
            tabs.reorder(if has("raise") { -1 } else { 1 });
        } else if key.kind != KeyEventKind::Press {
            return Ok(());
        } else if has("back") {
            let c = self.catalog.client_mut(client).unwrap();
            if c.tab_cut.as_ref().is_some_and(is_here) {
                c.tab_cut = None;
                self.dirty = true;
                return Ok(());
            }
            self.catalog.toggle_panel(client, panel, &mut next);
        } else if has("paste") || has("paste-before") {
            let c = self.catalog.client_mut(client).unwrap();
            let cut = c
                .tab_cut
                .as_ref()
                .filter(|p| is_here(p))
                .ok_or("cut a tab in this row first")?;
            if place.is_none_or(|p| p.terminal == cut.terminal) {
                return Err("choose another tab to paste next to".into());
            }
            tabs.move_here(cut.terminal, has("paste-before"));
            c.tab_cut = None;
        } else if has("add") {
            let terminal = session.add_tab(&panel.name, scope, &self.shell)?;
            self.catalog.client_mut(client).unwrap().tab_prompt = Some(Prompt {
                target: TabPlace {
                    session: id,
                    container: panel.name.clone(),
                    scope,
                    terminal,
                },
                operation: Operation::Create {
                    input: String::new(),
                },
                caret: None,
            });
        } else if let (Some(place), Some(tab)) = (place, selected) {
            if has("insert") {
                tabs.tabs[tabs.active].insert = true;
                session
                    .terminals
                    .iter_mut()
                    .find(|t| t.id == tab.terminal)
                    .unwrap()
                    .start();
            } else if has("cut") {
                self.catalog.client_mut(client).unwrap().tab_cut = Some(place);
                self.dirty = true;
                return Ok(());
            } else {
                let operation = if has("rename") {
                    Operation::Rename { input: tab.name }
                } else if has("remove") {
                    Operation::Remove
                } else if has("stop") {
                    Operation::Stop
                } else {
                    return Ok(());
                };
                self.catalog.client_mut(client).unwrap().tab_prompt = Some(Prompt {
                    target: place,
                    operation,
                    caret: None,
                });
                self.dirty = true;
                return Ok(());
            }
        } else {
            return Ok(());
        }
        self.commit(client, next)
    }

    fn tab_prompt_key(
        &mut self,
        client: u64,
        mut next: Nui,
        key: &KeyEvent,
        notation: &str,
    ) -> Result<(), String> {
        let pending = &mut self.catalog.client_mut(client).unwrap().tab_prompt;
        if notation == "esc" {
            *pending = None;
        } else if notation == "enter" {
            let Prompt {
                target, operation, ..
            } = pending.take().unwrap();
            if let Some((i, _)) = target.resolve(&next) {
                let session = &mut next.sessions[i];
                match operation {
                    Operation::Create { input } | Operation::Rename { input } => {
                        let name = input.trim();
                        if !name.is_empty() {
                            let tabs = session
                                .container_mut(&target.container)
                                .unwrap()
                                .tabs_mut(target.scope)
                                .unwrap();
                            let index = tabs.index(target.terminal).unwrap();
                            tabs.tabs[index].name = name.into();
                        }
                    }
                    Operation::Remove => session.remove_tab(&target),
                    Operation::Stop => {
                        let t = session
                            .terminals
                            .iter_mut()
                            .find(|t| t.id == target.terminal)
                            .unwrap();
                        if t.status == Status::Running {
                            t.status = Status::Stopped;
                        }
                    }
                }
                return self.commit(client, next);
            }
        } else if let Some(prompt) = pending
            && let Some(input) = prompt.operation.input_mut()
        {
            line_input::key(input, &mut prompt.caret, key);
        }
        self.dirty = true;
        Ok(())
    }

    fn input_tab(&mut self, client: u64, session: u64, terminal: u64) {
        self.outer
            .entry(client)
            .or_default()
            .tab_scrolls
            .remove(&(session, terminal));
        self.input_owner(session, terminal, client);
        self.dirty = true;
    }

    /// The caller already checked that the front row is a terminal row.
    pub(super) fn paste_tab(&mut self, client: u64, name: &str, text: &str) {
        let Some((session, scope, tabs)) = self.focused_tabs(client, name) else {
            return;
        };
        let insert = tabs.selected().filter(|t| t.insert).map(|t| t.terminal);
        if let Some(p) = self
            .catalog
            .client_mut(client)
            .unwrap()
            .tab_prompt
            .as_mut()
            .filter(|p| p.target.matches(session, name, scope))
        {
            if let Some(input) = p.operation.input_mut() {
                self.dirty |= line_input::insert(input, &mut p.caret, text);
            }
        } else if let Some(id) = insert {
            self.input_tab(client, session, id);
            self.owners[&session].runtime.paste(id, text);
        }
    }

    pub(super) fn scroll_tab(
        &mut self,
        client: u64,
        session: u64,
        terminal: u64,
        height: u16,
        input: Scroll,
    ) {
        let scrolls = &mut self.outer.entry(client).or_default().tab_scrolls;
        let key = (session, terminal);
        let mark = scrolls.get(&key).copied();
        let next = self.owners[&session]
            .runtime
            .scroll(terminal, height, mark, input);
        if let Some(next) = next {
            scrolls.insert(key, next);
        } else {
            scrolls.remove(&key);
        }
        self.dirty |= next != mark;
    }
}
