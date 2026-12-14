//! A thin coordinator: catalog/presence, transport and routing. Each session
//! has exactly one SessionServer. All mutations run in this event loop, including
//! edits made while another session is merely being previewed in navigation.

mod container_input;
mod copy_mode;
mod help_input;
mod pane_input;
mod search_popup;

use copy_mode::{Drag, Entry as CopyEntry, TerminalCopy};

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, mpsc::Sender},
    time::{Duration, Instant},
};

use ratatui::{
    crossterm::event::{Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Position, Rect},
};

use crate::{
    activity::{self, Body, Payload},
    config::{self, Edit, Mode, Stamp},
    container::{Row, Tabs},
    decoration::{Decoration, Layer, Library, Prepared},
    gestures::{Action, NavigationKey},
    global::{Catalog, Client},
    global_search::Results,
    ipc::{self, Peer, Render, Request, Response},
    keys,
    layout::{self, Container},
    nav,
    panels::{Panel, Panels, Surface},
    plugin::{ClientContext, Plugins},
    runtime::{Effect, Mark, Palette, Runtime, Screen, Screens, Scroll, lock},
    session::SessionServer,
    split::Axis,
    state::{Fact, Level, Location, Nui, Operation, Place, Session, StateRepresentation, Status},
    store::{Store, suffixed},
    ui,
};

pub enum Event {
    Request(u64, Request),
    Disconnected(u64),
    Output(u64),
    Exited {
        session: u64,
        id: u64,
        generation: u64,
        code: i32,
    },
}

pub struct App {
    pub catalog: Catalog,
    store: Store,
    owners: HashMap<u64, SessionServer>,
    library: Library,
    config_stamp: Vec<(PathBuf, Stamp)>,
    peers: HashMap<u64, Peer>,
    views: HashMap<(u64, u64), Plugins>,
    last_input: HashMap<(u64, u64), u64>,
    pending_relaunch: Option<PendingRelaunch>,
    relaunch: Option<(u64, ipc::Relaunch)>,
    /// The terminals around connected clients, as far as programs reach them.
    outer: HashMap<u64, Outer>,
    /// Private settings editors use runtime owner 0, outside of all sessions.
    shells: Runtime,
    next_shell: u64,
    /// What the terminals around detached clients have of the histories, by
    /// tty, for when they attach again.
    seen: HashMap<String, Seen>,
    /// The terminals focused: in the focused pane of an instance whose
    /// terminal has the focus, by session and terminal id.
    focused: HashSet<(u64, u64)>,
    known_panes: HashSet<Place>,
    known_frames: HashMap<Place, Place>,
    git: crate::git_status::Watcher,
    events: Sender<Event>,
    shell: String,
    next_session: u64,
    dirty: bool,
    pub quit: bool,
}

/// Tie the update to the original viewer and to one live control connection.
struct PendingRelaunch {
    requester: u64,
    viewer: u64,
    binary: PathBuf,
}

/// The terminal around a client, as far as programs reach it.
#[derive(Default)]
struct Outer {
    nav_key: NavigationKey,
    passthrough: bool,
    editor: Option<Editor>,
    welcome: HashMap<Place, (String, String)>,
    glass: Option<ratatui::buffer::Buffer>,
    terminal_copy: Option<TerminalCopy>,
    drag: Option<Drag>,
    resize: Option<Resize>,
    pointer: Option<Position>,
    cursor: Option<MouseCursor>,
    mouse: Option<MouseReports>,
    rex: bool,
    grips: Vec<layout::Grip>,
    zoom: Option<Place>,
    normal: bool,
    help: Option<crate::help::Popup>,
    pane_prefix: bool,
    pane_command_key: Option<KeyCode>,
    pane_prompt: Option<pane_input::PanePrompt>,
    merge_source: Option<Place>,
    panes: Vec<(layout::PaneFrame, Place)>,
    pi_badges: Vec<(Rect, String)>,
    pi_tip: Option<(String, Instant)>,
    pi_tip_area: Option<Rect>,
    toast_area: Option<Rect>,
    // The top rows of the last drawing, not pending wheel events.
    pane_tops: HashMap<Place, Mark>,
    tab_tops: HashMap<(u64, u64), Mark>,
    scrolls: HashMap<Place, Mark>,
    tab_scrolls: HashMap<(u64, u64), Mark>,
    search_results: Results,
    notices: crate::notification::Notices,
    /// It told it lost the focus.
    unfocused: bool,
    palette: Option<Palette>,
    /// The title it shows.
    title: Option<String>,
    /// Bytes to pass on with the next drawing.
    bytes: Vec<u8>,
    /// Its tty, telling it from others across attachments.
    tty: Option<String>,
    /// What it has of the histories of the terminals it watched.
    seen: Seen,
}

struct Editor {
    id: u64,
    draft: Edit,
    shell_command: Option<String>,
    suspended: bool,
    scroll: Option<Mark>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MouseReports {
    Off,
    Wheel,
    Drag,
    Motion,
    RexBadge,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MouseCursor {
    Link,
    Resize(Axis),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Grip {
    Panel(String, Axis),
    Split(layout::Grip),
}

impl Grip {
    fn axis(&self) -> Axis {
        match self {
            Self::Panel(_, axis) => *axis,
            Self::Split(grip) => grip.axis,
        }
    }
}

/// In-flight only for the viewer dragging. Its session keeps the final size.
struct Resize {
    grip: Grip,
    from: Position,
    share: Option<u16>,
}

impl Outer {
    fn mouse_reports(&mut self, mode: MouseReports, switched: bool) {
        // Rex exposes press, drag and motion as separate flags. Preserve all
        // three for a visible badge, even across a lost or late focus report.
        let mode = if self.rex && mode == MouseReports::Motion && !self.pi_badges.is_empty() {
            MouseReports::RexBadge
        } else {
            mode
        };
        if self.mouse != Some(mode) || switched {
            self.bytes.extend_from_slice(match mode {
                MouseReports::Off => b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l",
                MouseReports::Wheel => b"\x1b[?1002l\x1b[?1003l\x1b[?1016l\x1b[?1000h\x1b[?1006h",
                MouseReports::Drag => b"\x1b[?1000l\x1b[?1003l\x1b[?1016l\x1b[?1002h\x1b[?1006h",
                MouseReports::Motion => b"\x1b[?1000l\x1b[?1002l\x1b[?1016l\x1b[?1003h\x1b[?1006h",
                MouseReports::RexBadge => {
                    b"\x1b[?1016l\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h"
                }
            });
            self.mouse = Some(mode);
        }
    }

    fn mouse_cursor(&mut self, cursor: Option<MouseCursor>, switched: bool) {
        if self.cursor != cursor || (switched && cursor.is_some()) {
            self.bytes.extend_from_slice(match cursor {
                Some(MouseCursor::Link) => b"\x1b]22;pointer\x07",
                Some(MouseCursor::Resize(Axis::Horizontal)) => b"\x1b]22;ns-resize\x07",
                Some(MouseCursor::Resize(Axis::Vertical)) => b"\x1b]22;ew-resize\x07",
                None => b"\x1b]22;default\x07",
            });
            self.cursor = cursor;
        }
    }

    fn badge_at(&self, p: Position) -> Option<&(Rect, String)> {
        self.pi_badges
            .iter()
            .rev()
            .find(|(area, _)| area.contains(p))
    }

    fn frame_at(&self, p: Position) -> Option<Place> {
        if [self.toast_area, self.pi_tip_area]
            .into_iter()
            .flatten()
            .any(|area| area.contains(p))
        {
            return None;
        }
        self.panes
            .iter()
            .rev()
            .find(|(frame, _)| frame.title.is_some_and(|area| area.contains(p)))
            .map(|(_, at)| *at)
    }
}

/// How far a terminal around has the history of each terminal, by session
/// and terminal id.
type Seen = HashMap<(u64, u64), Mark>;

struct SessionScreens<'a> {
    order: &'a [u64],
    owners: &'a HashMap<u64, SessionServer>,
}
impl Screens for SessionScreens<'_> {
    fn screen_at(&self, session: usize, terminal: u64) -> Option<&Screen> {
        self.owners
            .get(self.order.get(session)?)?
            .runtime
            .screen(terminal)
    }
}

impl App {
    pub fn open(
        mut store: Store,
        config: PathBuf,
        events: Sender<Event>,
        shell: String,
        legacy: Option<&Path>,
    ) -> Result<App, String> {
        let text = store.load()?;
        let mut seed = HashMap::new();
        let mut catalog = Catalog::default();
        let mut legacy_lock = None;
        let old = if let Some(text) = &text {
            let document: ::kdl::KdlDocument = text
                .parse()
                .map_err(|error| format!("global state: {error}"))?;
            if document
                .nodes()
                .iter()
                .any(|node| node.name().value() == "catalog")
            {
                catalog = Catalog::decode(text)?;
                None
            } else {
                let backup = suffixed(store.path(), ".legacy.kdl");
                if !backup.exists() {
                    fs::copy(store.path(), &backup).map_err(|error| error.to_string())?;
                }
                Some(text.clone())
            }
        } else if let Some(path) = legacy.filter(|path| path.exists()) {
            let mut old = Store::new(path.to_path_buf());
            if !old.lock()? {
                return Err(
                    "the old application still owns state.kdl; stop it before migration".into(),
                );
            }
            let text = old.load()?;
            legacy_lock = Some(old);
            text
        } else {
            None
        };
        if let Some(text) = old {
            let mut nui = crate::kdl::decode(&text)?;
            nui.normalize()?;
            for session in nui.sessions {
                catalog.sessions.push(session.id);
                seed.insert(session.id, session);
            }
        }
        let mut starting = Vec::new();
        for id in &catalog.sessions {
            let path = crate::global::session_path(store.path(), *id);
            let session = match fs::read_to_string(&path) {
                Ok(text) => crate::session::decode(&text, *id)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => seed
                    .get(id)
                    .cloned()
                    .ok_or_else(|| format!("{}: {error}", path.display()))?,
                Err(error) => return Err(format!("{}: {error}", path.display())),
            };
            starting.push(session);
        }
        if starting.is_empty() {
            let mut fresh = Nui::default();
            fresh.add_session("main", &shell, None);
            starting = fresh.sessions;
        }
        let (library, warnings) = Library::prepare_checked(config, Mode::Start, |candidate| {
            for state in &starting {
                candidate.validate_session(&Layer::default(), state, &shell)?;
            }
            Ok(())
        })?
        .accept()?;
        for warning in warnings {
            eprintln!("config kept its last working version: {warning}");
        }
        let config_stamp = Library::history_stamp(&library.root)?;
        catalog.activities.warn_manual_pi_commands();
        // Presence belongs to live transports, never to a previous daemon run.
        catalog.clients.clear();
        let mut owners = HashMap::new();
        for id in &catalog.sessions {
            owners.insert(
                *id,
                SessionServer::open(
                    store.path(),
                    *id,
                    seed.remove(id),
                    events.clone(),
                    &shell,
                    &library,
                    &catalog.activities,
                )?,
            );
        }
        let maximum = fs::read_dir(suffixed(store.path(), ".sessions"))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        let next_session = maximum.max(catalog.sessions.iter().copied().max().unwrap_or(0)) + 1;
        let shells = Runtime::new(events.clone(), (24, 80));
        let mut app = App {
            catalog,
            store,
            owners,
            library,
            config_stamp,
            peers: HashMap::new(),
            views: HashMap::new(),
            last_input: HashMap::new(),
            pending_relaunch: None,
            relaunch: None,
            outer: HashMap::new(),
            shells,
            next_shell: 1,
            seen: HashMap::new(),
            focused: HashSet::new(),
            known_panes: HashSet::new(),
            known_frames: HashMap::new(),
            git: Default::default(),
            events,
            shell,
            next_session,
            dirty: true,
            quit: false,
        };
        app.projection(None).normalize()?;
        app.known_panes = app.pane_set();
        app.cleanup();
        app.persist();
        drop(legacy_lock);
        Ok(app)
    }

    pub fn accept(&mut self, id: u64, peer: Peer) {
        self.peers.insert(id, peer);
    }

    fn projection(&self, client: Option<u64>) -> Nui {
        let mut nui = Nui {
            sessions: self
                .catalog
                .sessions
                .iter()
                .filter_map(|id| self.owners.get(id).map(|owner| owner.state.clone()))
                .collect(),
            ..Nui::default()
        };
        if let Some(client) = client.and_then(|id| self.catalog.client(id)) {
            nui.attached = self
                .catalog
                .sessions
                .iter()
                .position(|id| *id == client.session)
                .unwrap_or(0);
            nui.navigation = client.navigation.clone();
            nui.representation = client.representation;
            nui.nav_list = client.nav_list;
            nui.message = client.message.clone();
        }
        nui
    }

    fn decoration(
        &self,
        client: u64,
        surface: Option<Surface>,
    ) -> Result<(u64, Decoration), String> {
        let client = self
            .catalog
            .client(client)
            .ok_or("client is not attached")?;
        let session = client
            .navigation
            .as_ref()
            .filter(|_| surface == Some(Surface::Navigation))
            .and_then(|nav| self.catalog.sessions.get(nav.cursor.session))
            .copied()
            .unwrap_or(client.session);
        let owner = self.owners.get(&session).ok_or("session is gone")?;
        Ok((
            session,
            self.library
                .effective(client.profile.as_deref(), &owner.layer)?,
        ))
    }

    fn ensure_session(&mut self, name: Option<&str>, cwd: Option<String>) -> Result<u64, String> {
        if let Some(owner) = self
            .catalog
            .sessions
            .iter()
            .filter_map(|id| self.owners.get(id))
            .find(|owner| name.is_none_or(|name| owner.state.name == name))
        {
            return Ok(owner.state.id);
        }
        let name = name.unwrap_or("main");
        if name.trim().is_empty() {
            return Err("a session needs a name".into());
        }
        let mut nui = Nui::default();
        nui.add_session(name, &self.shell, cwd);
        let mut state = nui.sessions.remove(0);
        state.id = self.next_session;
        self.next_session += 1;
        let owner = SessionServer::open(
            self.store.path(),
            state.id,
            Some(state),
            self.events.clone(),
            &self.shell,
            &self.library,
            &self.catalog.activities,
        )?;
        let id = owner.state.id;
        self.catalog.sessions.push(id);
        self.owners.insert(id, owner);
        Ok(id)
    }

    fn reply(&mut self, id: u64, reply: Response) {
        if !self.peers.get(&id).is_some_and(|peer| peer.send(reply)) {
            self.disconnect(id);
        }
    }

    pub fn disconnect(&mut self, id: u64) {
        if self
            .pending_relaunch
            .as_ref()
            .is_some_and(|update| update.requester == id)
        {
            self.pending_relaunch = None;
        }
        self.peers.remove(&id);
        self.catalog.clients.retain(|client| client.id != id);
        self.views.retain(|(client, _), _| *client != id);
        self.last_input.retain(|_, client| *client != id);
        if let Some(outer) = self.outer.remove(&id) {
            if let Some(editor) = outer.editor {
                self.shells.remove(editor.id);
            }
            if let Some(tty) = outer.tty {
                self.seen.insert(tty, outer.seen);
            }
        }
        self.dirty = true;
        self.persist();
    }

    /// The colors of an instance's terminal answer the programs of its session.
    fn paint(&self, client: u64) {
        if let Some(palette) = self
            .outer
            .get(&client)
            .and_then(|outer| outer.palette.as_ref())
            && let Some(owner) = self
                .catalog
                .client(client)
                .and_then(|client| self.owners.get(&client.session))
        {
            owner.runtime.paint(palette);
        }
    }

    /// Pass on what the programs of a session asked of the terminal around
    /// the person: a copy to the clipboard to the instance that typed there,
    /// the rest to all attached to the session. A bell nobody sees marks its
    /// terminal.
    fn effects(&mut self, session: u64) {
        let Some(owner) = self.owners.get(&session) else {
            return;
        };
        let effects = owner.runtime.take_effects();
        if effects.is_empty() {
            return;
        }
        let viewers: Vec<u64> = self
            .catalog
            .clients
            .iter()
            .filter(|client| client.session == session)
            .map(|client| client.id)
            .collect();
        let mut bell = false;
        for (terminal, effect) in effects {
            let (targets, bytes) = match effect {
                Effect::Agent(signal) => {
                    self.agent_signal(session, terminal, signal);
                    continue;
                }
                Effect::Bell => {
                    if !self.focused.contains(&(session, terminal))
                        && let Some(owner) = self.owners.get(&session)
                    {
                        owner.runtime.ring(terminal);
                    }
                    bell = true;
                    continue;
                }
                Effect::Copy(bytes) => {
                    let typist = self.typist(session, terminal);
                    (typist.map_or_else(|| viewers.clone(), |id| vec![id]), bytes)
                }
                Effect::Notify(bytes) => {
                    let msg = bytes.strip_suffix(&[7]).and_then(|s| {
                        s.strip_prefix(b"\x1b]777;notify;").or_else(|| {
                            s.strip_prefix(b"\x1b]9;").filter(|s| !s.starts_with(b"4;"))
                        })
                    });
                    if let Some(msg) = msg {
                        self.terminal_alert(
                            session,
                            terminal,
                            crate::notification::Alert {
                                title: "Info".into(),
                                error: false,
                                user: None,
                                text: crate::agent::excerpt(&String::from_utf8_lossy(msg)),
                            },
                            &viewers,
                        );
                    }
                    (viewers.clone(), bytes)
                }
            };
            for id in targets {
                self.outer.entry(id).or_default().bytes.extend(&bytes);
            }
        }
        if bell {
            for id in &viewers {
                self.outer.entry(*id).or_default().bytes.push(0x07);
            }
        }
        self.dirty = true;
    }

    fn shell_effects(&mut self) {
        for (id, effect) in self.shells.take_effects() {
            if let Some(outer) = self
                .outer
                .values_mut()
                .find(|o| o.editor.as_ref().is_some_and(|s| s.id == id))
            {
                match effect {
                    Effect::Bell => outer.bytes.push(7),
                    Effect::Copy(bytes) | Effect::Notify(bytes) => outer.bytes.extend(bytes),
                    Effect::Agent(_) => {}
                }
            }
        }
    }

    fn agent_signal(&mut self, session: u64, terminal: u64, signal: crate::agent::Signal) {
        use crate::agent::{Event, Signal};
        let (provider, event) = match signal {
            Signal::PiSession(report) => {
                if let Some(place) = self.terminal_pane(session, terminal) {
                    self.fire(
                        activity::PI_EVENT,
                        place,
                        &[],
                        Payload::PiSession {
                            terminal,
                            report: &report,
                        },
                    );
                }
                return;
            }
            Signal::Agent { provider, event } => (provider, event),
        };
        if !crate::agent::NAMES.contains(&provider.as_str())
            && !self.catalog.activities.tracks_pi(&provider)
        {
            return;
        }
        let Some(owner) = self.owners.get_mut(&session) else {
            return;
        };
        if !owner
            .state
            .terminal(terminal)
            .is_some_and(|t| t.status == Status::Running)
        {
            return;
        }
        let agent = (!matches!(event, Event::End)).then(|| provider.clone());
        if let Err(e) = owner.agent(terminal, agent, &self.library) {
            self.broadcast(e);
            return;
        }
        if let Event::Answer {
            error,
            user,
            answer,
        } = event
        {
            let clients = self
                .catalog
                .clients
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>();
            let alert = crate::notification::Alert {
                title: format!("{} · {}", provider, if error { "Error" } else { "Info" }),
                error,
                user: Some(user),
                text: answer,
            };
            self.terminal_alert(session, terminal, alert, &clients);
        }
    }

    fn terminal_pane(&self, session: u64, terminal: u64) -> Option<Place> {
        let state = &self.owners.get(&session)?.state;
        let pane = state
            .active_pane()
            .filter(|p| p.terminal == terminal)
            .or_else(|| {
                state
                    .windows()
                    .flat_map(|w| &w.panes)
                    .find(|p| p.terminal == terminal)
            })?;
        Some(Place {
            session,
            uid: pane.uid,
        })
    }

    fn terminal_alert(
        &mut self,
        session: u64,
        terminal: u64,
        alert: crate::notification::Alert,
        clients: &[u64],
    ) {
        if let Some(place) = self.terminal_pane(session, terminal) {
            self.fire("notice", place, clients, Payload::Notice(&alert));
        }
    }

    /// Tell the programs asking when their terminal gains or loses the focus.
    fn focus(&mut self) {
        let focused: HashSet<(u64, u64)> = self
            .catalog
            .clients
            .iter()
            .filter_map(|client| {
                let outer = self.outer.get(&client.id)?;
                if outer.unfocused {
                    return None;
                }
                if outer.passthrough {
                    return self.passthrough_target(client.id);
                }
                if client.pane_search.is_some() || outer.help.is_some() {
                    return None;
                }
                if let Some(editor) = outer.editor.as_ref().filter(|e| !e.suspended) {
                    return Some((0, editor.id));
                }
                if client.visual.is_some() || client.direct.is_some() {
                    return None;
                }
                if client.overlays.front().is_some() {
                    return self.front_insert_tab(client.id);
                }
                let session = &self.owners.get(&client.session)?.state;
                (!outer.normal).then_some((client.session, session.active_terminal()?))
            })
            .collect();
        for (gained, list) in [(true, &focused), (false, &self.focused)] {
            let other = if gained { &self.focused } else { &focused };
            for (session, terminal) in list.difference(other) {
                if *session == 0 {
                    self.shells.focus(*terminal, gained);
                } else if let Some(owner) = self.owners.get(session) {
                    owner.runtime.focus(*terminal, gained);
                }
            }
        }
        self.focused = focused;
    }

    fn notice(&mut self, client: u64, message: impl Into<String>) {
        let message = message.into();
        if let Some(client) = self.catalog.client_mut(client)
            && client.message.as_ref() != Some(&message)
        {
            let id = client.id;
            let alert = crate::notification::Alert::warning(&message);
            client.message = Some(message);
            self.fire("notice", Place::default(), &[id], Payload::Notice(&alert));
        }
    }

    fn broadcast(&mut self, message: impl Into<String>) {
        let message = message.into();
        let ids = self
            .catalog
            .clients
            .iter()
            .map(|c| c.id)
            .collect::<Vec<_>>();
        for id in ids {
            self.notice(id, &message);
        }
    }

    fn persist(&mut self) {
        if let Err(error) = self.store.save(&self.catalog.encode()) {
            self.broadcast(error);
        }
    }

    /// Route changed sessions by stable identity, not by the client's current
    /// attachment. Looking elsewhere and coming back cannot undo those edits.
    fn commit(&mut self, client: u64, next: Nui) -> Result<(), String> {
        self.commit_view(client, next, false)
    }

    fn commit_view(&mut self, client: u64, mut next: Nui, entered: bool) -> Result<(), String> {
        next.normalize()?;
        let closing = next.navigation.is_none()
            && self
                .catalog
                .client(client)
                .is_some_and(|c| c.navigation.is_some() && c.nav_tabs.summary().1 > 1);
        let saved = (closing && !entered)
            .then(|| nav::tabs::Tab::capture(&self.projection(Some(client))))
            .flatten();
        let before = self.catalog.sessions.clone();
        for session in &mut next.sessions {
            if !self.owners.contains_key(&session.id) {
                session.id = self.next_session;
                self.next_session += 1;
            }
        }
        for session in &next.sessions {
            match self.owners.get_mut(&session.id) {
                Some(owner) if owner.state != *session => {
                    owner.commit(session.clone(), &self.library)?
                }
                Some(_) => {}
                None => {
                    let owner = SessionServer::open(
                        self.store.path(),
                        session.id,
                        Some(session.clone()),
                        self.events.clone(),
                        &self.shell,
                        &self.library,
                        &self.catalog.activities,
                    )?;
                    self.owners.insert(session.id, owner);
                }
            }
        }
        let wanted: HashSet<u64> = next.sessions.iter().map(|session| session.id).collect();
        self.owners.retain(|id, _| wanted.contains(id));
        self.catalog.sessions = next.sessions.iter().map(|session| session.id).collect();
        self.remap_presence(&before);
        if let Some(presence) = self.catalog.client_mut(client) {
            if let Some(session) = next.sessions.get(next.attached) {
                presence.session = session.id;
            }
            let saved = if closing && entered {
                nav::tabs::Tab::arrival(&next)
            } else {
                saved
            };
            if let Some(tab) = saved {
                presence.nav_tabs.hide(tab);
            }
            let outer = self.outer.entry(client).or_default();
            if next.navigation.is_none() {
                outer.merge_source = None;
            }
            if entered {
                outer.normal = false;
            }
            presence.navigation = next.navigation;
            presence.representation = next.representation;
            presence.nav_list = next.nav_list;
            presence.message = next.message;
        }
        self.cleanup();
        self.persist();
        self.dirty = true;
        Ok(())
    }

    fn remap_presence(&mut self, before: &[u64]) {
        for client in &mut self.catalog.clients {
            if let Some(nav) = &mut client.navigation {
                nav.cursor.session = before
                    .get(nav.cursor.session)
                    .and_then(|id| self.catalog.sessions.iter().position(|known| known == id))
                    .unwrap_or(0);
            }
        }
    }

    fn pane_set(&self) -> HashSet<Place> {
        self.owners
            .values()
            .flat_map(|owner| {
                owner.state.windows().flat_map(|w| &w.panes).map(|p| Place {
                    session: owner.state.id,
                    uid: p.uid,
                })
            })
            .collect()
    }

    fn fire(&mut self, event: &str, place: Place, clients: &[u64], payload: Payload<'_>) {
        let calls: Vec<_> = self
            .catalog
            .activities
            .handlers(event)
            .map(|(n, b)| (n.to_owned(), b.clone()))
            .collect();
        for (name, body) in calls {
            match body {
                Body::Script(path) => {
                    let terminal = self
                        .owners
                        .get(&place.session)
                        .and_then(|owner| {
                            owner
                                .state
                                .windows()
                                .flat_map(|w| &w.panes)
                                .find(|p| p.uid == place.uid)
                        })
                        .map(|p| p.terminal);
                    if let Err(error) = activity::launch(
                        &path,
                        self.store.path(),
                        &self.library.root,
                        event,
                        place,
                        terminal,
                        payload.pi_session(),
                    ) {
                        eprintln!("{error}");
                        for client in clients {
                            if event != "notice" {
                                self.notice(*client, &error);
                            } else if let Some(c) = self.catalog.client_mut(*client) {
                                c.message = Some(error.clone());
                            }
                        }
                    }
                }
                Body::PiLastSession(commands) => {
                    if let Payload::PiSession { terminal, report } = payload
                        && commands.contains_key(&report.command)
                        && let Some(owner) = self.owners.get_mut(&place.session)
                        && let Err(error) =
                            owner.fact(Fact::PiSession(terminal, report.clone()), &self.library)
                    {
                        eprintln!("warning: activity {name}: {error}");
                    }
                }
                Body::Builtin(kind) => match kind.as_str() {
                    "notification" => {
                        for client in clients {
                            let alert = match payload {
                                Payload::Notice(alert) => alert.clone(),
                                _ => crate::notification::Alert {
                                    title: name.clone(),
                                    error: false,
                                    user: None,
                                    text: event.into(),
                                },
                            };
                            self.outer
                                .entry(*client)
                                .or_default()
                                .notices
                                .push(alert, (place.uid != 0).then_some(place));
                        }
                    }
                    "vimcp" => {
                        for client in clients {
                            let entry = match event {
                                "vimcp-terminal" => CopyEntry::Terminal,
                                "vimcp-block" => CopyEntry::Block,
                                _ => CopyEntry::Screen,
                            };
                            self.begin_visual(*client, entry);
                        }
                    }
                    "welcome" => {
                        for client in clients {
                            let watching = self.catalog.client(*client).is_some_and(|c| {
                                c.session == place.session
                                    || c.navigation
                                        .as_ref()
                                        .and_then(|n| self.catalog.sessions.get(n.cursor.session))
                                        == Some(&place.session)
                            });
                            if !watching {
                                continue;
                            }
                            self.outer
                                .entry(*client)
                                .or_default()
                                .welcome
                                .insert(place, (name.clone(), event.to_string()));
                        }
                    }
                    _ => {}
                },
            }
        }
        self.dirty = true;
    }

    fn created(&mut self, current: HashSet<Place>) {
        if self.known_panes == current {
            return;
        }
        let mut added: Vec<_> = current.difference(&self.known_panes).copied().collect();
        added.sort_by_key(|p| (p.session, p.uid));
        for outer in self.outer.values_mut() {
            outer.welcome.retain(|p, _| current.contains(p));
            outer.scrolls.retain(|p, _| current.contains(p));
        }
        self.known_panes = current;
        let clients: Vec<_> = self.catalog.clients.iter().map(|c| c.id).collect();
        for place in added {
            self.fire("pane-created", place, &clients, Payload::None);
        }
    }

    fn cleanup(&mut self) {
        let before = self.catalog.sessions.clone();
        self.catalog
            .sessions
            .retain(|id| self.owners.get(id).is_some_and(|owner| !owner.removed));
        self.owners
            .retain(|id, _| self.catalog.sessions.contains(id));
        self.remap_presence(&before);
        let places = self.pane_set();
        let mut frames = crate::split::frame_map(self.owners.values().map(|o| &o.state));
        // A collapsed split can lose its anchor. Translate the old key to a
        // surviving member for this round of history reconciliation only.
        for (&member, &old) in &self.known_frames {
            if !places.contains(&old) && places.contains(&member) {
                let survivor = frames.get(&member).copied().unwrap_or(member);
                frames.insert(old, survivor);
            }
        }
        let now = Instant::now();
        let ids: Vec<u64> = self
            .catalog
            .clients
            .iter()
            .map(|client| client.id)
            .collect();
        for id in ids {
            if self.catalog.sessions.is_empty() {
                self.disconnect(id);
                continue;
            }
            let fallback = self
                .catalog
                .client(id)
                .filter(|client| !self.catalog.sessions.contains(&client.session))
                .map(|_| self.catalog.sessions[0]);
            if let Some(session) = fallback {
                let client = self.catalog.client_mut(id).unwrap();
                client.session = session;
                client.navigation = None;
            }
            let mut nui = self.projection(Some(id));
            if nui.normalize().is_ok() {
                let place = nui
                    .location()
                    .and_then(|at| Place::at(&nui, Level::Pane, at));
                let c = self.catalog.client_mut(id).unwrap();
                self.dirty |= c.visits.settle(&places, &frames);
                self.dirty |= c.visits.visit(place, &frames, now);
                c.list.cursor = c.list.cursor.filter(|p| places.contains(p));
                c.shelf.settle(&nui);
                if c.tab_prompt
                    .as_ref()
                    .is_some_and(|p| p.target.resolve(&nui).is_none())
                {
                    c.tab_prompt = None;
                }
                if c.tab_cut
                    .as_ref()
                    .is_some_and(|p| p.resolve(&nui).is_none())
                {
                    c.tab_cut = None;
                }
                c.navigation = nui.navigation;
            }
        }
        frames.retain(|p, _| places.contains(p));
        self.known_frames = frames;
        self.catalog.settle_panels();
        self.ensure_containers();
        let has_terminal = |(session, terminal): &(u64, u64)| {
            self.owners
                .get(session)
                .is_some_and(|owner| owner.state.terminal(*terminal).is_some())
        };
        self.last_input.retain(|key, _| has_terminal(key));
        for outer in self.outer.values_mut() {
            outer.tab_scrolls.retain(|key, _| has_terminal(key));
            if outer
                .pane_prompt
                .as_ref()
                .is_some_and(|p| !places.contains(&p.place))
            {
                outer.pane_prompt = None;
                self.dirty = true;
            }
        }
        self.views.retain(|(client, session), _| {
            self.catalog.client(*client).is_some() && self.owners.contains_key(session)
        });
        self.created(places);
        let notices: Vec<String> = self
            .owners
            .values_mut()
            .filter_map(|owner| owner.notice.take())
            .collect();
        for notice in notices {
            self.broadcast(notice);
        }
    }

    pub fn handle(&mut self, event: Event) {
        let result = match event {
            Event::Disconnected(id) => {
                self.disconnect(id);
                Ok(())
            }
            Event::Output(session) => {
                if session == 0 {
                    self.shells.pending.store(false, Ordering::Release);
                    self.shell_effects();
                } else {
                    if let Some(owner) = self.owners.get(&session) {
                        owner.runtime.pending.store(false, Ordering::Release);
                    }
                    self.effects(session);
                }
                self.dirty = true;
                Ok(())
            }
            Event::Exited {
                session: 0,
                id,
                generation,
                code,
            } => {
                if self.shells.exited(id, generation) {
                    self.shells.remove(id);
                    let mut finished = None;
                    for (client, outer) in &mut self.outer {
                        if outer.editor.as_ref().is_some_and(|editor| editor.id == id) {
                            finished = outer.editor.take().map(|editor| (*client, editor));
                        }
                    }
                    if let Some((client, editor)) = finished {
                        self.finish_editor(client, editor, code);
                    }
                    self.dirty = true;
                }
                Ok(())
            }
            Event::Exited {
                session,
                id,
                generation,
                code,
            } => {
                self.poll_files();
                if let Some(owner) = self.owners.get_mut(&session) {
                    if owner.runtime.exited(id, generation) {
                        self.dirty = true;
                        let result = owner.fact(Fact::Exited(id, code), &self.library);
                        if owner.state.active_terminal() == Some(id)
                            && owner
                                .state
                                .terminal(id)
                                .is_some_and(|terminal| terminal.status == Status::Exited)
                            && let Some(attached) = self
                                .catalog
                                .sessions
                                .iter()
                                .position(|known| *known == session)
                        {
                            let mut nui = self.projection(None);
                            nui.attached = attached;
                            for client in &mut self.catalog.clients {
                                if client.session == session && client.navigation.is_none() {
                                    nui.representation = client.representation;
                                    nui.nav_list = client.nav_list;
                                    nui.message = client.message.take();
                                    client.nav_tabs.open(&mut nui);
                                    client.navigation = nui.navigation.take();
                                    client.representation = nui.representation;
                                    client.nav_list = nui.nav_list;
                                    client.message = nui.message.take();
                                }
                            }
                        }
                        result
                    } else {
                        Ok(())
                    }
                } else {
                    Ok(())
                }
            }
            Event::Request(id, Request::Input(Input::Mouse(mouse)))
                if mouse.kind == ratatui::crossterm::event::MouseEventKind::Moved =>
            {
                // Hover doesn't touch the state files. Let reports arrive
                // at pointer speed without rereading every session.
                if self.catalog.client(id).is_some() {
                    let _ = self.mouse(id, mouse);
                }
                return;
            }
            Event::Request(id, request) => {
                if !self.peers.contains_key(&id) {
                    return;
                }
                self.poll_files();
                let result = self.request(id, request);
                if let Err(error) = result {
                    if self.catalog.client(id).is_some() {
                        self.notice(id, error);
                    } else {
                        self.reply(id, Response::Result(Err(error)));
                    }
                }
                Ok(())
            }
        };
        if let Err(error) = result {
            self.broadcast(error);
        }
        self.cleanup();
        self.persist();
    }

    fn request(&mut self, id: u64, request: Request) -> Result<(), String> {
        match request {
            Request::Attach {
                version,
                release,
                session,
                profile,
                config,
                cwd,
                size,
                tty,
                rex,
            } => {
                if self.catalog.client(id).is_some() {
                    return Err("already attached".into());
                }
                ipc::check_attach(version, &release)?;
                if config != self.library.root {
                    return Err("this catalog's server uses another --config directory".into());
                }
                self.library
                    .effective(profile.as_deref(), &Layer::default())?;
                let render = Render::new(size.0, size.1)?;
                let session = self.ensure_session(session.as_deref(), cwd)?;
                self.catalog.clients.push(Client {
                    id,
                    session,
                    profile,
                    navigation: None,
                    nav_tabs: Default::default(),
                    representation: StateRepresentation::Native,
                    visual: None,
                    shelf: Default::default(),
                    visits: Default::default(),
                    list: Default::default(),
                    nav_list: Default::default(),
                    overlays: Default::default(),
                    tab_prompt: None,
                    tab_cut: None,
                    pane_search: None,
                    direct: None,
                    message: None,
                });
                self.peers.get_mut(&id).unwrap().render = Some(render);
                let outer = self.outer.entry(id).or_default();
                outer.seen = tty
                    .as_ref()
                    .and_then(|tty| self.seen.remove(tty))
                    .unwrap_or_default();
                outer.tty = tty;
                outer.rex = rex;
                self.reveal_unavailable_pane(id, session);
                self.reply(
                    id,
                    Response::Ready {
                        version: ipc::VERSION,
                        client: id,
                    },
                );
                self.dirty = true;
            }
            Request::Input(input) if self.catalog.client(id).is_some() => match input {
                Input::Key(key) => self.key(id, key)?,
                Input::Paste(text) => self.paste(id, &text)?,
                Input::Mouse(mouse) => self.mouse(id, mouse)?,
                Input::Resize(cols, rows) => {
                    if let Some(render) = self
                        .peers
                        .get_mut(&id)
                        .and_then(|peer| peer.render.as_mut())
                    {
                        render.resize(rows, cols)?;
                        self.outer.entry(id).or_default().pointer = None;
                        self.cancel_pointer(id);
                        self.end_visual(id);
                    }
                    self.dirty = true;
                    self.draw();
                }
                Input::FocusGained | Input::FocusLost => {
                    let outer = self.outer.entry(id).or_default();
                    outer.unfocused = input == Input::FocusLost;
                    if outer.unfocused {
                        outer.nav_key.reset();
                        outer.pointer = None;
                        self.cancel_pointer(id);
                    } else if outer.mouse == Some(MouseReports::RexBadge) {
                        // A returning Rex viewer may have restored a terminal snapshot.
                        outer.mouse = None;
                    }
                    self.dirty = true;
                }
            },
            Request::Input(_) => return Err("attach before sending input".into()),
            Request::Keyboard(flags) if self.catalog.client(id).is_some() => {
                let nav_key = &mut self.outer.entry(id).or_default().nav_key;
                nav_key.reset();
                nav_key.events = flags & 2 != 0;
            }
            Request::Keyboard(_) => return Err("attach before telling keyboard flags".into()),
            Request::Colors(palette) if self.catalog.client(id).is_some() => {
                self.outer.entry(id).or_default().palette = Some(palette);
                self.paint(id);
            }
            Request::Colors(_) => return Err("attach before telling colors".into()),
            Request::Switch {
                session,
                from_session,
                terminal,
                cwd,
            } => {
                let client = self.typist(from_session, terminal).ok_or(
                    "no connected instance typed into this terminal; use attach from outside",
                )?;
                let target = match session {
                    Some(name) => self.ensure_session(Some(&name), cwd)?,
                    None => from_session,
                };
                let mut next = self.projection(Some(client));
                next.attached = next
                    .sessions
                    .iter()
                    .position(|s| s.id == target)
                    .ok_or("session is gone")?;
                next.navigation = None;
                self.commit(client, next)?;
                self.reveal_unavailable_pane(client, target);
                self.reply(id, Response::Result(Ok("instance switched".into())));
                self.dirty = true;
            }
            Request::Call {
                name,
                from_session,
                terminal,
            } => {
                let client = self
                    .typist(from_session, terminal)
                    .ok_or("no connected instance typed into this terminal")?;
                let (_, decoration) =
                    self.decoration(client, self.catalog.front(client).map(|p| p.surface))?;
                if !decoration.calls("panel", &name) {
                    return Err(format!(
                        "{name} is not a command of this instance; see commands in decoration"
                    ));
                }
                self.toggle_navigation(client)?;
                self.reply(id, Response::Result(Ok(String::new())));
            }
            Request::List => self.reply(id, Response::Result(Ok(self.list()))),
            Request::Reload => {
                let pending = Library::prepare(self.library.root.clone(), Mode::Reload)?;
                self.apply_configuration(pending, true)?;
                self.reply(id, Response::Result(Ok("decoration reloaded".into())));
                self.dirty = true;
            }
            Request::PrepareRelaunch {
                from_session,
                terminal,
            } => {
                if self.catalog.client(id).is_some() {
                    return Err("relaunch must be requested from a pane".into());
                }
                if self.pending_relaunch.is_some() {
                    return Err("another update is in progress in this catalog".into());
                }
                let viewer = self.typist(from_session, terminal).ok_or(
                    "no connected instance typed into this terminal; run the update from a connected pane",
                )?;
                let binary = crate::lifecycle::managed_binary()?;
                self.pending_relaunch = Some(PendingRelaunch {
                    requester: id,
                    viewer,
                    binary: binary.clone(),
                });
                self.reply(id, Response::RelaunchReady(binary));
            }
            Request::Relaunch => {
                let plan = self
                    .pending_relaunch
                    .as_ref()
                    .filter(|plan| plan.requester == id)
                    .ok_or("relaunch was not prepared on this connection")?;
                let client = self
                    .catalog
                    .client(plan.viewer)
                    .ok_or("the initiating viewer disconnected")?;
                let session = self
                    .owners
                    .get(&client.session)
                    .ok_or("session is gone")?
                    .state
                    .name
                    .clone();
                if session.starts_with('-') {
                    return Err(
                        "cannot reattach to a session whose name looks like an option".into(),
                    );
                }
                if !plan.binary.is_file() {
                    return Err("could not find the installed binary for relaunch".into());
                }
                self.relaunch = Some((
                    plan.viewer,
                    ipc::Relaunch {
                        binary: plan.binary.clone(),
                        session,
                        profile: client.profile.clone(),
                    },
                ));
                self.reply(id, Response::Result(Ok(String::new())));
                self.quit = true;
            }
            Request::Kill { apply } => {
                let text = if apply {
                    "stopping this catalog's servers and all its clients".into()
                } else {
                    format!(
                        "would stop {} session server(s), {} connected instance(s); add --apply",
                        self.owners.len(),
                        self.catalog.clients.len()
                    )
                };
                self.reply(id, Response::Result(Ok(text)));
                self.quit |= apply;
            }
        }
        Ok(())
    }

    /// No running decoration, plugin set or session is touched until every
    /// affected layer has passed validation and its revision is stored.
    fn apply_configuration(
        &mut self,
        pending: Prepared,
        reload_sessions: bool,
    ) -> Result<(), String> {
        let mut sessions = Vec::new();
        for (id, owner) in &self.owners {
            if reload_sessions {
                sessions.push((
                    *id,
                    owner.stage_decoration(Mode::Reload, &pending.library, &self.shell)?,
                ));
            } else {
                pending
                    .library
                    .validate_session(&owner.layer, &owner.state, &self.shell)?;
            }
        }
        for client in &self.catalog.clients {
            pending
                .library
                .effective(client.profile.as_deref(), &Layer::default())?;
        }
        let (library, warnings) = pending.accept()?;
        for (_, plan) in &sessions {
            plan.accept()?;
        }
        self.config_stamp = Library::history_stamp(&library.root)?;
        for (id, plan) in sessions {
            self.owners.get_mut(&id).unwrap().use_decoration(plan.layer);
        }
        self.library = library;
        self.views.clear();
        for owner in self.owners.values_mut() {
            owner.write_commands(&self.library, &self.catalog.activities);
        }
        for warning in warnings {
            self.broadcast(warning);
        }
        self.dirty = true;
        Ok(())
    }

    fn poll_configuration(&mut self) -> Result<(), String> {
        let stamp = Library::history_stamp(&self.library.root)?;
        if self.config_stamp != stamp {
            self.config_stamp = stamp;
            let pending = Library::prepare(self.library.root.clone(), Mode::History)?;
            self.apply_configuration(pending, false)?;
        }
        Ok(())
    }

    fn poll_session_configuration(&mut self) {
        let mut errors = Vec::new();
        for (id, owner) in &mut self.owners {
            match owner.poll_decoration(&self.library, &self.shell) {
                Ok(true) => {
                    self.views.retain(|(_, session), _| session != id);
                    owner.write_commands(&self.library, &self.catalog.activities);
                    self.dirty = true;
                }
                Ok(false) => {}
                Err(error) => errors.push(error),
            }
        }
        for error in errors {
            self.broadcast(error);
        }
    }

    /// The connected instance that typed into a terminal last.
    fn typist(&self, session: u64, terminal: u64) -> Option<u64> {
        self.last_input
            .get(&(session, terminal))
            .copied()
            .filter(|id| self.catalog.client(*id).is_some())
    }

    /// A pane can have exited before this viewer attached. Offer navigation
    /// without changing the session's active pane or restarting anything.
    fn reveal_unavailable_pane(&mut self, client: u64, session: u64) {
        let state = &self.owners[&session].state;
        if state
            .active_terminal()
            .and_then(|id| state.terminal(id))
            .is_some_and(|t| t.status != Status::Running)
        {
            let mut nui = self.projection(Some(client));
            let c = self.catalog.client_mut(client).unwrap();
            if nui.navigation.is_none() {
                c.nav_tabs.open(&mut nui);
                c.navigation = nui.navigation;
                c.representation = nui.representation;
                c.nav_list = nui.nav_list;
                c.message = nui.message;
            }
        }
    }

    fn input_owner(&mut self, session: u64, terminal: u64, client: u64) {
        if self.last_input.insert((session, terminal), client) != Some(client) {
            // The colors and size of the instance typing are the ones of the
            // session. Fit the PTY BEFORE forwarding this client's first bytes:
            // otherwise a command such as `stty size` can race the next draw.
            self.paint(client);
            self.dirty = true;
            self.draw();
        }
    }

    fn copy_pi_session(&mut self, client: u64, id: String) {
        let outer = self.outer.entry(client).or_default();
        outer.bytes.extend(crate::visual::clipboard(&id));
        outer.pi_tip = Some((id, Instant::now() + Duration::from_secs(8)));
        self.dirty = true;
    }

    fn mouse(&mut self, id: u64, m: ratatui::crossterm::event::MouseEvent) -> Result<(), String> {
        use ratatui::crossterm::event::{MouseButton::Left, MouseEventKind::*};
        let c = self.catalog.client(id).unwrap();
        let searching = c.pane_search.is_some();
        let visual = c.visual.is_some();
        if self
            .outer
            .get(&id)
            .is_some_and(|o| o.help.is_some() || o.pane_prompt.is_some())
        {
            return Ok(());
        }
        let raw = Position::new(m.column, m.row);
        let mut p = raw;
        let Some(area) = self
            .peers
            .get(&id)
            .and_then(|p| p.render.as_ref())
            .map(|r| r.cells().area)
        else {
            return Ok(());
        };
        let old = std::mem::replace(
            &mut self.outer.entry(id).or_default().pointer,
            area.contains(p).then_some(p),
        );
        if m.kind == Moved {
            let outer = &self.outer[&id];
            let frame = |p: Position| {
                !searching && outer.frame_at(p).is_some() && self.panel_at(id, area, p).is_none()
            };
            self.dirty |= old.and_then(|p| outer.badge_at(p))
                != outer.pointer.and_then(|p| outer.badge_at(p))
                || old.is_some_and(frame) != outer.pointer.is_some_and(frame)
                || old.and_then(|old| self.grip(id, area, old))
                    != area.contains(p).then(|| self.grip(id, area, p)).flatten();
            return Ok(());
        }
        if !area.contains(p) {
            if area.is_empty() || !matches!(m.kind, Drag(Left) | Up(Left)) {
                return Ok(());
            }
            // A release reported past an edge still finishes the gesture.
            p.x = p.x.clamp(area.x, area.right() - 1);
            p.y = p.y.clamp(area.y, area.bottom() - 1);
        }
        if m.kind == Down(Left) && !visual {
            // Act on the saved value before the click can become a text selection.
            if let Some((_, session)) = self.outer[&id].badge_at(p) {
                let session = session.clone();
                self.cancel_pointer(id);
                self.copy_pi_session(id, session);
                return Ok(());
            }
            let outer = self.outer.get_mut(&id).unwrap();
            self.dirty |= outer.pi_tip.take().is_some();
            if outer.pi_tip_area.take().is_some_and(|hit| hit.contains(p)) {
                return Ok(());
            }
        }
        if searching {
            return Ok(());
        }
        if let Some(editor) = self.editor_terminal(id) {
            if matches!(m.kind, ScrollUp | ScrollDown) {
                let tab = self.outer.get_mut(&id).unwrap().editor.as_mut().unwrap();
                let wheel = Scroll::Wheel {
                    up: m.kind == ScrollUp,
                    at: (p.x - area.x, p.y - area.y),
                };
                let next = self.shells.scroll(editor, area.height, tab.scroll, wheel);
                self.dirty |= next != tab.scroll;
                tab.scroll = next;
            }
            return Ok(());
        }
        match m.kind {
            ScrollUp | ScrollDown => {
                let up = m.kind == ScrollUp;
                if !self.visual_wheel(id, up) {
                    self.wheel(id, area, p, up);
                }
                return Ok(());
            }
            Down(Left) => {
                self.cancel_pointer(id);
                let was = self.catalog.client(id).is_some_and(|c| c.visual.is_some());
                let toast = self
                    .outer
                    .get(&id)
                    .filter(|o| !was && o.toast_area.is_some_and(|hit| hit.contains(p)))
                    .and_then(|o| o.notices.current())
                    .filter(|t| t.expires > Instant::now());
                if let Some(t) = toast {
                    let source = t.source;
                    self.outer.entry(id).or_default().notices.dismiss();
                    if let Some(source) = source {
                        self.focus_notice(id, source)?;
                    }
                    self.dirty = true;
                    return Ok(());
                }
                if let Some(grip) = self.grip(id, area, p) {
                    self.outer.entry(id).or_default().resize = Some(Resize {
                        grip,
                        from: p,
                        share: None,
                    });
                    self.dirty = true;
                    return Ok(());
                }
                if !was
                    && self.panel_at(id, area, p).is_none()
                    && let Some(place) = self.outer[&id].frame_at(p)
                {
                    return self.focus_pane(id, place);
                }
                self.begin_drag(id, p, was);
            }
            Drag(Left) | Up(Left) if self.outer.get(&id).is_some_and(|o| o.resize.is_some()) => {
                let outer = self.outer.entry(id).or_default();
                let resize = outer.resize.as_mut().unwrap();
                let same = match resize.grip.axis() {
                    Axis::Horizontal => p.y == resize.from.y,
                    Axis::Vertical => p.x == resize.from.x,
                };
                resize.share = if same {
                    None
                } else {
                    match &resize.grip {
                        Grip::Panel(name, _) => self
                            .catalog
                            .panels
                            .named(name)
                            .map(|pnl| pnl.percent_at(area, p)),
                        Grip::Split(grip) => Some(grip.share_at(p)),
                    }
                };
                if matches!(m.kind, Up(_)) {
                    let resize = outer.resize.take().unwrap();
                    if let Some(share) = resize.share {
                        match resize.grip {
                            Grip::Panel(name, _) => self.keep_size(id, &name, share)?,
                            Grip::Split(grip) => {
                                let mut next = self.projection(Some(id));
                                if next.resize_split(grip.key, share) {
                                    self.commit(id, next)?;
                                }
                            }
                        }
                    }
                }
            }
            Drag(Left) | Up(Left) => {
                if let Some(place) = self.drag_mouse(id, raw, matches!(m.kind, Up(_))) {
                    self.focus_pane(id, place)?;
                }
            }
            _ => {}
        }
        self.dirty = true;
        Ok(())
    }

    fn focus_notice(&mut self, client: u64, source: Place) -> Result<(), String> {
        let mut nui = self.projection(Some(client));
        let Some(at) = source.resolve(&nui, Level::Pane) else {
            return Ok(());
        };
        self.end_visual(client);
        let presence = self.catalog.client_mut(client).unwrap();
        presence.visits.open = false;
        presence.direct = None;
        presence.overlays = Default::default();
        self.outer.entry(client).or_default().nav_key.reset();
        nui.focus(at);
        self.commit_view(client, nui, true)
    }

    /// The containers of the catalog, sized as the client's session keeps
    /// them or as it drags one.
    fn panels(&self, client: u64) -> Panels {
        let Some(c) = self.catalog.client(client) else {
            return self.catalog.panels.clone();
        };
        let states = self
            .owners
            .get(&c.session)
            .map_or(&[][..], |o| o.state.containers.as_slice());
        let mut panels = self.catalog.panels.sized(states);
        if let Some(Resize {
            grip: Grip::Panel(name, _),
            share: Some(percent),
            ..
        }) = self.outer.get(&client).and_then(|o| o.resize.as_ref())
        {
            panels.resize(name, *percent);
        }
        panels
    }

    /// The open container on top at `p`, with its sized area.
    fn panel_at(
        &self,
        client: u64,
        area: ratatui::layout::Rect,
        p: ratatui::layout::Position,
    ) -> Option<(Panel, ratatui::layout::Rect)> {
        let c = self
            .catalog
            .client(client)
            .filter(|c| c.visual.is_none() && c.direct.is_none())?;
        let panels = self.panels(client);
        panels
            .areas(area, &c.overlays)
            .into_iter()
            .rev()
            .find(|(_, at)| at.contains(p))
            .map(|(panel, at)| (panel.clone(), at))
    }

    /// The container whose grip is at `p`, unless another one covers it.
    fn grip(
        &self,
        client: u64,
        area: ratatui::layout::Rect,
        p: ratatui::layout::Position,
    ) -> Option<Grip> {
        let c = self.catalog.client(client)?;
        if c.direct.is_some() || c.visual.is_some() || c.pane_search.is_some() {
            return None;
        }
        if let Some((panel, at)) = self.panel_at(client, area, p) {
            return panel
                .grip(at, p)
                .then(|| Grip::Panel(panel.name.clone(), panel.resize_axis()));
        }
        self.outer
            .get(&client)?
            .grips
            .iter()
            .rev()
            .find(|g| g.line.contains(p))
            .copied()
            .map(Grip::Split)
    }

    /// Over a container, the wheel belongs to its shell. Otherwise it
    /// bookmarks the pane under the mouse, independently for each viewer.
    fn wheel(&mut self, client: u64, area: Rect, p: Position, up: bool) {
        let wheel_at = |area: Rect| Scroll::Wheel {
            up,
            at: (p.x - area.x, p.y - area.y),
        };
        if let Some((panel, at)) = self.panel_at(client, area, p) {
            let session = self.catalog.client(client).unwrap().session;
            let state = &self.owners[&session].state;
            if let Some(pane) = state.active_pane()
                && let Some(container) = state.container(&panel.name)
            {
                let rows = ui::container_rows(at, &panel, container.row);
                for row in [Row::Global, Row::Local] {
                    let body = ui::terminal_body(rows[row as usize]);
                    if body.contains(p)
                        && let Some(tab) = row
                            .scope(pane.uid)
                            .and_then(|scope| container.tabs(scope))
                            .and_then(Tabs::selected)
                    {
                        self.scroll_tab(client, session, tab.terminal, body.height, wheel_at(body));
                        break;
                    }
                }
            }
            return;
        }
        if self
            .catalog
            .client(client)
            .is_none_or(|c| c.direct.is_some() || c.visual.is_some())
        {
            return;
        }
        let Some(&(frame, place)) = self.outer.get(&client).and_then(|outer| {
            outer
                .panes
                .iter()
                .rev()
                .find(|(frame, _)| frame.body.contains(p))
        }) else {
            return;
        };
        self.scroll_pane(client, place, frame.body.height, wheel_at(frame.body));
    }

    fn scroll_pane(&mut self, client: u64, place: Place, height: u16, input: Scroll) {
        let Some(owner) = self.owners.get(&place.session) else {
            return;
        };
        let Some(pane) = owner
            .state
            .workspaces
            .iter()
            .flat_map(|w| &w.windows)
            .flat_map(|w| &w.panes)
            .find(|pane| pane.uid == place.uid)
        else {
            return;
        };
        let outer = self.outer.entry(client).or_default();
        let mark = outer.scrolls.get(&place).copied();
        let next = owner.runtime.scroll(pane.terminal, height, mark, input);
        if let Some(next) = next {
            outer.scrolls.insert(place, next);
            outer.welcome.remove(&place);
        } else {
            outer.scrolls.remove(&place);
        }
        self.dirty |= next != mark;
    }

    /// A container dragged to `percent` keeps it in the client's session.
    fn keep_size(&mut self, client: u64, name: &str, percent: u16) -> Result<(), String> {
        let Some(panel) = self.catalog.panels.named(name).cloned() else {
            return Ok(());
        };
        let mut next = self.projection(Some(client));
        let attached = next.attached;
        let Some(session) = next.sessions.get_mut(attached) else {
            return Ok(());
        };
        panel.remember(&mut session.containers, percent);
        self.commit(client, next)
    }

    fn raise_navigation(&mut self, client: u64) -> Result<(), String> {
        let Some(panel) = self.catalog.surface(client, Surface::Navigation) else {
            return Ok(());
        };
        let name = panel.name.clone();
        let mut next = self.projection(Some(client));
        let c = self.catalog.client_mut(client).unwrap();
        if next.navigation.is_none() {
            c.nav_tabs.open(&mut next);
        }
        c.direct = None;
        c.overlays.raise(&name);
        self.commit(client, next)
    }

    fn toggle_navigation(&mut self, client: u64) -> Result<(), String> {
        let Some(panel) = self.catalog.surface(client, Surface::Navigation).cloned() else {
            return Ok(());
        };
        if self.catalog.front(client) != Some(&panel) {
            return self.raise_navigation(client);
        }
        let mut next = self.projection(Some(client));
        self.catalog.toggle_panel(client, &panel, &mut next);
        self.commit(client, next)
    }

    fn direct_surface(
        &mut self,
        client: u64,
        surface: Surface,
        representation: Option<StateRepresentation>,
    ) -> Result<(), String> {
        let mut next = self.projection(Some(client));
        let c = self
            .catalog
            .client_mut(client)
            .ok_or("client is not attached")?;
        let same =
            c.direct == Some(surface) && representation.is_none_or(|r| next.representation == r);
        if c.direct == Some(Surface::Navigation) && (same || surface != Surface::Navigation) {
            nav::close(&mut next);
        }
        c.direct = (!same).then_some(surface);
        if !same && surface == Surface::LsAll {
            c.list.cursor = None;
        }
        if !same && surface == Surface::Visits {
            c.visits.reset_selection();
        }
        if !same && let Some(representation) = representation {
            if next.navigation.is_none() {
                c.nav_tabs.open(&mut next);
            }
            next.representation = representation;
        }
        self.outer.entry(client).or_default().nav_key.reset();
        self.commit(client, next)
    }

    fn editor_terminal(&self, client: u64) -> Option<u64> {
        self.outer
            .get(&client)?
            .editor
            .as_ref()
            .filter(|e| !e.suspended)
            .map(|e| e.id)
    }

    fn open_editor(&mut self, client: u64) -> Result<(), String> {
        self.cancel_pointer(client);
        if let Some(outer) = self.outer.get_mut(&client)
            && let Some(editor) = &mut outer.editor
        {
            editor.suspended = false;
            outer.nav_key.reset();
            self.dirty = true;
            return Ok(());
        }
        let draft = self.library.edit()?;
        let editor = self.library.editor();
        let (command, args) = config::editor_command(editor, &self.library.root, &draft.path)?;
        let shell_command = editor.filter(|e| e.shell).map(|e| e.program.clone());
        let id = self.next_shell;
        self.next_shell += 1;
        let area = self.peers[&client]
            .render
            .as_ref()
            .ok_or("no client screen")?
            .cells()
            .area;
        self.shells.size = (area.height, area.width);
        self.shells.spawn(&crate::state::Terminal {
            id,
            command,
            args,
            cwd: Some(self.library.root.to_string_lossy().into()),
            ..Default::default()
        })?;
        let outer = self.outer.entry(client).or_default();
        outer.editor = Some(Editor {
            id,
            draft,
            shell_command,
            suspended: false,
            scroll: None,
        });
        outer.nav_key.reset();
        self.dirty = true;
        Ok(())
    }

    fn finish_editor(&mut self, client: u64, editor: Editor, code: i32) {
        let Editor {
            mut draft,
            shell_command,
            ..
        } = editor;
        let result = match draft.text() {
            Ok(text) if code != 0 => {
                let error = match shell_command {
                    Some(name) => format!("{name} exited ({code}); check your shell config"),
                    None => format!("editor exited with status {code}"),
                };
                if text.is_none() {
                    self.notice(client, format!("Config unchanged: {error}"));
                    return;
                }
                Err(error)
            }
            Ok(Some(text)) => self
                .library
                .edited(&draft, text)
                .and_then(|pending| self.apply_configuration(pending, false)),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            draft.keep();
            self.notice(
                client,
                format!("Config unchanged: {error}. Draft: {}", draft.path.display()),
            );
        }
    }

    fn passthrough_target(&self, client: u64) -> Option<(u64, u64)> {
        if let Some(id) = self.editor_terminal(client) {
            return Some((0, id));
        }
        let c = self.catalog.client(client)?;
        let state = &self.owners.get(&c.session)?.state;
        let tab = if c.direct.is_none() {
            self.front_tab(client).map(|(_, tab)| tab.terminal)
        } else {
            None
        };
        let id = tab.or_else(|| state.active_terminal())?;
        (state.terminal(id)?.status == Status::Running).then_some((c.session, id))
    }

    fn passthrough_input(&mut self, client: u64, send: impl FnOnce(&Runtime, u64)) {
        let Some((session, id)) = self.passthrough_target(client) else {
            return;
        };
        let outer = self.outer.get_mut(&client).unwrap();
        let runtime = if session == 0 {
            outer.editor.as_mut().unwrap().scroll = None;
            &self.shells
        } else {
            outer.tab_scrolls.remove(&(session, id));
            if let Some(pane) = self.owners[&session].state.active_pane()
                && pane.terminal == id
            {
                let place = Place {
                    session,
                    uid: pane.uid,
                };
                outer.scrolls.remove(&place);
                outer.welcome.remove(&place);
            }
            self.input_owner(session, id, client);
            &self.owners[&session].runtime
        };
        send(runtime, id);
        self.dirty = true;
    }

    fn key(&mut self, client: u64, key: KeyEvent) -> Result<(), String> {
        let outer = self.outer.entry(client).or_default();
        if keys::ctrl_alt(&key, KeyCode::Char(' ')) {
            if key.kind == KeyEventKind::Press {
                outer.passthrough = !outer.passthrough;
                outer.nav_key.reset();
                outer.pane_prefix = false;
                outer.pane_prompt = None;
                outer.pi_tip = None;
                self.dirty = true;
            }
            return Ok(());
        }
        if outer.passthrough {
            if key.kind != KeyEventKind::Release {
                self.passthrough_input(client, |runtime, id| {
                    runtime.write(id, &keys::encode(&key, runtime.keys(id)));
                });
            }
            return Ok(());
        }
        if key.kind == KeyEventKind::Press {
            outer.pane_command_key = None;
        } else if outer.pane_command_key == Some(key.code) {
            if key.kind == KeyEventKind::Release {
                outer.pane_command_key = None;
            }
            return Ok(());
        }
        if key.kind != KeyEventKind::Release {
            self.dirty |= outer.pi_tip.take().is_some();
            self.finish_mouse_copy(client);
        }
        if self.pane_prompt_key(client, &key)?
            || self.help_input(client, &key)?
            || self.search_input(client, &key)?
        {
            return Ok(());
        }
        if let Some(id) = self.editor_terminal(client) {
            if key.kind != KeyEventKind::Release {
                self.outer
                    .get_mut(&client)
                    .unwrap()
                    .editor
                    .as_mut()
                    .unwrap()
                    .scroll = None;
                self.shells
                    .write(id, &keys::encode(&key, self.shells.keys(id)));
                self.dirty = true;
            }
            return Ok(());
        }
        if keys::notation(&key).is_some_and(|k| self.library.is_config_key(&k)) {
            return if key.kind == KeyEventKind::Press {
                self.open_editor(client)
            } else {
                Ok(())
            };
        }
        if self.pane_prefix_input(client, &key)? {
            return Ok(());
        }
        let front = self.catalog.front(client).cloned();
        let direct = self.catalog.client(client).and_then(|c| c.direct);
        let row = front.as_ref().map_or(Row::Content, |panel| {
            self.container_row(client, &panel.name)
        });
        let surface = direct.or_else(|| {
            front
                .as_ref()
                .filter(|_| row == Row::Content)
                .map(|p| p.surface)
        });
        let (session, decoration) = self.decoration(client, surface)?;
        if direct.is_none()
            && self
                .catalog
                .client(client)
                .is_some_and(|c| c.visual.is_none())
        {
            let mut settings = decoration.gestures;
            if front.is_some() {
                settings.hold_escape_ms = 0;
            }
            let nav_key = &mut self.outer.entry(client).or_default().nav_key;
            match nav_key.key(&key, true, settings, Instant::now()) {
                Action::Open => return self.raise_navigation(client),
                Action::Consume => return Ok(()),
                Action::Pass => {}
            }
        }
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }
        if self.visual_key(client, &key, &decoration) {
            return Ok(());
        }
        let mut next = self.projection(Some(client));
        if let Some(k) = keys::notation(&key)
            && let Some(event) = ["vimcp-terminal", "vimcp-block", "vimcp"]
                .into_iter()
                .find(|action| decoration.binds(action, &k))
        {
            if let Some(place) = next
                .location()
                .and_then(|a| Place::at(&next, Level::Pane, a))
            {
                self.fire(event, place, &[client], Payload::None);
            }
            return Ok(());
        }
        if surface.is_none()
            && front.is_none()
            && let Some(place) = next
                .location()
                .and_then(|at| Place::at(&next, Level::Pane, at))
        {
            self.outer.entry(client).or_default().welcome.remove(&place);
            self.dirty = true;
        }
        if let Some(k) = keys::notation(&key) {
            if let Some((_, surface, repr)) = [
                (
                    "direct-nav",
                    Surface::Navigation,
                    Some(StateRepresentation::Native),
                ),
                (
                    "direct-files",
                    Surface::Navigation,
                    Some(StateRepresentation::Fs),
                ),
                ("direct-visits", Surface::Visits, None),
                ("direct-ls-all", Surface::LsAll, None),
            ]
            .into_iter()
            .find(|(action, _, _)| decoration.binds(action, &k))
            {
                return if key.kind == KeyEventKind::Press {
                    self.direct_surface(client, surface, repr)
                } else {
                    Ok(())
                };
            }
            let toggle = if let Some(name) = decoration.container_key(&k) {
                self.catalog.panels.named(name)
            } else if decoration.binds("panel", &k) {
                if key.kind == KeyEventKind::Press {
                    self.outer.entry(client).or_default().nav_key.reset();
                    return self.toggle_navigation(client);
                }
                return Ok(());
            } else if decoration.binds("visits", &k) {
                self.catalog.surface(client, Surface::Visits)
            } else {
                None
            };
            if let Some(panel) = toggle.cloned() {
                if key.kind == KeyEventKind::Press {
                    self.outer.entry(client).or_default().nav_key.reset();
                    self.catalog.toggle_panel(client, &panel, &mut next);
                    return self.commit(client, next);
                }
                return Ok(());
            }
            if let Some(panel) = &front {
                if row != Row::Content {
                    return self.terminal_row_key(client, panel, next, key, &k, &decoration);
                }
                let editing = surface == Some(Surface::Navigation)
                    && next.navigation.as_ref().is_some_and(|nav| {
                        nav.operation.is_some() || nav.search.as_ref().is_some_and(|s| s.editing)
                    });
                if !editing && let Some(step) = Self::row_step(&decoration, &k) {
                    let attached = next.attached;
                    if let Some(c) = next.sessions[attached].container_mut(&panel.name) {
                        c.row = c.row.step(step);
                        return self.commit(client, next);
                    }
                }
                if surface == Some(Surface::Empty) {
                    if decoration.binds("back", &k) {
                        self.catalog.toggle_panel(client, panel, &mut next);
                        return self.commit(client, next);
                    }
                    return Ok(());
                }
            }
            if surface == Some(Surface::Notifications) {
                if decoration.binds("back", &k)
                    && let Some(panel) = &front
                {
                    self.catalog.toggle_panel(client, panel, &mut next);
                    return self.commit(client, next);
                }
                let notices = &mut self.outer.entry(client).or_default().notices;
                if decoration.binds("next", &k) {
                    notices.step(1);
                } else if decoration.binds("previous", &k) {
                    notices.step(-1);
                } else if decoration.binds("enter", &k)
                    && let Some(source) = notices.source()
                {
                    return self.focus_notice(client, source);
                }
                self.dirty = true;
                return Ok(());
            }
            if matches!(surface, Some(Surface::Visits | Surface::LsAll)) {
                let c = self.catalog.client_mut(client).unwrap();
                let now = Instant::now();
                let list = surface == Some(Surface::LsAll);
                if decoration.binds("back", &k) || decoration.binds("enter", &k) {
                    let at = if !decoration.binds("enter", &k) {
                        None
                    } else if list {
                        c.list
                            .location(&next)
                            .map(|at| c.list.settings.target(&next, at))
                    } else {
                        c.visits
                            .chosen(now)
                            .and_then(|p| p.resolve(&next, Level::Pane))
                    };
                    if let Some(at) = at {
                        let nav = next.navigation.take();
                        next.enter(at);
                        next.navigation = nav;
                    }
                    if direct.is_some() {
                        c.direct = None;
                    } else if let Some(panel) = front.as_ref() {
                        self.catalog.toggle_panel(client, panel, &mut next);
                    }
                    self.commit_view(client, next, at.is_some())?;
                } else if list {
                    if let Some(cursor) = c.list.location(&next)
                        && let Some(key) = decoration.navigation_key(&k)
                    {
                        let at = c.list.settings.key(&next, cursor, key.code);
                        c.list.cursor = Place::at(&next, Level::Pane, at);
                    }
                } else if decoration.binds("next-tab", &k) {
                    c.visits.cycle(true);
                } else if decoration.binds("previous-tab", &k) {
                    c.visits.cycle(false);
                } else if decoration.binds("next", &k) {
                    c.visits.step(1, false, now);
                } else if decoration.binds("previous", &k) {
                    c.visits.step(-1, false, now);
                } else if decoration.binds("raise", &k) {
                    c.visits.step(-1, true, now);
                } else if decoration.binds("lower", &k) {
                    c.visits.step(1, true, now);
                }
                self.dirty = true;
                return Ok(());
            }
        }
        let Some(notation) = keys::notation(&key) else {
            return Ok(());
        };
        if surface.is_none()
            && let Some(place) = next
                .location()
                .and_then(|at| Place::at(&next, Level::Pane, at))
            && (decoration.binds("scroll-up", &notation)
                || decoration.binds("scroll-down", &notation))
        {
            if let Some((frame, _)) = self.outer[&client]
                .panes
                .iter()
                .find(|(_, at)| at == &place)
            {
                self.scroll_pane(
                    client,
                    place,
                    frame.body.height,
                    Scroll::Page {
                        up: decoration.binds("scroll-up", &notation),
                    },
                );
            }
            return Ok(());
        }
        if surface.is_none()
            && front.is_none()
            && self.main_key(client, &key, &notation, &next, &decoration)?
        {
            return Ok(());
        }
        if surface == Some(Surface::Navigation)
            && self.merge_input(client, &notation, &mut next, &decoration)?
        {
            return Ok(());
        }
        if let Some(navigation) = &next.navigation {
            let typing = navigation.operation.as_ref().is_some_and(|op| {
                matches!(op, Operation::Create { .. } | Operation::Rename { .. })
            }) || navigation.search.as_ref().is_some_and(|s| s.editing);
            // Plain tab bindings must remain typeable in prompts. Modified
            // bindings (Alt+Left/Right by default) can park a live prompt.
            let plain_text = matches!(key.code, KeyCode::Char(_))
                && (key.modifiers - KeyModifiers::SHIFT).is_empty();
            if (!typing || !plain_text)
                && let Some((_, action)) = nav::tabs::Action::KEYS
                    .into_iter()
                    .find(|(name, _)| decoration.binds(name, &notation))
            {
                self.catalog
                    .client_mut(client)
                    .unwrap()
                    .nav_tabs
                    .apply(&mut next, action);
                return self.commit(client, next);
            }
        }
        // plugin keys of navigation act on the native representation
        if next.navigation.as_ref().is_none_or(|nav| {
            nav.operation.is_none()
                && nav.search.is_none()
                && next.representation == StateRepresentation::Native
        }) {
            let plugins = self
                .views
                .entry((client, session))
                .or_insert_with(|| Plugins::new(self.shell.clone()));
            plugins.sync(&decoration.plugins)?;
            plugins.client = Some(ClientContext {
                id: client,
                session,
                profile: self
                    .catalog
                    .client(client)
                    .and_then(|client| client.profile.clone()),
            });
            let mode = if next.navigation.is_some() {
                "navigate"
            } else {
                "view"
            };
            if let Some(result) = plugins.key(mode, &notation, &next) {
                return self.commit(client, result?);
            }
        }
        if let Some(navigation) = &next.navigation {
            let c = self.catalog.client_mut(client).unwrap();
            if navigation.operation.is_none()
                && navigation.search.is_none()
                && next.representation == StateRepresentation::Native
            {
                let (focus, at) = (navigation.focus, navigation.cursor);
                use crate::editing::Mode;
                if let Some((_, mode)) = [
                    ("select", Mode::Select),
                    ("cut", Mode::Cut),
                    ("copy", Mode::Copy),
                ]
                .into_iter()
                .find(|(action, _)| decoration.binds(action, &notation))
                {
                    c.shelf.mark(&next, focus, at, mode)?;
                    self.dirty = true;
                    return Ok(());
                }
                if decoration.binds("back", &notation) && !c.shelf.list.is_empty() {
                    c.shelf = Default::default();
                    self.dirty = true;
                    return Ok(());
                }
                let before = decoration.binds("paste-before", &notation);
                if before || decoration.binds("paste", &notation) {
                    let destination = (c.nav_tabs.summary().1 > 1)
                        .then(|| nav::tabs::Tab::capture(&next))
                        .flatten();
                    c.shelf.paste(&mut next, focus, at, before)?;
                    if let Some(destination) = destination {
                        destination.restore(&mut next);
                    }
                    let cut = c.shelf.mode == Mode::Cut;
                    self.commit(client, next)?;
                    if cut && let Some(c) = self.catalog.client_mut(client) {
                        c.shelf = Default::default();
                    }
                    return Ok(());
                }
            }
            let translated = if navigation.operation.is_some()
                || navigation
                    .search
                    .as_ref()
                    .is_some_and(|search| search.editing)
            {
                Some(key)
            } else {
                decoration.navigation_key(&notation)
            };
            if let Some(key) = translated {
                match nav::key(&mut next, &key, &self.shell) {
                    nav::Outcome::Quit => {
                        self.disconnect(client);
                        return Ok(());
                    }
                    nav::Outcome::Shutdown => {
                        self.quit = true;
                        return Ok(());
                    }
                    nav::Outcome::Stay => {}
                }
                let entered = key.code == ratatui::crossterm::event::KeyCode::Enter
                    && next.navigation.is_none();
                if next.navigation.is_none()
                    && let Some(panel) = self.catalog.front(client).cloned()
                {
                    self.catalog.toggle_panel(client, &panel, &mut next);
                }
                self.commit_view(client, next, entered)?;
            }
        } else if let Some(at) = next.location()
            && let Some(terminal) = next.shown(at)
        {
            let session = next.sessions[at.session].id;
            if terminal.status == Status::Running && self.outer[&client].normal {
                return Ok(());
            }
            self.input_owner(session, terminal.id, client);
            if terminal.status == Status::Running {
                if let Some(place) = Place::at(&next, Level::Pane, at) {
                    self.outer.entry(client).or_default().scrolls.remove(&place);
                }
                let runtime = &self.owners[&session].runtime;
                let mode = runtime.keys(terminal.id);
                runtime.write(terminal.id, &keys::encode(&key, mode));
                self.dirty = true;
            } else if decoration.binds("restart", &notation) {
                next.enter(at);
                self.commit(client, next)?;
            }
        }
        Ok(())
    }

    fn paste(&mut self, client: u64, text: &str) -> Result<(), String> {
        if self.outer.get(&client).is_some_and(|o| o.passthrough) {
            self.passthrough_input(client, |runtime, id| runtime.paste(id, text));
            return Ok(());
        }
        self.finish_mouse_copy(client);
        self.dirty |= self
            .outer
            .entry(client)
            .or_default()
            .pi_tip
            .take()
            .is_some();
        if self.pane_prompt_paste(client, text) {
            return Ok(());
        }
        if let Some(help) = self.outer.entry(client).or_default().help.as_mut() {
            help.paste(text);
            self.dirty = true;
            return Ok(());
        }
        if self.search_paste(client, text) {
            return Ok(());
        }
        if let Some(id) = self.editor_terminal(client) {
            self.outer
                .get_mut(&client)
                .unwrap()
                .editor
                .as_mut()
                .unwrap()
                .scroll = None;
            self.shells.paste(id, text);
            self.dirty = true;
            return Ok(());
        }
        self.outer.entry(client).or_default().nav_key.reset();
        if self
            .catalog
            .client(client)
            .is_none_or(|c| c.visual.is_some())
        {
            return Ok(());
        }
        if let Some(panel) = self.catalog.front(client)
            && self.container_row(client, &panel.name) != Row::Content
        {
            let name = panel.name.clone();
            self.paste_tab(client, &name, text);
            return Ok(());
        }
        let mut next = self.projection(Some(client));
        let surface = self
            .catalog
            .client(client)
            .and_then(|c| c.direct)
            .or_else(|| self.catalog.front(client).map(|p| p.surface));
        if let Some(surface) = surface {
            if surface == Surface::Navigation {
                nav::paste(&mut next, text);
                return self.commit(client, next);
            }
            return Ok(());
        }
        if self.outer[&client].normal
            || std::mem::take(&mut self.outer.get_mut(&client).unwrap().pane_prefix)
        {
            self.dirty = true;
            return Ok(());
        }
        let Some(at) = next.location() else {
            return Ok(());
        };
        let Some(terminal) = next
            .shown(at)
            .filter(|terminal| terminal.status == Status::Running)
        else {
            return Ok(());
        };
        let session = next.sessions[at.session].id;
        if let Some(place) = Place::at(&next, Level::Pane, at) {
            let outer = self.outer.entry(client).or_default();
            outer.welcome.remove(&place);
            outer.scrolls.remove(&place);
        }
        self.input_owner(session, terminal.id, client);
        self.owners[&session].runtime.paste(terminal.id, text);
        self.dirty = true;
        Ok(())
    }

    fn read_catalog(&mut self, text: &str) -> Result<(), String> {
        let mut catalog = Catalog::decode(text)?;
        if catalog
            .clients
            .iter()
            .any(|client| self.catalog.client(client.id).is_none())
        {
            return Err(
                "client nodes are created by connections, not by adding them to the file".into(),
            );
        }
        let mut added = HashMap::new();
        for id in &catalog.sessions {
            if !self.owners.contains_key(id) {
                added.insert(
                    *id,
                    SessionServer::open(
                        self.store.path(),
                        *id,
                        None,
                        self.events.clone(),
                        &self.shell,
                        &self.library,
                        &catalog.activities,
                    )?,
                );
            }
        }
        let mut nui = Nui {
            sessions: catalog
                .sessions
                .iter()
                .map(|id| {
                    self.owners
                        .get(id)
                        .or_else(|| added.get(id))
                        .unwrap()
                        .state
                        .clone()
                })
                .collect(),
            ..Nui::default()
        };
        nui.normalize()?;
        for client in &catalog.clients {
            let owner = self
                .owners
                .get(&client.session)
                .or_else(|| added.get(&client.session))
                .unwrap();
            self.library
                .effective(client.profile.as_deref(), &owner.layer)?;
        }
        let deleted: Vec<u64> = self
            .catalog
            .clients
            .iter()
            .filter(|client| catalog.client(client.id).is_none())
            .map(|client| client.id)
            .collect();
        for id in deleted {
            self.disconnect(id);
        }
        catalog
            .clients
            .retain(|client| self.peers.contains_key(&client.id));
        self.owners.extend(added);
        self.owners.retain(|id, _| catalog.sessions.contains(id));
        self.next_session = self
            .next_session
            .max(catalog.sessions.iter().copied().max().unwrap_or(0) + 1);
        if self.catalog.activities != catalog.activities {
            catalog.activities.warn_manual_pi_commands();
            if self.catalog.activities.pi_launchers() != catalog.activities.pi_launchers() {
                for owner in self.owners.values_mut() {
                    owner.write_commands(&self.library, &catalog.activities);
                }
            }
        }
        self.catalog = catalog;
        let searches: Vec<_> = self
            .catalog
            .clients
            .iter()
            .filter(|c| c.pane_search.is_some())
            .map(|c| c.id)
            .collect();
        for (id, outer) in &mut self.outer {
            if self
                .catalog
                .client(*id)
                .is_some_and(|c| c.pane_search.is_none())
            {
                outer.search_results = Default::default();
            }
        }
        for id in searches {
            self.refresh_search(id, false);
        }
        self.dirty = true;
        Ok(())
    }

    /// Always consume file edits before applying the next interactive mutation.
    fn poll_files(&mut self) {
        if let Some(read) = self.store.poll()
            && let Err(error) = read.and_then(|text| self.read_catalog(&text))
        {
            self.store.reject();
            self.broadcast(format!("global state: {error}"));
        }
        let ids = self.catalog.sessions.clone();
        for id in ids {
            let read = self.owners.get_mut(&id).and_then(SessionServer::poll_state);
            if let Some(read) = read {
                let result = read.and_then(|state| {
                    let mut next = self.projection(None);
                    if let Some(session) = next.sessions.iter_mut().find(|session| session.id == id)
                    {
                        *session = state.clone();
                    }
                    next.normalize()?;
                    self.owners
                        .get_mut(&id)
                        .unwrap()
                        .commit(state, &self.library)
                });
                if let Err(error) = result {
                    self.owners.get_mut(&id).unwrap().store.reject();
                    self.broadcast(format!("session {id}: {error}"));
                }
                self.dirty = true;
            }
        }
        self.poll_session_configuration();
        self.cleanup();
    }

    /// Hold timers run at the input-loop cadence, not the slower file/PTY tick.
    pub fn poll_gestures(&mut self) {
        let now = Instant::now();
        for (id, outer) in &mut self.outer {
            self.dirty |= outer.notices.expire(now);
            if outer
                .pi_tip
                .as_ref()
                .is_some_and(|(_, expires)| *expires <= now)
            {
                outer.pi_tip = None;
                self.dirty = true;
            }
            if outer.drag.is_some()
                && let Some(visual) = self.catalog.client_mut(*id).and_then(|c| c.visual.as_mut())
            {
                self.dirty |= copy_mode::poll_drag(outer, visual, now);
            }
        }
        let pending: Vec<u64> = self
            .outer
            .iter()
            .filter(|(_, outer)| !outer.passthrough && outer.nav_key.waiting())
            .map(|(id, _)| *id)
            .collect();
        for id in pending {
            if self.catalog.client(id).is_none_or(|client| {
                client.pane_search.is_some()
                    || self.outer[&id].help.is_some()
                    || client.direct.is_some()
                    || client.overlays.front().is_some()
                    || client.visual.is_some()
            }) {
                continue;
            }
            let Ok((_, decoration)) = self.decoration(id, None) else {
                continue;
            };
            if self
                .outer
                .get_mut(&id)
                .unwrap()
                .nav_key
                .poll(decoration.gestures, now)
                && let Err(error) = self.raise_navigation(id)
            {
                self.notice(id, error);
            }
        }
    }

    pub fn tick(&mut self) {
        self.poll_files();
        if let Err(error) = self.poll_configuration() {
            self.broadcast(error);
        }
        let mut errors = Vec::new();
        let mut released = Vec::new();
        for (id, owner) in &mut self.owners {
            match owner.observe(&self.library) {
                Ok(changed) => self.dirty |= changed,
                Err(error) => errors.push(error),
            }
            if owner.runtime.release() {
                released.push(*id);
            }
        }
        for session in released {
            self.effects(session);
            self.dirty = true;
        }
        if self.shells.release() {
            self.shell_effects();
            self.dirty = true;
        }
        for error in errors {
            self.broadcast(error);
        }
        self.cleanup();
        self.persist();
        self.dirty |= self.git.poll(
            !self.catalog.clients.is_empty() && self.catalog.activities.tracks_git(),
            self.owners.values().map(|o| &o.state),
        );
        self.dirty |= self.catalog.clients.iter().any(|c| {
            c.visits.order == crate::panels::visits::Order::Long
                && (c.visits.open || c.direct == Some(Surface::Visits))
        });
    }

    pub fn draw(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.focus();
        let mut waiting = false;
        let clients: Vec<u64> = self
            .catalog
            .clients
            .iter()
            .map(|client| client.id)
            .collect();
        for client in clients {
            let Some(mut render) = self
                .peers
                .get_mut(&client)
                .and_then(|peer| peer.render.take())
            else {
                continue;
            };
            if let Some(id) = self.editor_terminal(client) {
                self.draw_editor(client, id, render);
                continue;
            }
            let mut nui = self.projection(Some(client));
            if let Some(source) = self.outer[&client].merge_source
                && let Some(at) = source.resolve(&nui, Level::Pane)
                && nui.message.is_none()
            {
                nui.message = Some(format!(
                    "Merge {}: Enter on a target pane · Esc cancels",
                    nui.label(Level::Pane, at)
                ));
            }
            let Ok((_, decoration)) = self.decoration(client, Some(Surface::Navigation)) else {
                continue;
            };
            let containers = self.panels(client);
            let nav_keys = self.key_surface(client) == Some(Surface::Navigation);
            let c = self.catalog.client(client).unwrap();
            let base_session = c.session;
            let base = self
                .library
                .effective(c.profile.as_deref(), &self.owners[&base_session].layer)
                .unwrap_or_default();
            let plugins = self
                .views
                .entry((client, base_session))
                .or_insert_with(|| Plugins::new(self.shell.clone()));
            let plugin_error = plugins.sync(&base.plugins).err();
            plugins.theme = base.lua_theme();
            let mut place = |name: &str, container: &Container| {
                plugins
                    .layout(name, container)
                    .unwrap_or_else(|| layout::tabs(container))
            };
            let switched;
            let result = {
                let root = Location {
                    session: nui.attached,
                    ..Location::default()
                };
                let area = render.terminal.get_frame().area();
                let outer = self.outer.entry(client).or_default();
                let current = nui.location();
                let zoom = current.filter(|&at| {
                    let Some(pane) = nui.pane(at) else {
                        return false;
                    };
                    outer.zoom == Place::at(&nui, Level::Pane, at)
                        && outer.zoom.is_some()
                        && nui
                            .window(at)
                            .is_some_and(|w| w.split_group(pane.uid).is_some())
                });
                if zoom.is_none() {
                    outer.zoom = None;
                }
                let resize = match &outer.resize {
                    Some(Resize {
                        grip: Grip::Split(grip),
                        share: Some(share),
                        ..
                    }) => Some((grip.key, *share)),
                    _ => None,
                };
                let scene = layout::scene(
                    &nui,
                    Level::Session,
                    root,
                    area,
                    layout::View { zoom, resize },
                    &mut place,
                );
                let mut sized = HashSet::new();
                for shown in scene
                    .panes
                    .iter()
                    .filter(|shown| Some(shown.at) == nui.location())
                    .chain(&scene.panes)
                {
                    if !sized.insert(shown.terminal) {
                        continue;
                    }
                    let session = nui.sessions[shown.at.session].id;
                    let owner = self
                        .last_input
                        .entry((session, shown.terminal))
                        .or_insert(client);
                    if *owner == client {
                        let body = scene.frame(shown).body;
                        self.owners.get_mut(&session).unwrap().runtime.resize(
                            shown.terminal,
                            body.height,
                            body.width,
                        );
                    }
                }
                let panels = containers.areas(area, &c.overlays);
                let pane = nui.location().and_then(|at| nui.pane(at));
                let state = &nui.sessions[nui.attached];
                if c.direct.is_none()
                    && let (Some((panel, at)), Some(pane)) = (panels.last(), pane)
                    && let Some(container) = state.container(&panel.name)
                    && let Some(tab) = container
                        .row
                        .scope(pane.uid)
                        .and_then(|scope| container.tabs(scope))
                        .and_then(Tabs::selected)
                {
                    let rows = ui::container_rows(*at, panel, container.row);
                    let at = ui::terminal_body(rows[container.row as usize]);
                    if !at.is_empty()
                        && *self
                            .last_input
                            .entry((base_session, tab.terminal))
                            .or_insert(client)
                            == client
                    {
                        self.owners.get_mut(&base_session).unwrap().runtime.resize(
                            tab.terminal,
                            at.height,
                            at.width,
                        );
                    }
                }
                let screens = SessionScreens {
                    order: &self.catalog.sessions,
                    owners: &self.owners,
                };
                let outer = self.outer.entry(client).or_default();
                let (screen, more) = match Self::watch(c, &nui, &screens, outer, &mut render) {
                    Ok(watched) => watched,
                    Err(error) => {
                        eprintln!("client {client}: render: {error}");
                        self.disconnect(client);
                        continue;
                    }
                };
                switched = screen;
                waiting |= more;
                if c.visual.is_none() {
                    outer.glass = None;
                    outer.terminal_copy = None;
                } else if outer.glass.is_none() {
                    outer.glass = Some(render.cells().clone());
                }
                let searching = c.pane_search.is_some() || outer.help.is_some();
                let prompting = outer.pane_prompt.is_some();
                let reports = base.mouse
                    || outer.notices.current().is_some()
                    || c.visual.is_some()
                    || c.direct.is_some()
                    || searching
                    || prompting
                    || c.overlays.front().is_some();
                let hovering =
                    !outer.unfocused && c.visual.is_none() && outer.help.is_none() && !prompting;
                let main_hover = hovering && c.direct.is_none() && !searching;
                let hover = main_hover
                    .then(|| hover_grip(outer, &panels, &scene.grips))
                    .flatten();
                outer.grips.clone_from(&scene.grips);
                outer.panes.clear();
                if c.direct.is_none() {
                    outer.panes.extend(scene.panes.iter().filter_map(|shown| {
                        Place::at(&nui, Level::Pane, shown.at).map(|p| (scene.frame(shown), p))
                    }));
                }
                outer.toast_area = None;
                outer.pi_tip_area = None;
                let mut badges = ui::PaneBadges::new(&self.catalog.activities, &self.git);
                let drawn = render.draw(|frame| {
                    if let (Some(v), Some(glass)) = (&c.visual, &outer.glass) {
                        if let Some(copy) = &outer.terminal_copy {
                            frame.buffer_mut().clone_from(glass);
                            copy.snapshot.draw(frame, v);
                        } else {
                            v.draw(frame, glass);
                        }
                    } else if let Some(surface) = c.direct {
                        let area = frame.area();
                        match surface {
                            Surface::Navigation => ui::navigation_in(
                                frame,
                                &nui,
                                &screens,
                                (&decoration, &mut badges),
                                area,
                                (&c.shelf, c.nav_tabs.summary()),
                                !searching,
                            ),
                            Surface::Visits => ui::visits(
                                frame,
                                area,
                                &nui,
                                &screens,
                                &c.visits,
                                (&base, &mut badges),
                                !searching,
                            ),
                            Surface::LsAll => ui::ls_all(
                                frame,
                                area,
                                &nui,
                                &screens,
                                &c.list,
                                (&base, &mut badges),
                                !searching,
                            ),
                            Surface::Notifications => {
                                outer.notices.draw(frame, area, &base, !searching)
                            }
                            Surface::Empty => {}
                        }
                    } else {
                        outer.pane_tops = ui::view(
                            frame,
                            &nui,
                            &screens,
                            &scene,
                            panels.is_empty()
                                && !searching
                                && !prompting
                                && !outer.normal
                                && !outer.pane_prefix,
                            &base,
                            &outer.scrolls,
                        );
                        if let Some(Grip::Split(grip)) = &hover
                            && let Some(shown) = scene.grips.iter().find(|g| g.key == grip.key)
                        {
                            ui::highlight_grip(frame.buffer_mut(), shown.line, &base.theme);
                        }
                        let blocked: Vec<_> = panels.iter().map(|(_, area)| *area).collect();
                        for shown in &scene.panes {
                            let Some(place) = Place::at(&nui, Level::Pane, shown.at) else {
                                continue;
                            };
                            let pane_frame = scene.frame(shown);
                            if let Some((name, event)) = outer.welcome.get(&place) {
                                ui::welcome(frame, pane_frame.body, name, event, &base);
                            }
                            let reserved = badges.draw(
                                frame.buffer_mut(),
                                shown.area,
                                Some((&nui, shown.at)),
                                &base.theme,
                                &blocked,
                            );
                            if let Some(title) = pane_frame.title {
                                ui::pane_title(
                                    frame.buffer_mut(),
                                    Rect {
                                        width: title.width - reserved,
                                        ..title
                                    },
                                    &nui.label(Level::Pane, shown.at),
                                    Some(shown.at) == current,
                                    &base.theme,
                                );
                            }
                        }
                        if panels.is_empty()
                            && !searching
                            && !prompting
                            && (outer.normal || outer.pane_prefix)
                        {
                            ui::mode(frame, &base, outer.pane_prefix);
                        }
                        outer.tab_tops.clear();
                        for &(panel, area) in &panels {
                            badges.cover(area);
                            let active = c.overlays.front() == Some(panel.name.as_str());
                            let d = if panel.surface == Surface::Navigation {
                                &decoration
                            } else {
                                &base
                            };
                            let container = state.container(&panel.name);
                            let row = container.map_or(Row::Content, |c| c.row);
                            let pane = pane.map_or(0, |p| p.uid);
                            let insert = row
                                .scope(pane)
                                .and_then(|scope| container?.tabs(scope))
                                .and_then(Tabs::selected)
                                .is_some_and(|t| t.insert);
                            let rows = ui::container(frame, area, panel, active, row, insert, d);
                            for terminal_row in [Row::Global, Row::Local] {
                                let at = rows[terminal_row as usize];
                                let scope = terminal_row.scope(pane).unwrap();
                                let tabs = container.and_then(|c| c.tabs(scope));
                                let cut = c
                                    .tab_cut
                                    .as_ref()
                                    .filter(|p| p.matches(base_session, &panel.name, scope));
                                let focused = active && !searching && row == terminal_row;
                                ui::container_tabs(
                                    frame,
                                    at,
                                    terminal_row,
                                    tabs,
                                    focused,
                                    cut.map(|p| p.terminal),
                                    &base,
                                );
                                if let Some(tab) = tabs.and_then(Tabs::selected)
                                    && let Some(terminal) = state.terminal(tab.terminal)
                                {
                                    let scroll = outer
                                        .tab_scrolls
                                        .get(&(base_session, tab.terminal))
                                        .copied();
                                    if let Some(top) = ui::container_terminal(
                                        frame,
                                        ui::terminal_body(at),
                                        terminal,
                                        screens.screen_at(nui.attached, tab.terminal),
                                        focused && tab.insert,
                                        scroll,
                                        &base,
                                    ) {
                                        outer.tab_tops.insert((base_session, tab.terminal), top);
                                    }
                                }
                            }
                            let content = rows[Row::Content as usize];
                            let focused = active && !searching && row == Row::Content;
                            if content.height < 3 || panel.surface == Surface::Empty {
                                ui::container_content_label(
                                    frame,
                                    content,
                                    panel.surface,
                                    focused,
                                    &d.theme,
                                );
                            } else {
                                match panel.surface {
                                    Surface::Navigation => ui::navigation_in(
                                        frame,
                                        &nui,
                                        &screens,
                                        (&decoration, &mut badges),
                                        content,
                                        (&c.shelf, c.nav_tabs.summary()),
                                        focused,
                                    ),
                                    Surface::Visits => ui::visits(
                                        frame,
                                        content,
                                        &nui,
                                        &screens,
                                        &c.visits,
                                        (d, &mut badges),
                                        focused,
                                    ),
                                    Surface::LsAll => ui::ls_all(
                                        frame,
                                        content,
                                        &nui,
                                        &screens,
                                        &c.list,
                                        (d, &mut badges),
                                        focused,
                                    ),
                                    Surface::Notifications => {
                                        outer.notices.draw(frame, content, d, focused)
                                    }
                                    Surface::Empty => {}
                                }
                            }
                            ui::container_joints(frame.buffer_mut(), area, panel);
                            if matches!(&hover, Some(Grip::Panel(name, _)) if name == &panel.name)
                                && let Some(line) = panel.chrome(area).line
                            {
                                ui::highlight_grip(frame.buffer_mut(), line, &base.theme);
                            }
                            if active
                                && !searching
                                && let Some(scope) = row.scope(pane)
                                && let Some(p) = c
                                    .tab_prompt
                                    .as_ref()
                                    .filter(|p| p.target.matches(base_session, &panel.name, scope))
                                && let Some((_, tab)) = p.target.resolve(&nui)
                            {
                                ui::container_prompt(frame, area, p, &tab.name, &base.theme);
                            }
                        }
                    }
                    if c.visual.is_none()
                        && let Some(toast) = outer.notices.current()
                    {
                        let screen = frame.area();
                        let mut area = toast.area(screen);
                        while let Some(y) = badges.bottom_in(area) {
                            area = toast.area(Rect {
                                y,
                                height: screen.bottom() - y,
                                ..screen
                            });
                        }
                        if !area.is_empty() {
                            outer.toast_area = Some(area);
                            toast.draw(frame, area);
                        }
                    }
                    if let Some(popup) = &c.pane_search {
                        badges.hits.clear();
                        ui::pane_search(
                            frame,
                            &nui,
                            &screens,
                            popup,
                            &outer.search_results,
                            (&base, &mut badges),
                        );
                    }
                    if let Some(help) = &outer.help {
                        badges.hits.clear();
                        help.draw(frame, if nav_keys { &decoration } else { &base });
                    }
                    if let Some(prompt) = &outer.pane_prompt {
                        badges.hits.clear();
                        prompt.draw(frame, &nui, &base.theme);
                    }
                    if c.visual.is_none()
                        && let Some((id, _)) = &outer.pi_tip
                        && let Some(area) = ui::pi_session_tip(frame, id, &base.theme)
                    {
                        badges.cover(area);
                        outer.pi_tip_area = Some(area);
                    }
                    if reports && outer.rex {
                        badges.hover(frame.buffer_mut(), outer.pointer, &base.theme);
                    }
                });
                outer.pi_badges = badges.hits;
                let has_frames = outer.panes.iter().any(|(frame, _)| frame.title.is_some());
                let motion = (main_hover
                    && (!panels.is_empty() || !scene.grips.is_empty() || (reports && has_frames)))
                    || ((hovering || outer.rex) && reports && !outer.pi_badges.is_empty());
                let link = motion
                    && outer.pointer.is_some_and(|p| {
                        outer.badge_at(p).is_some()
                            || (main_hover
                                && outer.frame_at(p).is_some()
                                && !panels.iter().any(|(_, area)| area.contains(p)))
                    });
                outer.mouse_cursor(
                    if link {
                        Some(MouseCursor::Link)
                    } else {
                        hover.as_ref().map(|g| MouseCursor::Resize(g.axis()))
                    },
                    switched.is_some(),
                );
                outer.mouse_reports(
                    if motion {
                        MouseReports::Motion
                    } else if reports {
                        MouseReports::Drag
                    } else {
                        MouseReports::Off
                    },
                    switched.is_some(),
                );
                drawn
            };
            let notice = plugin_error.or_else(|| plugins.take_notices().pop());
            if let Some(notice) = notice {
                self.notice(client, notice);
            }
            if let Err(error) = result {
                eprintln!("client {client}: render: {error}");
                self.disconnect(client);
                continue;
            }
            let title = self.title(&nui);
            let outer = self.outer.entry(client).or_default();
            let mut bytes = std::mem::take(&mut outer.bytes);
            if let Some(title) = title.filter(|title| outer.title.as_ref() != Some(title)) {
                bytes.extend(format!("\x1b]2;{title}\x07").into_bytes());
                outer.title = Some(title);
            }
            bytes.extend(render.take());
            if let Some(peer) = self.peers.get_mut(&client) {
                peer.render = Some(render);
            }
            if let Some(alternate) = switched {
                self.reply(client, Response::Screen(alternate));
            }
            if !bytes.is_empty() {
                self.reply(client, Response::Frame(bytes));
            }
        }
        // the rest of a long history goes with the next drawing
        self.dirty |= waiting;
        self.persist();
    }

    fn draw_editor(&mut self, client: u64, id: u64, mut render: Render) {
        let result = (|| {
            let switched = !render.alternate();
            if switched {
                render.switch(true)?;
            }
            let area = render.cells().area;
            self.shells.resize(id, area.height, area.width);
            let search = self
                .catalog
                .client(client)
                .and_then(|c| c.pane_search.as_ref())
                .map(|p| {
                    (
                        p,
                        self.projection(Some(client)),
                        self.decoration(client, None)
                            .map(|(_, d)| d)
                            .unwrap_or_default(),
                    )
                });
            let mark = self.outer[&client].editor.as_ref().and_then(|e| e.scroll);
            let mut badges = ui::PaneBadges::new(&self.catalog.activities, &self.git);
            let mut tip = None;
            render
                .draw(|frame| {
                    if let Some(screen) = self.shells.screen(id) {
                        ui::panel_terminal(frame, frame.area(), screen, search.is_none(), mark);
                    }
                    if let Some((popup, nui, decoration)) = &search {
                        let screens = SessionScreens {
                            order: &self.catalog.sessions,
                            owners: &self.owners,
                        };
                        ui::pane_search(
                            frame,
                            nui,
                            &screens,
                            popup,
                            &self.outer[&client].search_results,
                            (decoration, &mut badges),
                        );
                        if let Some((id, _)) = &self.outer[&client].pi_tip
                            && let Some(area) = ui::pi_session_tip(frame, id, &decoration.theme)
                        {
                            badges.cover(area);
                            tip = Some(area);
                        }
                        let outer = &self.outer[&client];
                        if outer.rex {
                            badges.hover(frame.buffer_mut(), outer.pointer, &decoration.theme);
                        }
                    }
                })
                .map_err(|error| error.to_string())?;
            let outer = self.outer.entry(client).or_default();
            outer.pi_badges = badges.hits;
            outer.pi_tip_area = tip;
            outer.toast_area = None;
            outer.panes.clear();
            let motion = (!outer.unfocused || outer.rex) && !outer.pi_badges.is_empty();
            let link = motion && outer.pointer.is_some_and(|p| outer.badge_at(p).is_some());
            outer.mouse_cursor(link.then_some(MouseCursor::Link), switched);
            outer.mouse_reports(
                if motion {
                    MouseReports::Motion
                } else {
                    MouseReports::Wheel
                },
                switched,
            );
            let mut bytes = std::mem::take(&mut outer.bytes);
            bytes.extend(render.take());
            if let Some(peer) = self.peers.get_mut(&client) {
                peer.render = Some(render);
            }
            if switched {
                self.reply(client, Response::Screen(true));
            }
            if !bytes.is_empty() {
                self.reply(client, Response::Frame(bytes));
            }
            Ok::<_, String>(())
        })();
        if let Err(error) = result {
            eprintln!("client {client}: render editor: {error}");
            self.disconnect(client);
        }
    }

    /// Keep the terminal around an instance as the terminal it watches would
    /// be there: on the screen it shows, with what its main screen scrolled
    /// away in the history, so the scrolling and search of the terminal
    /// around reach it. Returns the screen switched to, and whether more of
    /// the history waits.
    fn watch(
        client: &Client,
        nui: &Nui,
        screens: &impl Screens,
        outer: &mut Outer,
        render: &mut Render,
    ) -> Result<(Option<bool>, bool), String> {
        // Forwarding history physically scrolls the outer terminal. Don't do
        // that (or switch screens) while the viewer is selecting text.
        if client.visual.is_some() {
            return Ok((None, false));
        }
        let at = nui.location();
        let watched = at.and_then(|at| Some((at.session, nui.pane(at)?.terminal)));
        let parser = watched
            .and_then(|(session, terminal)| screens.screen_at(session, terminal))
            .map(|screen| lock(screen));
        let alternate = parser
            .as_ref()
            .is_some_and(|parser| parser.screen().alternate_screen());
        let switched = (render.alternate() != alternate).then_some(alternate);
        if switched.is_some() {
            render.switch(alternate)?;
        }
        // the alternate screen keeps no history: the rest waits for the main one
        let (Some(parser), Some(watched), false) = (parser, watched, alternate) else {
            return Ok((switched, false));
        };
        let history = &parser.callbacks().history;
        if client.direct.is_none()
            && let Some(place) = at.and_then(|at| Place::at(nui, Level::Pane, at))
            && outer
                .scrolls
                .get(&place)
                .is_some_and(|m| history.has_mark(*m))
        {
            return Ok((switched, false));
        }
        let watched = (nui.sessions[watched.0].id, watched.1);
        let seen = &mut outer.seen;
        let (cleared, after, rows) = history.since(seen.get(&watched).copied());
        if cleared {
            render.forget();
        }
        let count = after + render.push(rows) as u64;
        seen.insert(watched, history.mark(count));
        Ok((switched, count < history.count()))
    }

    /// The title for the terminal around an instance: the one the program of
    /// its focused pane set, or the name of the pane. None in navigation.
    fn title(&self, nui: &Nui) -> Option<String> {
        let at = nui.location().filter(|_| nui.navigation.is_none())?;
        let id = nui.pane(at)?.terminal;
        let set = self
            .catalog
            .sessions
            .get(at.session)
            .and_then(|session| self.owners.get(session)?.runtime.screen(id))
            .and_then(|screen| lock(screen).callbacks().title.clone());
        let title = set.unwrap_or_else(|| nui.label(Level::Pane, at));
        Some(
            title
                .chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect(),
        )
    }

    pub fn list(&self) -> String {
        describe(&self.projection(None).sessions, &self.catalog.clients)
    }

    pub fn take_relaunch(&mut self) -> Option<(Peer, ipc::Relaunch)> {
        let (viewer, relaunch) = self.relaunch.take()?;
        Some((self.peers.remove(&viewer)?, relaunch))
    }

    pub fn shutdown(&mut self) {
        self.shells.shutdown();
        for owner in self.owners.values_mut() {
            owner.shutdown();
        }
        self.catalog.clients.clear();
        self.persist();
        for peer in self.peers.values_mut() {
            peer.finish(Response::Closed);
        }
    }
}

fn hover_grip(outer: &Outer, panels: &[(&Panel, Rect)], splits: &[layout::Grip]) -> Option<Grip> {
    if let Some(resize) = &outer.resize {
        return Some(resize.grip.clone());
    }
    let p = outer.pointer?;
    if let Some((panel, at)) = panels.iter().rev().find(|(_, at)| at.contains(p)) {
        return panel
            .grip(*at, p)
            .then(|| Grip::Panel(panel.name.clone(), panel.resize_axis()));
    }
    splits
        .iter()
        .rev()
        .find(|g| g.line.contains(p))
        .copied()
        .map(Grip::Split)
}

pub fn describe(sessions: &[Session], clients: &[Client]) -> String {
    sessions.iter().map(|session| {
        let windows = session.windows().count();
        let panes: usize = session.windows().map(|window| window.panes.len()).sum();
        let connected = clients.iter().filter(|client| client.session == session.id).count();
        format!("{}  id: {}  workspaces: {}  windows: {windows}  panes: {panes}  terminals: {}  clients: {connected}\n", session.name, session.id, session.workspaces.len(), session.terminals.len())
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn drag_starts_on_the_drawn_row_even_when_a_wheel_event_is_waiting_to_draw() {
        use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        use std::{io::Read, os::unix::net::UnixStream};

        let dir = std::env::temp_dir().join(format!("nui-drawn-mark-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config");
        let (events, _queue) = mpsc::channel();
        let mut store = Store::new(dir.join("global.kdl"));
        assert!(store.lock().unwrap());
        let mut app = App::open(
            store,
            config.clone(),
            events.clone(),
            "/bin/cat".into(),
            None,
        )
        .unwrap();
        let (peer, mut viewer) = UnixStream::pair().unwrap();
        let reader = std::thread::spawn(move || {
            let _ = std::io::copy(&mut viewer.by_ref(), &mut std::io::sink());
        });
        app.accept(1, Peer::spawn(1, peer, events).unwrap());
        app.request(
            1,
            Request::Attach {
                version: ipc::VERSION,
                release: ipc::RELEASE.into(),
                session: None,
                profile: None,
                config,
                cwd: None,
                size: (8, 40),
                tty: None,
                rex: false,
            },
        )
        .unwrap();
        let output = (1..=24)
            .map(|i| format!("row-{i:02}"))
            .collect::<Vec<_>>()
            .join("\r\n");
        let owner = &app.owners[&app.catalog.client(1).unwrap().session];
        lock(
            owner
                .runtime
                .screen(owner.state.active_terminal().unwrap())
                .unwrap(),
        )
        .process(output.as_bytes());
        app.outer.get_mut(&1).unwrap().welcome.clear();
        app.draw();
        let cells = app.peers[&1].render.as_ref().unwrap().cells();
        let text: String = (0..6).map(|x| cells[(x, 1)].symbol()).collect();
        assert_eq!(text, "row-18");
        let mouse = |kind, column| MouseEvent {
            kind,
            column,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        app.mouse(1, mouse(MouseEventKind::ScrollUp, 3)).unwrap();
        assert!(!app.outer[&1].scrolls.is_empty());
        // Both pointer events arrive before the next draw can show the scroll.
        app.mouse(1, mouse(MouseEventKind::Down(MouseButton::Left), 0))
            .unwrap();
        app.mouse(1, mouse(MouseEventKind::Up(MouseButton::Left), 5))
            .unwrap();
        assert!(
            app.outer[&1]
                .bytes
                .ends_with(&crate::visual::clipboard(&text))
        );
        app.shutdown();
        drop(app);
        reader.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_legacy_import_respects_its_lock_and_leaves_the_original_untouched() {
        let dir =
            std::env::temp_dir().join(format!("nui-default-migration-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("state.kdl");
        let global = dir.join("global-state.kdl");
        // the shape of the old application: workspaces were windows of tabs
        let original = "toggle ctrl-a\nplugin missing.lua\nsession work { terminal 1 command=\"/bin/sh\"; window { tab { pane terminal=1 } } }";
        fs::write(&legacy, original).unwrap();
        let mut old = Store::new(legacy.clone());
        assert!(old.lock().unwrap());
        let open = || {
            let mut store = Store::new(global.clone());
            assert!(store.lock().unwrap());
            let (events, _) = mpsc::channel();
            App::open(
                store,
                dir.join("config"),
                events,
                "/bin/sh".into(),
                Some(&legacy),
            )
        };
        assert!(open().err().unwrap().contains("old application"));
        assert!(!global.exists());
        drop(old);
        let mut app = open().unwrap();
        assert_eq!(app.catalog.sessions, [1]);
        assert_eq!(app.projection(None).sessions[0].name, "work");
        assert!(app.catalog.clients.is_empty());
        app.shutdown();
        drop(app);
        assert_eq!(fs::read_to_string(&legacy).unwrap(), original);
        let session = fs::read_to_string(crate::global::session_path(&global, 1)).unwrap();
        assert!(
            !session.contains("toggle") && !session.contains("plugin") && !session.contains("pid=")
        );
        assert!(
            session.contains("workspace {") && !session.contains("tab"),
            "{session}"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
