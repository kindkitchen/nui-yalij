//! Local configuration helpers. They never attach or start a coordinator.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use crate::{
    cli::Options,
    decoration::{Layer, Library},
    store::{Store, mkdir, suffixed},
};

pub const ACTIONS: [&str; 4] = ["path", "show", "init", "check"];

/// A valid, editable starting point; omitted settings inherit their defaults.
fn template(global: bool) -> String {
    let mut text = if global {
        "editor \"vi\"\n".to_owned()
    } else {
        String::new()
    };
    text.push_str(
        &r#"// nui-yalij configuration (KDL). Keep only the overrides you need.
// Config is accepted only after validation. For manual edits: nui-yalij reload
// Layers: global -> profile (--profile NAME) -> session decoration.kdl.
$KEYS
native-columns 2 3 4 5 10
// Use selection for drag-to-copy in the plain terminal as well as in a panel.
mouse native
// Milliseconds, 0 disables that gesture. Both OPEN navigation, never toggle it.
gestures double-escape-ms=300 hold-escape-ms=600
commands {
    panel t
}
theme accent=blue active=green muted=darkgray notice=yellow error=red
// Use plain if your terminal's font has no Nerd Font icons.
icons nerd
// plugin "~/path/to/plugin.lua"
"#
        .replace("$KEYS", &crate::decoration::key_block(global)),
    );
    text
}

#[derive(Clone, Copy)]
pub enum Mode {
    /// Import valid old configs, but never let a bad edit lock out startup.
    Start,
    /// Session drafts are live, including edits made while not attached.
    SessionStart,
    /// Explicit validation of drafts, with no writes until every layer passes.
    Reload,
    /// Deleting a numbered file rolls history back, not the editable draft.
    History,
}

#[derive(Clone, Debug)]
pub struct File {
    pub path: PathBuf,
    global: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Stamp {
    directory: Option<SystemTime>,
    pub draft: Option<String>,
}

pub struct Plan {
    pub layer: Layer,
    pub text: String,
    pub warning: Option<String>,
    change: Option<Change>,
}

type Head = Option<(u64, Option<String>)>;

struct Change {
    file: File,
    from_draft: bool,
    expected: Option<Head>,
}

/// The editor never writes into accepted history or into a hand-edited draft.
pub struct Edit {
    pub path: PathBuf,
    pub base: String,
    initial: String,
    head: Head,
    keep: bool,
}

impl Edit {
    pub fn text(&self) -> Result<Option<String>, String> {
        let text = read(&self.path)?.unwrap_or_else(|| self.initial.clone());
        Ok((text != self.initial).then_some(text))
    }

    pub fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for Edit {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Plan {
    pub fn accept(&self) -> Result<(), String> {
        if let Some(change) = &self.change {
            change
                .file
                .append(&self.text, change.from_draft, change.expected.as_ref())?;
        }
        Ok(())
    }
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

impl File {
    pub fn global(root: &Path) -> Self {
        Self {
            path: root.join("decoration.kdl"),
            global: true,
        }
    }

    pub fn other(path: PathBuf) -> Self {
        Self {
            path,
            global: false,
        }
    }

    pub fn history(&self) -> PathBuf {
        suffixed(&self.path, ".history")
    }

    fn base(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    pub fn stamp(&self, drafts: bool) -> Result<Stamp, String> {
        let path = self.history();
        let directory = match fs::metadata(&path).and_then(|meta| meta.modified()) {
            Ok(time) => Some(time),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let draft = if drafts { read(&self.path)? } else { None };
        Ok(Stamp { directory, draft })
    }

    fn revisions(&self) -> Result<Vec<(u64, PathBuf)>, String> {
        let dir = self.history();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("{}: {error}", dir.display())),
        };
        let mut versions = Vec::new();
        for entry in entries {
            let path = entry.map_err(|error| error.to_string())?.path();
            if path.extension().is_some_and(|ext| ext == "kdl")
                && let Some(number) = path.file_stem().and_then(|s| s.to_str())
                && let Ok(number) = number.parse::<u64>()
            {
                versions.push((number, path));
            }
        }
        versions.sort_unstable();
        Ok(versions)
    }

    fn draft(&self) -> Result<Option<String>, String> {
        let draft = read(&self.path)?;
        if draft.is_some() && draft == read(&self.history().join(".seen"))? {
            Ok(None)
        } else {
            Ok(draft)
        }
    }

    fn decode(
        &self,
        text: &str,
        check: &impl Fn(&Layer) -> Result<(), String>,
    ) -> Result<Layer, String> {
        let layer = Layer::checked(text, self.base(), self.global)?;
        check(&layer)?;
        Ok(layer)
    }

    pub fn plan(
        &self,
        mode: Mode,
        check: impl Fn(&Layer) -> Result<(), String>,
    ) -> Result<Plan, String> {
        let mut warning = None;
        let mut problem = |path: &Path, error| {
            let message = format!("{}: {error}", path.display());
            if matches!(mode, Mode::Start | Mode::SessionStart) {
                if warning.is_none() {
                    warning = Some(message);
                }
                Ok(())
            } else {
                Err(message)
            }
        };
        let revisions = self.revisions()?;
        // Once imported, startup uses accepted versions. A draft left behind
        // by another editor must not supersede a newer accepted revision.
        let import = matches!(mode, Mode::Reload | Mode::SessionStart)
            || matches!(mode, Mode::Start)
                && revisions.is_empty()
                && !self.history().join(".seen").exists();
        if import {
            match self.draft() {
                Ok(Some(text)) => match self.decode(&text, &check) {
                    Ok(layer) => return Ok(self.revision(text, layer, true)),
                    Err(error) => problem(&self.path, error)?,
                },
                Ok(None) => {}
                Err(error) => problem(&self.path, error)?,
            }
        }
        for (_, path) in revisions.into_iter().rev() {
            match read(&path).and_then(|text| {
                text.map(|text| Ok((self.decode(&text, &check)?, text)))
                    .transpose()
            }) {
                Ok(Some((layer, text))) => {
                    return Ok(Plan {
                        layer,
                        text,
                        warning,
                        change: None,
                    });
                }
                Ok(None) => continue, // removed while we were reading the history
                Err(error) => problem(&path, error)?,
            }
        }
        let text = if self.global {
            template(true)
        } else {
            String::new()
        };
        let layer = self.decode(&text, &check)?;
        let change = if self.global {
            Some(Change {
                file: self.clone(),
                from_draft: false,
                expected: Some(self.head()?),
            })
        } else {
            None
        };
        Ok(Plan {
            layer,
            text,
            warning,
            change,
        })
    }

    fn revision(&self, text: String, layer: Layer, from_draft: bool) -> Plan {
        Plan {
            layer,
            text,
            warning: None,
            change: Some(Change {
                file: self.clone(),
                from_draft,
                expected: None,
            }),
        }
    }

    fn head(&self) -> Result<Head, String> {
        self.revisions()?
            .last()
            .map(|(number, path)| Ok((*number, read(path)?)))
            .transpose()
    }

    pub fn edit(&self, text: &str, explicit_editor: bool) -> Result<Edit, String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let head = self.head()?;
        let initial = if explicit_editor {
            text.to_owned()
        } else {
            format!("editor \"vi\"\n{text}")
        };
        let dir = self.base().join(".edits");
        mkdir(&dir)?;
        let (path, mut file) = loop {
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("config-{}-{next}.kdl", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => break (path, file),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        };
        let edit = Edit {
            path,
            base: text.to_owned(),
            initial,
            head,
            keep: false,
        };
        file.write_all(edit.initial.as_bytes())
            .map_err(|error| error.to_string())?;
        Ok(edit)
    }

    pub fn edited(&self, edit: &Edit, text: String) -> Result<Plan, String> {
        let layer = self.decode(&text, &|_| Ok(()))?;
        let mut plan = self.revision(text, layer, false);
        plan.change.as_mut().unwrap().expected = Some(edit.head.clone());
        Ok(plan)
    }

    fn append(&self, text: &str, from_draft: bool, expected: Option<&Head>) -> Result<(), String> {
        let history = self.history();
        let mut lock = Store::new(history.join(".record"));
        if !lock.lock()? {
            return Err(format!("{} is busy; try again", history.display()));
        }
        if from_draft && read(&self.path)?.as_deref() != Some(text) {
            return Err(format!("{} changed during validation", self.path.display()));
        }
        let head = self.head()?;
        if expected.is_some_and(|expected| expected != &head)
            && head.as_ref().and_then(|(_, text)| text.as_deref()) != Some(text)
        {
            return Err("config history changed while this version was being edited".into());
        }
        let (last, current) = head.unwrap_or_default();
        if current.as_deref() != Some(text) {
            let next = last
                .checked_add(1)
                .ok_or("config history number overflow")?;
            Store::new(history.join(format!("{next:08}.kdl"))).save(text)?;
        }
        if from_draft {
            // Remember the imported draft even after that revision is removed.
            let mut seen = Store::new(history.join(".seen"));
            seen.load()?;
            seen.save(text)?;
        }
        Ok(())
    }

    fn show(&self) -> Result<String, String> {
        if let Some(text) = self.draft()? {
            return Ok(text);
        }
        for (_, path) in self.revisions()?.into_iter().rev() {
            if let Some(text) = read(&path)? {
                return Ok(text);
            }
        }
        Ok(template(self.global))
    }
}

pub fn profiles(root: &Path) -> Result<BTreeMap<String, File>, String> {
    let dir = root.join("profiles");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    };
    let mut profiles = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        let name = name.to_str().ok_or("non-UTF8 profile name")?;
        if let Some(name) = name
            .strip_suffix(".kdl")
            .or_else(|| name.strip_suffix(".kdl.history"))
        {
            if !crate::decoration::valid_profile(name) {
                return Err(format!("invalid profile name {name}"));
            }
            profiles.insert(name.into(), File::other(dir.join(format!("{name}.kdl"))));
        }
    }
    Ok(profiles)
}

pub fn editor_path(command: &str, base: &Path) -> Result<PathBuf, String> {
    let executable = |path: &Path| {
        fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if command.contains('/') {
        let path = match command.strip_prefix("~/") {
            Some(path) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(path),
            None => base.join(command),
        };
        if executable(&path) {
            return Ok(path);
        }
    } else if let Some(path) = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|path| path.join(command))
        .find(|path| executable(path))
    {
        return Ok(path);
    }
    Err(format!("editor {command} is not executable or not on PATH"))
}

pub fn path(options: &Options) -> PathBuf {
    match &options.profile {
        Some(name) => options.config.join("profiles").join(format!("{name}.kdl")),
        None => options.config.join("decoration.kdl"),
    }
}

pub fn run(action: &str, options: &Options) -> Result<(), String> {
    let path = path(options);
    let global = options.profile.is_none();
    match action {
        "path" => println!("{}", path.display()),
        "show" => print!("{}", File { path, global }.show()?),
        "init" => {
            if fs::symlink_metadata(&path).is_ok() {
                return Err(format!(
                    "{} already exists; edit it instead",
                    path.display()
                ));
            }
            if !options.apply {
                println!(
                    "Create {} with default settings; use --apply to write it.",
                    path.display()
                );
                return Ok(());
            }
            mkdir(path.parent().ok_or("configuration has no parent")?)?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            file.write_all(template(global).as_bytes())
                .map_err(|error| error.to_string())?;
            println!(
                "Created {}. Edit it, then run nui-yalij reload.",
                path.display()
            );
        }
        "check" => {
            Library::prepare(options.config.clone(), Mode::Reload)?
                .library
                .effective(options.profile.as_deref(), &Layer::default())?;
            println!(
                "Configuration is valid (global and profiles; session overrides are checked live)."
            );
        }
        _ => {
            return Err(format!(
                "unknown config action {action}; use path, show, init or check"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn starter_configuration_is_valid_and_matches_defaults() {
        let layer = Layer::decode(&template(true), Path::new(".")).unwrap();
        assert_eq!(layer.keys["panel"], ["ctrl-alt-super-space"]);
        assert_eq!(layer.keys["search"], ["/"]);
        assert_eq!(layer.gestures["double-escape-ms"], 300);
        assert_eq!(layer.gestures["hold-escape-ms"], 600);
    }
}
