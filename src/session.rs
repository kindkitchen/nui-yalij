//! One serialized owner per session: its KDL state, PTYs and automatic hooks.
//! Owners share a coordinator process/transport, not state or PTY runtimes.

use std::{
    collections::BTreeSet, fs, os::unix::fs::PermissionsExt, path::Path, sync::mpsc::Sender,
};

use crate::{
    activity::Activities,
    agent,
    app::Event,
    config::{File, Mode, Plan, Stamp},
    decoration::{Layer, Library},
    global, kdl,
    plugin::Plugins,
    runtime::Runtime,
    state::{Fact, Nui, Session, Status},
    store::{Store, mkdir},
};

pub struct SessionServer {
    pub state: Session,
    pub runtime: Runtime,
    pub layer: Layer,
    pub removed: bool,
    pub notice: Option<String>,
    pub store: Store,
    decoration: File,
    config_stamp: Stamp,
    hooks: Plugins,
    /// A registered capability belongs to a foreground process group, not to the shell forever.
    agents: std::collections::HashMap<u64, i32>,
}

pub fn decode(text: &str, id: u64) -> Result<Session, String> {
    let mut nui = kdl::decode(text)?;
    nui.normalize()?;
    if nui.sessions.len() != 1 || nui.sessions[0].id != id {
        return Err(format!("expected exactly session id {id}"));
    }
    Ok(nui.sessions.remove(0))
}

impl SessionServer {
    pub fn open(
        global: &Path,
        id: u64,
        initial: Option<Session>,
        events: Sender<Event>,
        shell: &str,
        library: &Library,
        activities: &Activities,
    ) -> Result<Self, String> {
        let mut store = Store::new(global::session_path(global, id));
        if !store.lock()? {
            return Err(format!("session {id} already has a server owner"));
        }
        let state = match store.load()? {
            Some(text) => decode(&text, id)?,
            None => initial
                .ok_or_else(|| format!("session {id}: {} is missing", store.path().display()))?,
        };
        let decoration = File::other(store.dir().join("decoration.kdl"));
        let config_stamp = decoration.stamp(true)?;
        let plan = decoration.plan(Mode::SessionStart, |layer| {
            library.validate_session(layer, &state, shell)
        })?;
        plan.accept()?;
        let mut runtime = Runtime::new(events, (24, 80));
        runtime.owner = id;
        runtime.global = Some(global.to_path_buf());
        runtime.config = Some(library.root.clone());
        runtime.bin = Some(store.dir().join("bin"));
        let mut server = Self {
            state: state.clone(),
            runtime,
            layer: plan.layer,
            removed: false,
            notice: plan.warning,
            store,
            decoration,
            config_stamp,
            hooks: Plugins::new(shell.into()),
            agents: Default::default(),
        };
        server.write_commands(library, activities);
        server.commit(state, library)?;
        Ok(server)
    }

    /// Put decoration commands and Pi launchers on the session's PATH.
    pub fn write_commands(&mut self, library: &Library, activities: &Activities) {
        let dir = self.store.dir().join("bin");
        if let Err(error) = commands(
            &dir,
            &library.commands(&self.layer),
            &activities.pi_launchers(),
        ) {
            self.notice = Some(format!("commands: {error}"));
        }
    }

    /// Called only by the coordinator's event loop. No client writes state files.
    pub fn commit(&mut self, next: Session, library: &Library) -> Result<(), String> {
        let id = self.state.id;
        if next.id != id {
            return Err("a session's identity cannot change".into());
        }
        let mut nui = Nui {
            sessions: vec![next],
            ..Nui::default()
        };
        for _ in 0..4 {
            nui.normalize()?;
            self.hooks.sync(&library.hooks(&self.layer))?;
            let hooked = self
                .hooks
                .update(nui.clone())
                .and_then(|mut hooked| hooked.normalize().map(|()| hooked));
            match hooked {
                Ok(next) if next.sessions.is_empty() => {
                    self.removed = true;
                    self.runtime.shutdown();
                    return Ok(());
                }
                Ok(next) if next.sessions.len() == 1 && next.sessions[0].id == id => nui = next,
                Ok(_) => {
                    self.notice = Some("update hooks may only change their own session".into())
                }
                Err(error) => self.notice = Some(error),
            }
            self.notice = self
                .hooks
                .take_notices()
                .pop()
                .or(nui.message.take())
                .or(self.notice.take());
            self.state = nui.sessions[0].clone();
            let facts = self.runtime.reconcile(&nui);
            if facts.is_empty() {
                break;
            }
            for fact in facts {
                nui.apply(fact);
            }
            self.state = nui.sessions[0].clone();
        }
        self.store.save(&kdl::encode_session(&self.state))
    }

    pub fn fact(&mut self, fact: Fact, library: &Library) -> Result<(), String> {
        let mut nui = Nui {
            sessions: vec![self.state.clone()],
            ..Nui::default()
        };
        nui.apply(fact);
        if nui.sessions[0] != self.state {
            self.commit(nui.sessions.remove(0), library)?;
        }
        Ok(())
    }

    pub fn poll_state(&mut self) -> Option<Result<Session, String>> {
        let result = self
            .store
            .poll()?
            .and_then(|text| decode(&text, self.state.id));
        if result.is_err() {
            self.store.reject();
        }
        Some(result)
    }

    pub fn stage_decoration(
        &self,
        mode: Mode,
        library: &Library,
        shell: &str,
    ) -> Result<Plan, String> {
        self.decoration.plan(mode, |layer| {
            library.validate_session(layer, &self.state, shell)
        })
    }

    pub fn use_decoration(&mut self, layer: Layer) -> bool {
        let changed = self.layer != layer;
        self.layer = layer;
        changed
    }

    pub fn poll_decoration(&mut self, library: &Library, shell: &str) -> Result<bool, String> {
        let stamp = self.decoration.stamp(true)?;
        if self.config_stamp == stamp {
            return Ok(false);
        }
        let mode = if stamp.draft != self.config_stamp.draft && stamp.draft.is_some() {
            Mode::Reload
        } else {
            Mode::History
        };
        self.config_stamp = stamp;
        let plan = self.stage_decoration(mode, library, shell)?;
        plan.accept()?;
        Ok(self.use_decoration(plan.layer))
    }

    pub fn agent(
        &mut self,
        id: u64,
        name: Option<String>,
        library: &Library,
    ) -> Result<(), String> {
        self.agents.remove(&id);
        if name.is_some()
            && let Some(pid) = self.runtime.foreground(id)
        {
            self.agents.insert(id, pid);
        }
        self.fact(Fact::Agent(id, name), library)
    }

    pub fn observe(&mut self, library: &Library) -> Result<bool, String> {
        let ids: Vec<u64> = self
            .state
            .terminals
            .iter()
            .filter(|terminal| terminal.status == Status::Running)
            .map(|terminal| terminal.id)
            .collect();
        let mut nui = Nui {
            sessions: vec![self.state.clone()],
            ..Nui::default()
        };
        self.agents
            .retain(|id, pid| self.runtime.foreground(*id) == Some(*pid));
        for id in ids {
            if let Some(seen) = self.runtime.observe(id) {
                if !self.agents.contains_key(&id)
                    && let Some(program) = &seen.program
                {
                    nui.apply(Fact::Agent(
                        id,
                        crate::agent::recognize(program).map(str::to_string),
                    ));
                }
                nui.apply(Fact::Observed(id, seen));
            }
        }
        let changed = nui.sessions[0] != self.state;
        if changed {
            self.commit(nui.sessions.remove(0), library)?;
        }
        Ok(changed)
    }

    pub fn shutdown(&mut self) {
        self.runtime.shutdown();
        for terminal in &mut self.state.terminals {
            terminal.pid = None;
            terminal.agent = None;
        }
        if !self.removed {
            let _ = self.store.save(&kdl::encode_session(&self.state));
        }
    }
}

/// The managed pane commands and agent launchers, only on the pane's path.
fn commands(
    dir: &Path,
    names: &BTreeSet<String>,
    launchers: &BTreeSet<&str>,
) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let quoted = |path: &Path| {
        path.to_str()
            .map(|s| s.replace('\'', r"'\''"))
            .ok_or("program and state paths must be Unicode")
    };
    let program = quoted(&program)?;
    let extension = dir.join(agent::EXTENSION_FILE);
    let ext = quoted(&extension)?;
    mkdir(dir)?;
    let failed = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    for entry in fs::read_dir(dir).map_err(|error| failed(dir, error))? {
        let path = entry.map_err(|error| failed(dir, error))?.path();
        let known = path.file_name().and_then(|name| name.to_str());
        if !known.is_some_and(|name| {
            names.contains(name) || launchers.contains(name) || name == agent::EXTENSION_FILE
        }) {
            fs::remove_file(&path).map_err(|error| failed(&path, error))?;
        }
    }
    write_command(&extension, agent::EXTENSION, 0o600)?;
    for &provider in launchers {
        if names.contains(provider) {
            eprintln!(
                "warning: decoration command {provider} takes precedence over its Pi launcher"
            );
        } else {
            write_command(&dir.join(provider), &agent::launcher(provider, &ext), 0o700)?;
        }
    }
    for name in names {
        let path = dir.join(name);
        // the names are plain: no quote to escape
        let script = format!(
            "#!/bin/sh\n# nui-yalij: a command of decoration, inside the terminals of a session\nexec '{program}' call '{name}'\n"
        );
        write_command(&path, &script, 0o700)?;
    }
    Ok(())
}

fn write_command(path: &Path, script: &str, mode: u32) -> Result<(), String> {
    if fs::read_to_string(path).is_ok_and(|known| known == script) {
        return Ok(());
    }
    fs::write(path, script)
        .and_then(|()| fs::set_permissions(path, fs::Permissions::from_mode(mode)))
        .map_err(|error| format!("{}: {error}", path.display()))
}

impl Drop for SessionServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
