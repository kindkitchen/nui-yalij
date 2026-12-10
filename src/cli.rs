//! Explicit CLI lifecycle and a command-completion REPL. Picking/confirming
//! commands never starts a daemon or writes a file until the final approval.

use std::{
    env, fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use ratatui::{
    crossterm::event::{self, Event, KeyCode, KeyEventKind},
    style::Style,
    text::Line,
    widgets::{Block, List, ListItem, ListState},
};

use crate::{
    app, client, config,
    global::{self, Catalog},
    ipc::Request,
    lifecycle, session,
    state::Session,
};

pub const USAGE: &str = "\
nui-yalij: shared sessions, independent decorations

usage: nui-yalij [--state <global.kdl>] [--config <dir>] [--profile <name>]
                 [--repl] [command] [--apply]

commands:
  attach [<session>]  connect; create a missing session (the default command)
                     inside a pane, switch the instance that last typed there
  call <command>     inside a pane, what a command of decoration runs, for the
                     instance that last typed there: t opens navigation
  list               list sessions and connected instances, without starting them
  reload             reload global/profile decoration and plugin files
  config [path|show|init|check] inspect, create (--apply) or validate configuration
  skill              print the bundled agent skill (Markdown) without writing files
  pi-extension       print the bundled Pi and Noopi notification extension
  kill [--apply]     observe, or stop this catalog's servers and all its clients
  server             host the session servers in the foreground
  install [<version>] [--apply] install the latest/requested crate with Cargo
  update [<version>] [--apply] [--relaunch]
                     replace the managed binary; stop old servers after install
                     --relaunch: run inside a pane, restart only this catalog
                     and reopen the initiating viewer; pane programs stop
  uninstall [--apply] wipe the managed binary and app data; remove is an alias
  help               show this help
  --version          show the executable version

--repl completes a command interactively (arrows or j/k, enter, esc), then
asks Apply? (N/y). Nothing executes before y, even with --apply.

State: $XDG_STATE_HOME/nui-yalij/global-state.kdl (~/.local/state/...).
Decoration: $XDG_CONFIG_HOME/nui-yalij (~/.config/...). Profiles are per
instance; active windows/panes are shared state. ctrl-alt-super-space, double
or held esc, or t inside a pane opens navigation. / searches panes.
q disconnects only this instance; Q stops this catalog's servers.
config defaults to path; --profile selects its profile file.
init never overwrites; check validates global/profiles.
";

const COMMANDS: [&str; 15] = [
    "attach",
    "call",
    "list",
    "reload",
    "config",
    "skill",
    "pi-extension",
    "kill",
    "server",
    "install",
    "update",
    "uninstall",
    "remove",
    "help",
    "version",
];

pub struct Options {
    pub state: PathBuf,
    pub config: PathBuf,
    pub profile: Option<String>,
    pub words: Vec<String>,
    pub repl: bool,
    pub apply: bool,
    pub relaunch: bool,
}

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn default_path() -> PathBuf {
    if let Some(path) = env::var_os("NUI_YALIJ_STATE") {
        return path.into();
    }
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"))
        .join("nui-yalij/global-state.kdl")
}

fn default_config() -> PathBuf {
    if let Some(path) = env::var_os("NUI_YALIJ_CONFIG") {
        return path.into();
    }
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("nui-yalij")
}

/// Resolve aliases even when the last directories/file do not exist yet. The
/// same file must always select the same socket and lock.
pub fn absolute(path: &Path) -> Result<PathBuf, String> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            part => normalized.push(part.as_os_str()),
        }
    }
    let mut ancestor = normalized.clone();
    let mut tail = Vec::new();
    while !ancestor.exists() {
        tail.push(
            ancestor
                .file_name()
                .ok_or("path has no existing ancestor")?
                .to_os_string(),
        );
        if !ancestor.pop() {
            return Err("path has no existing ancestor".into());
        }
    }
    let mut resolved = ancestor.canonicalize().map_err(|error| error.to_string())?;
    for part in tail.iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

impl Options {
    pub fn parse(args: Vec<String>) -> Result<Options, String> {
        let mut options = Options {
            state: default_path(),
            config: default_config(),
            profile: None,
            words: Vec::new(),
            repl: false,
            apply: false,
            relaunch: false,
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(flag, value)| {
                    (flag, Some(value.to_string()))
                });
            match flag {
                "--state" | "--config" | "--profile" => {
                    let value = inline
                        .or_else(|| args.next())
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| format!("{flag} needs a value"))?;
                    match flag {
                        "--state" => options.state = value.into(),
                        "--config" => options.config = value.into(),
                        _ => options.profile = Some(value),
                    }
                }
                "--repl" if inline.is_none() => options.repl = true,
                "--apply" if inline.is_none() => options.apply = true,
                "--relaunch" if inline.is_none() => options.relaunch = true,
                "-V" | "--version" => {
                    options.words = vec!["version".into()];
                    return Ok(options);
                }
                "-h" | "--help" => {
                    options.words = vec!["help".into()];
                    return Ok(options);
                }
                _ if arg.starts_with('-') => return Err(format!("unknown option {arg}")),
                _ => options.words.push(arg),
            }
        }
        if matches!(
            options.words.first().map(String::as_str),
            Some("install" | "update" | "uninstall" | "remove")
        ) {
            options.state = lifecycle::path(&options.state)?;
            options.config = lifecycle::path(&options.config)?;
        } else {
            options.state = absolute(&options.state)?;
            options.config = absolute(&options.config)?;
        }
        if options
            .profile
            .as_ref()
            .is_some_and(|name| !crate::decoration::valid_profile(name))
        {
            return Err("invalid profile name".into());
        }
        options.validate()?;
        Ok(options)
    }

    fn validate(&self) -> Result<(), String> {
        let command = self.words.first().map(String::as_str);
        if self.relaunch && command != Some("update") && !(self.repl && command.is_none()) {
            return Err("--relaunch is only for update".into());
        }
        let Some(command) = command else {
            return Ok(());
        };
        if !COMMANDS.contains(&command) {
            return Err(format!("unknown command {command}; use help"));
        }
        let (minimum, maximum) = match command {
            "attach" | "install" | "update" | "config" => (1, 2),
            "call" => (2, 2),
            _ => (1, 1),
        };
        if self.words.len() > maximum {
            return Err(format!("unexpected argument(s) for {command}"));
        }
        if self.words.len() < minimum {
            return Err(format!("{command} needs an argument"));
        }
        if command == "config"
            && let Some(action) = self.words.get(1)
            && !config::ACTIONS.contains(&action.as_str())
        {
            return Err(format!(
                "unknown config action {action}; use path, show, init or check"
            ));
        }
        Ok(())
    }

    pub fn legacy(&self) -> Option<PathBuf> {
        (self
            .state
            .file_name()
            .is_some_and(|name| name == "global-state.kdl"))
        .then(|| self.state.with_file_name("state.kdl"))
    }
}

pub fn sessions(options: &Options) -> Result<Vec<Session>, String> {
    let path = if options.state.exists() {
        options.state.clone()
    } else if let Some(legacy) = options.legacy().filter(|path| path.exists()) {
        legacy
    } else {
        return Ok(Vec::new());
    };
    let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let doc: kdl::KdlDocument = text.parse().map_err(|error| format!("state: {error}"))?;
    if doc
        .nodes()
        .iter()
        .any(|node| node.name().value() == "catalog")
    {
        let catalog = Catalog::decode(&text)?;
        catalog
            .sessions
            .iter()
            .map(|id| {
                let path = global::session_path(&options.state, *id);
                let text = fs::read_to_string(&path)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                session::decode(&text, *id)
            })
            .collect()
    } else {
        Ok(crate::kdl::decode(&text)?.sessions)
    }
}

/// The session and terminal of the pane this runs in, when inside this catalog.
pub(crate) fn inside(options: &Options) -> Result<Option<(u64, u64)>, String> {
    let inside = env::var_os("NUI_YALIJ_STATE").and_then(|path| absolute(Path::new(&path)).ok())
        == Some(options.state.clone());
    if !inside {
        return Ok(None);
    }
    let id = |name, what| {
        env::var(name)
            .ok()
            .and_then(|id| id.parse().ok())
            .ok_or(format!("missing inside-{what} identity"))
    };
    Ok(Some((
        id("NUI_YALIJ_SESSION", "session")?,
        id("NUI_YALIJ_TERMINAL", "terminal")?,
    )))
}

pub fn run(mut options: Options) -> Result<(), String> {
    if options.repl && !complete(&mut options)? {
        return Ok(());
    }
    let command = options
        .words
        .first()
        .map(String::as_str)
        .unwrap_or("attach");
    match command {
        "help" => print!("{USAGE}"),
        "version" => println!("nui-yalij {}", env!("CARGO_PKG_VERSION")),
        "pi-extension" => print!("{}", crate::agent::EXTENSION),
        "skill" => print!("{}", include_str!("../skills/nui-yalij/SKILL.md")),
        "config" => {
            return config::run(
                options.words.get(1).map_or("path", String::as_str),
                &options,
            );
        }
        "install" | "update" | "uninstall" | "remove" => return lifecycle::run(command, &options),
        "server" => {
            return crate::server::serve(
                options.state.clone(),
                options.config.clone(),
                options.legacy(),
            );
        }
        "attach" => {
            let target = options.words.get(1).cloned();
            if let Some((from_session, terminal)) = inside(&options)? {
                let stream = client::connect(&options.state).map_err(|error| error.to_string())?;
                let result = client::control(
                    stream,
                    Request::Switch {
                        session: target,
                        from_session,
                        terminal,
                        cwd: env::current_dir().ok().map(|dir| dir.display().to_string()),
                    },
                )?;
                println!("{result}");
            } else {
                if !std::io::IsTerminal::is_terminal(&io::stdin()) {
                    return Err("attach needs a terminal".into());
                }
                return client::attach(client::start(&options)?, &options, target);
            }
        }
        "call" => {
            let (from_session, terminal) =
                inside(&options)?.ok_or("call runs inside a pane of this catalog")?;
            let stream = client::connect(&options.state).map_err(|error| error.to_string())?;
            let request = Request::Call {
                name: options.words[1].clone(),
                from_session,
                terminal,
            };
            let result = client::control(stream, request)?;
            if !result.is_empty() {
                println!("{result}");
            }
        }
        "list" => match client::connect(&options.state) {
            Ok(stream) => print!("{}", client::control(stream, Request::List)?),
            Err(_) => print!("{}", app::describe(&sessions(&options)?, &[])),
        },
        "reload" => {
            let stream =
                client::connect(&options.state).map_err(|_| "no server to reload".to_string())?;
            println!("{}", client::control(stream, Request::Reload)?);
        }
        "kill" => match client::connect(&options.state) {
            Ok(stream) => println!(
                "{}",
                client::control(
                    stream,
                    Request::Kill {
                        apply: options.apply
                    }
                )?
            ),
            Err(_) => println!("no server running for {}", options.state.display()),
        },
        _ => unreachable!(),
    }
    Ok(())
}

fn complete(options: &mut Options) -> Result<bool, String> {
    if !std::io::IsTerminal::is_terminal(&io::stdin()) {
        return Err("--repl needs a terminal".into());
    }
    loop {
        if options.words.is_empty() {
            // call runs inside a pane, not from here
            let commands: Vec<String> = COMMANDS
                .into_iter()
                .filter(|command| *command != "call")
                .map(str::to_string)
                .collect();
            let Some(index) = choose("Command", &commands)? else {
                return Ok(false);
            };
            options.words.push(commands[index].clone());
        }
        if options.words == ["config"] {
            let actions: Vec<String> = config::ACTIONS
                .iter()
                .map(|action| action.to_string())
                .collect();
            let Some(index) = choose("Config action", &actions)? else {
                options.words.clear();
                continue;
            };
            options.words.push(actions[index].clone());
        }
        if options.words == ["attach"] {
            let mut names: Vec<String> = sessions(options)?
                .into_iter()
                .map(|session| session.name)
                .collect();
            names.push("+ new session".into());
            let Some(index) = choose("Session", &names)? else {
                options.words.clear();
                continue;
            };
            let name = if index + 1 == names.len() {
                prompt("Session name: ")?
            } else {
                names[index].clone()
            };
            if name.is_empty() {
                continue;
            }
            options.words.push(name);
        }
        break;
    }
    options.validate()?;
    println!(
        "nui-yalij --state {:?} --config {:?}{} {}{}{}",
        options.state,
        options.config,
        options
            .profile
            .as_ref()
            .map(|name| format!(" --profile {name:?}"))
            .unwrap_or_default(),
        options
            .words
            .iter()
            .map(|word| format!("{word:?}"))
            .collect::<Vec<_>>()
            .join(" "),
        if matches!(
            options.words[0].as_str(),
            "kill" | "install" | "update" | "uninstall" | "remove"
        ) {
            " --apply"
        } else {
            ""
        },
        if options.relaunch { " --relaunch" } else { "" }
    );
    if options.relaunch {
        println!("Restarts this catalog after install; its running pane programs stop.");
    } else if options.words[0] == "kill" {
        println!("Stops every session server and connected instance in this catalog.");
    } else if matches!(options.words[0].as_str(), "uninstall" | "remove") {
        println!("Permanently wipes the managed executable, configuration, sessions and app data.");
    }
    let answer = prompt("Apply? (N/y) ")?;
    if answer != "y" {
        println!("Cancelled.");
        return Ok(false);
    }
    options.apply = true;
    Ok(true)
}

fn prompt(label: &str) -> Result<String, String> {
    print!("{label}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .map_err(|error| error.to_string())?;
    Ok(input.trim().to_string())
}

fn choose(title: &str, choices: &[String]) -> Result<Option<usize>, String> {
    let mut terminal = ratatui::try_init().map_err(|error| error.to_string())?;
    let result = (|| {
        let mut selected = 0;
        loop {
            terminal
                .draw(|frame| {
                    let items: Vec<ListItem> = choices
                        .iter()
                        .map(|choice| ListItem::new(Line::raw(choice)))
                        .collect();
                    let list = List::new(items)
                        .block(Block::bordered().title(format!(
                            "{title} · j/k ↑/↓ · enter choose · esc back/cancel"
                        )))
                        .highlight_style(Style::new().reversed())
                        .highlight_symbol("› ");
                    frame.render_stateful_widget(
                        list,
                        frame.area(),
                        &mut ListState::default().with_selected(Some(selected)),
                    );
                })
                .map_err(|error| error.to_string())?;
            if let Event::Key(key) = event::read().map_err(|error| error.to_string())? {
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => selected = (selected + 1) % choices.len(),
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = (selected + choices.len() - 1) % choices.len()
                    }
                    KeyCode::Enter => return Ok(Some(selected)),
                    KeyCode::Esc => return Ok(None),
                    _ => {}
                }
            }
        }
    })();
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(words: &[&str]) -> Result<Options, String> {
        Options::parse(words.iter().map(|word| word.to_string()).collect())
    }
    #[test]
    fn options_are_explicit() {
        assert!(parse(&["--state"]).is_err());
        assert!(parse(&["--wat"]).is_err());
        assert!(parse(&["list", "extra"]).is_err());
        assert!(parse(&["call"]).is_err());
        assert!(parse(&["call", "t", "extra"]).is_err());
        assert!(parse(&["call", "t"]).is_ok());
        assert!(parse(&["config"]).is_ok());
        assert!(parse(&["config", "init", "--apply"]).is_ok());
        assert!(parse(&["config", "bogus"]).is_err());
        assert!(parse(&["config", "show", "extra"]).is_err());
        assert!(parse(&["skill"]).is_ok());
        assert!(parse(&["skill", "extra"]).is_err());
        assert!(parse(&["--profile", "../escape"]).is_err());
        assert!(parse(&["--relaunch"]).is_err());
        assert!(parse(&["install", "--relaunch"]).is_err());
        let update = parse(&["update", "0.13.2", "--apply", "--relaunch"]).unwrap();
        assert!(update.relaunch && update.apply);
        let options = parse(&["kill", "--repl", "--apply", "--profile=work"]).unwrap();
        assert!(options.repl && options.apply);
        assert_eq!(options.profile.as_deref(), Some("work"));
    }
}
