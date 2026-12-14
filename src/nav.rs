//! The navigation panel, yazi style: a representation of the state in
//! sections, shown as a tab; `[` and `]` switch them, and the panel opens on
//! the one it showed last. The native one has a section per level, sessions
//! to panes; the fs one is in `folders`.
//!
//! Like everything else it only changes the state: the panel is drawn from
//! `Nui::navigation`, and its operations are the ones of the state. Every
//! representation points to the terminal of the hovered pane, so the next
//! one shown points to it too.

#[cfg(test)]
use ratatui::crossterm::event::KeyModifiers;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

use crate::state::{Level, Location, Navigation, Nui, Operation, StateRepresentation};
use crate::{folders, line_input, search};

pub mod ls_all;
pub mod tabs;

/// What a key in the panel asks of the application, beyond the state.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Stay,
    Quit,
    Shutdown,
}

/// Open the panel at the location of the person.
pub fn open(nui: &mut Nui) {
    if let Some(cursor) = nui.location() {
        nui.navigation = Some(at_pane(cursor));
    }
}

fn at_pane(cursor: Location) -> Navigation {
    Navigation {
        focus: Level::Pane,
        cursor,
        folder: None,
        operation: None,
        caret: None,
        search: None,
    }
}

/// Close the panel: back to where the person was.
pub fn close(nui: &mut Nui) {
    nui.navigation = None;
}

/// Handle a key of the panel; new terminals run `shell`.
pub fn key(nui: &mut Nui, key: &KeyEvent, shell: &str) -> Outcome {
    let Some(Navigation {
        focus,
        cursor,
        operation,
        ..
    }) = nui.navigation.clone()
    else {
        return Outcome::Stay;
    };
    let representation = nui.representation;
    nui.message = None;
    if nui
        .navigation
        .as_ref()
        .is_some_and(|nav| nav.search.is_some())
    {
        return search::key(nui, key);
    }
    match operation {
        Some(operation @ (Operation::Rename { .. } | Operation::Create { .. })) => match key.code {
            KeyCode::Esc => set_operation(nui, None),
            KeyCode::Enter => {
                if let Err(error) = approve(nui, focus, cursor, operation) {
                    nui.message = Some(error);
                }
            }
            _ => {
                let nav = nui.navigation.as_mut().unwrap();
                let input = nav
                    .operation
                    .as_mut()
                    .and_then(Operation::input_mut)
                    .unwrap();
                line_input::key(input, &mut nav.caret, key);
            }
        },
        Some(operation) => match key.code {
            KeyCode::Esc => set_operation(nui, None),
            KeyCode::Enter => {
                set_operation(nui, None);
                if operation == Operation::Remove {
                    nui.remove(focus, cursor);
                    let cursor = nui.descend(focus, cursor);
                    if let Some(navigation) = nui.navigation.as_mut() {
                        navigation.cursor = cursor;
                    }
                } else {
                    nui.stop(focus, cursor);
                }
            }
            _ => {}
        },
        None => match key.code {
            KeyCode::Char('/') => search::start(nui),
            KeyCode::Char('[') => switch(nui, -1),
            KeyCode::Char(']') => switch(nui, 1),
            KeyCode::Esc => close(nui),
            KeyCode::Char('q') => {
                close(nui);
                return Outcome::Quit;
            }
            KeyCode::Char('Q') => return Outcome::Shutdown,
            code => match representation {
                StateRepresentation::Native => native(nui, focus, cursor, code, shell),
                StateRepresentation::Fs => fs(nui, code),
                StateRepresentation::LsAll if code == KeyCode::Enter => {
                    nui.enter(nui.nav_list.target(nui, cursor))
                }
                StateRepresentation::LsAll => {
                    let mut settings = nui.nav_list;
                    let at = settings.key(nui, cursor, code);
                    nui.nav_list = settings;
                    nui.navigation.as_mut().unwrap().cursor = at;
                }
            },
        },
    }
    Outcome::Stay
}

/// A key of the native representation: a move, or an operation on the
/// hovered item.
fn native(nui: &mut Nui, focus: Level, cursor: Location, code: KeyCode, shell: &str) {
    match code {
        KeyCode::Char('h') | KeyCode::Left => move_focus(nui, -1),
        KeyCode::Char('l') | KeyCode::Right => move_focus(nui, 1),
        KeyCode::Char('j') | KeyCode::Down => move_cursor(nui, 1),
        KeyCode::Char('k') | KeyCode::Up => move_cursor(nui, -1),
        KeyCode::Home | KeyCode::End => {
            let at = if code == KeyCode::End {
                nui.descend(Level::Workspace, cursor)
            } else {
                cursor
            };
            if let Some(nav) = &mut nui.navigation {
                nav.focus = if code == KeyCode::Home {
                    Level::Workspace
                } else {
                    Level::Pane
                };
                nav.cursor = at;
            }
        }
        KeyCode::Char('a') => create(nui, focus, cursor, shell),
        KeyCode::Char('r') => {
            let input = name(nui, focus, cursor);
            set_operation(nui, Some(Operation::Rename { input }));
        }
        KeyCode::Char('x') => set_operation(nui, Some(Operation::Remove)),
        KeyCode::Char('s') => set_operation(nui, Some(Operation::Stop)),
        KeyCode::Enter if focus != Level::Session => nui.enter(nui.descend(focus, cursor)),
        KeyCode::Enter => move_focus(nui, 1),
        _ => {}
    }
}

/// A key of the fs representation: only moves, and entering a pane.
fn fs(nui: &mut Nui, code: KeyCode) {
    match code {
        KeyCode::Char('h') | KeyCode::Left => folders::outward(nui),
        KeyCode::Char('l') | KeyCode::Right => folders::inward(nui),
        KeyCode::Char('j') | KeyCode::Down => folders::step(nui, 1),
        KeyCode::Char('k') | KeyCode::Up => folders::step(nui, -1),
        KeyCode::Enter => folders::enter(nui),
        _ => {}
    }
}

/// Show the representation `delta` tabs further, pointing to the terminal
/// the shown one points to.
fn switch(nui: &mut Nui, delta: isize) {
    if let Some(navigation) = nui.navigation.as_mut() {
        // In the top panel the two sort tabs sit together between fs and native.
        if nui.representation == StateRepresentation::LsAll && nui.nav_list.workspace == (delta < 0)
        {
            nui.nav_list.workspace = delta > 0;
        } else {
            nui.representation = nui.representation.step(delta);
            if nui.representation == StateRepresentation::LsAll {
                nui.nav_list.workspace = delta < 0;
            }
        }
        navigation.focus = Level::Pane;
        navigation.folder = None;
    }
}

/// Pasted text goes into a name being typed, as typed.
pub fn paste(nui: &mut Nui, text: &str) {
    if nui
        .navigation
        .as_ref()
        .is_some_and(|nav| nav.search.is_some())
    {
        search::paste(nui, text);
        return;
    }
    if let Some(nav) = nui.navigation.as_mut()
        && let Some(input) = nav.operation.as_mut().and_then(Operation::input_mut)
    {
        line_input::insert(input, &mut nav.caret, text);
    }
}

/// Create an item after the hovered one, its terminal where the hovered one
/// is, and name it.
fn create(nui: &mut Nui, focus: Level, cursor: Location, shell: &str) {
    let cwd = nui.shown(cursor).and_then(|terminal| terminal.cwd.clone());
    let Some(at) = nui.create(focus, cursor, shell, cwd) else {
        return;
    };
    if let Some(navigation) = nui.navigation.as_mut() {
        navigation.cursor = at;
        navigation.caret = None;
        navigation.operation = Some(Operation::Create {
            input: String::new(),
        });
    }
}

/// Give the hovered item the typed name. A new one keeps its automatic name
/// when none is typed, and the first item inside it is named next.
fn approve(
    nui: &mut Nui,
    focus: Level,
    cursor: Location,
    operation: Operation,
) -> Result<(), String> {
    let next = match operation {
        Operation::Create { input } => {
            if !input.trim().is_empty() {
                nui.rename(focus, cursor, &input)?;
            }
            (focus < Level::Pane).then(|| Operation::Create {
                input: String::new(),
            })
        }
        Operation::Rename { input } => {
            nui.rename(focus, cursor, &input)?;
            None
        }
        Operation::Remove | Operation::Stop => None,
    };
    if let Some(navigation) = nui.navigation.as_mut() {
        if next.is_some() {
            navigation.focus = focus.step(1);
        }
        navigation.caret = None;
        navigation.operation = next;
    }
    Ok(())
}

fn set_operation(nui: &mut Nui, operation: Option<Operation>) {
    if let Some(navigation) = nui.navigation.as_mut() {
        navigation.caret = None;
        navigation.operation = operation;
    }
}

/// Focus the section `delta` steps to the right.
fn move_focus(nui: &mut Nui, delta: isize) {
    if let Some(navigation) = nui.navigation.as_mut() {
        navigation.focus = navigation.focus.step(delta);
    }
}

/// Hover the item `delta` steps down in the focused section; the sections to
/// the right follow it, to its active children.
fn move_cursor(nui: &mut Nui, delta: isize) {
    let Some(Navigation { focus, cursor, .. }) = nui.navigation.clone() else {
        return;
    };
    let last = nui.count(focus, cursor).saturating_sub(1) as isize;
    let index = (cursor.get(focus) as isize + delta).clamp(0, last) as usize;
    let cursor = nui.descend(focus, cursor.with(focus, index));
    if let Some(navigation) = nui.navigation.as_mut() {
        navigation.cursor = cursor;
    }
}

/// The name a rename starts from: the node's own, so an unnamed one stays
/// unnamed unless typed.
fn name(nui: &Nui, level: Level, at: Location) -> String {
    let name = match level {
        Level::Session => nui
            .sessions
            .get(at.session)
            .map(|session| session.name.clone()),
        Level::Workspace => nui
            .workspace(at)
            .and_then(|workspace| workspace.name.clone()),
        Level::Window => nui.window(at).and_then(|window| window.name.clone()),
        Level::Pane => nui.pane(at).and_then(|pane| pane.name.clone()),
    };
    name.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Status, tests::sample};

    fn press(nui: &mut Nui, keys: &str) -> Outcome {
        let mut outcome = Outcome::Stay;
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                '\x1b' => KeyCode::Esc,
                '\x7f' => KeyCode::Backspace,
                c => KeyCode::Char(c),
            };
            outcome = key(nui, &KeyEvent::new(code, KeyModifiers::NONE), "sh");
        }
        outcome
    }

    fn cursor(nui: &Nui) -> (Level, Location) {
        let navigation = nui.navigation.as_ref().unwrap();
        (navigation.focus, navigation.cursor)
    }

    #[test]
    fn hjkl_move_and_sections_follow() {
        let mut nui = sample();
        open(&mut nui);
        assert_eq!(cursor(&nui), (Level::Pane, Location::default()));
        press(&mut nui, "hhj");
        // the second workspace, and its active window and pane
        assert_eq!(
            cursor(&nui),
            (
                Level::Workspace,
                Location {
                    workspace: 1,
                    ..Location::default()
                }
            )
        );
        press(&mut nui, "jjjk");
        assert_eq!(cursor(&nui).1.workspace, 0);
        // Enter from the window column follows its active pane directly.
        press(&mut nui, "lj\n");
        assert!(nui.navigation.is_none());
        assert_eq!(
            nui.location(),
            Some(Location {
                window: 1,
                ..Location::default()
            })
        );
    }

    #[test]
    fn enter_on_a_workspace_follows_its_active_window_and_pane() {
        let mut nui = sample();
        nui.sessions[0].workspaces[0].windows[0].active = 1;
        nui.sessions[0].active = 1;
        open(&mut nui);
        press(&mut nui, "hhk\n");
        assert!(nui.navigation.is_none());
        assert_eq!(
            nui.location(),
            Some(Location {
                pane: 1,
                ..Location::default()
            })
        );
    }

    #[test]
    fn line_end_uses_the_workspaces_active_pane_not_the_hovered_pane() {
        let mut nui = sample();
        nui.sessions[0].workspaces[0].windows[0].active = 1;
        open(&mut nui);
        let active = nui.location().unwrap();
        assert_eq!(active.pane, 1);
        press(&mut nui, "k");
        assert_ne!(cursor(&nui).1, active);
        let key_of = |code| KeyEvent::new(code, KeyModifiers::NONE);
        key(&mut nui, &key_of(KeyCode::Home), "sh");
        assert_eq!(cursor(&nui).0, Level::Workspace);
        key(&mut nui, &key_of(KeyCode::End), "sh");
        assert_eq!(cursor(&nui), (Level::Pane, active));
        assert_eq!(nui.location(), Some(active));
    }

    #[test]
    fn every_representation_points_to_the_same_terminal() {
        let mut nui = crate::folders::tests::foldered();
        open(&mut nui);
        let shown = |nui: &Nui| nui.representation;
        // the first terminal again, at the second pane of the first window
        press(&mut nui, "j]");
        assert_eq!(shown(&nui), StateRepresentation::Fs);
        assert_eq!(
            cursor(&nui).1,
            Location {
                pane: 1,
                ..Location::default()
            }
        );
        // the folder next to its own: the first terminal there
        press(&mut nui, "hk");
        let top = Location {
            window: 1,
            ..Location::default()
        };
        assert_eq!(cursor(&nui).1, top);
        // the native representation points to it as well, then fs again
        press(&mut nui, "[");
        assert_eq!(
            (shown(&nui), cursor(&nui)),
            (StateRepresentation::Native, (Level::Pane, top))
        );
        press(&mut nui, "]");
        assert_eq!(nui.navigation.as_ref().unwrap().folder, None);
        // only to move in: no operation starts
        press(&mut nui, "arxs");
        assert!(nui.navigation.as_ref().unwrap().operation.is_none());
        press(&mut nui, "\n");
        assert_eq!(nui.location(), Some(top));
        // the panel opens again on the representation it showed
        open(&mut nui);
        assert_eq!(shown(&nui), StateRepresentation::Fs);
        press(&mut nui, "\x1b");
        open(&mut nui);
        assert_eq!(shown(&nui), StateRepresentation::Fs);
    }

    #[test]
    fn list_sorts_share_the_cursor_and_park_independent_modes_across_tabs() {
        let mut nui = sample();
        nui.normalize().unwrap();
        open(&mut nui);
        press(&mut nui, "j]]hl");
        let at = cursor(&nui);
        assert_eq!(nui.representation, StateRepresentation::LsAll);
        assert!(nui.nav_list.mode().frames && nui.nav_list.mode().descending);
        let mut tabs = tabs::Tabs::default();
        tabs.apply(&mut nui, tabs::Action::New);
        press(&mut nui, "]");
        assert!(nui.nav_list.workspace);
        assert_eq!(nui.nav_list.mode(), ls_all::Mode::default());
        let mut tabs = tabs::Tabs::decode(&tabs.encode().unwrap()).unwrap();
        tabs.apply(&mut nui, tabs::Action::Previous);
        assert_eq!(cursor(&nui), at);
        assert!(!nui.nav_list.workspace);
        assert!(nui.nav_list.mode().frames && nui.nav_list.mode().descending);
        press(&mut nui, "[[");
        assert_eq!(nui.representation, StateRepresentation::Native);
        assert_eq!(cursor(&nui), at);
    }

    #[test]
    fn esc_returns_unchanged() {
        let mut nui = sample();
        let before = nui.clone();
        open(&mut nui);
        press(&mut nui, "hhjr");
        press(&mut nui, "\x1b\x1b");
        assert_eq!(nui, before);
    }

    #[test]
    fn add_names_the_new_item_then_the_ones_inside() {
        let mut nui = sample();
        open(&mut nui);
        let names = |nui: &Nui, at| Level::ALL.map(|level| nui.label(level, at));
        // a session after the hovered one, then its workspace, named; esc
        // keeps the automatic names of the rest
        press(&mut nui, "hhhawork\ndev\n\x1b");
        assert_eq!(
            cursor(&nui),
            (
                Level::Window,
                Location {
                    session: 1,
                    ..Location::default()
                }
            )
        );
        assert_eq!(
            names(&nui, cursor(&nui).1),
            ["work", "dev", "window-1", "pane-1"]
        );
        // no name keeps the automatic one, and goes on
        press(&mut nui, "a\n\n");
        assert_eq!(
            cursor(&nui),
            (
                Level::Pane,
                Location {
                    session: 1,
                    window: 1,
                    ..Location::default()
                }
            )
        );
        assert_eq!(
            names(&nui, cursor(&nui).1),
            ["work", "dev", "window-2", "pane-1"]
        );
        assert!(nui.navigation.as_ref().unwrap().operation.is_none());
        // a session needs a name of its own
        press(&mut nui, "hhhamain\n");
        assert!(nui.message.is_some());
        press(&mut nui, "\x1b");
        assert_eq!(nui.sessions[2].name, "session-3");
        nui.normalize().unwrap();
    }

    #[test]
    fn rename_remove_and_stop_need_approval() {
        let mut nui = sample();
        open(&mut nui);
        press(&mut nui, "rlogs\x7fz\n");
        assert_eq!(nui.label(Level::Pane, Location::default()), "logz");
        press(&mut nui, "s");
        assert_eq!(nui.sessions[0].terminals[0].status, Status::Running);
        press(&mut nui, "\n");
        assert_eq!(nui.sessions[0].terminals[0].status, Status::Stopped);
        press(&mut nui, "x\x1b");
        assert_eq!(nui.sessions[0].workspaces[0].windows[0].panes.len(), 2);
        press(&mut nui, "x\n");
        assert_eq!(nui.sessions[0].workspaces[0].windows[0].panes.len(), 1);
        // a session can't lose its name
        press(&mut nui, "hhhr\x7f\x7f\x7f\x7f\n");
        assert!(nui.message.is_some());
        assert_eq!(press(&mut nui, "\x1bq"), Outcome::Quit);
    }
}
