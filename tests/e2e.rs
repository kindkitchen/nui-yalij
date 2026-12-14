//! Real PTYs and real sockets, with isolated homes and cleanup even on failure.
use std::{
    fs,
    io::{Read, Write},
    num::NonZeroU16,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use unicode_width::UnicodeWidthStr;

const BIN: &str = env!("CARGO_BIN_EXE_nui-yalij");
// Keyboard reports for the default container shortcuts.
const PANEL_KEY: &str = "\x1b[32;15u";
const INSERT_KEY: &str = "\x1b[105;7u";
const NORMAL_KEY: &str = "\x1b[127;7u";
const NORMAL_RELEASE: &str = "\x1b[127;7:3u";
const PASSTHROUGH_KEY: &str = "\x1b[32;7u";
const CONFIG_KEY: &str = "\x1b[44;7u";
const SEARCH_KEY: &str = "\x1b[47;7u";
const TERMINAL_COPY: &str = "\x1b[118;15u";
const PREVIOUS_ROW: &str = "\x1b[Z";
const DIRECT_NAV: &str = "\x1b[116;7u";
const DIRECT_FILES: &str = "\x1b[102;7u";
const DIRECT_VISITS: &str = "\x1b[98;7u";
const DIRECT_LIST: &str = "\x1b[92;7u";
const LEFT_KEY: &str = "\x1b[104;7u";
const BOTTOM_KEY: &str = "\x1b[106;7u";
const TOP_KEY: &str = "\x1b[107;7u";
const RIGHT_KEY: &str = "\x1b[108;7u";
const SPLIT_KEY: &str = "\x1b[112;7u";
const SPLIT_FULLSCREEN: &str = "\x1b[13;7u";
const SPLIT_DETACH: &str = "\x1b[109;7u";
const ROWS: u16 = 30;
const COLS: u16 = 110;
/// The rows the terminal around a client keeps of its history.
const HISTORY: usize = 1000;

struct Home {
    dir: PathBuf,
    shell: String,
    env_overrides: Vec<(&'static str, String)>,
}
impl Home {
    fn new(name: &str) -> Self {
        Self::under(&std::env::temp_dir(), name)
    }
    fn under(parent: &Path, name: &str) -> Self {
        let dir = parent.join(format!("nui-e2e-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Home {
            dir: dir.canonicalize().unwrap(),
            shell: "/bin/sh".into(),
            env_overrides: Vec::new(),
        }
    }
    fn global(&self) -> PathBuf {
        self.dir.join("global.kdl")
    }
    fn config(&self) -> PathBuf {
        self.dir.join("config")
    }
    fn session(&self, id: u64) -> PathBuf {
        self.dir.join(format!("global.kdl.sessions/{id}/state.kdl"))
    }
    fn decoration(&self, id: u64) -> PathBuf {
        self.session(id).with_file_name("decoration.kdl")
    }
    fn read(&self, id: u64) -> String {
        fs::read_to_string(self.session(id)).unwrap_or_default()
    }
    fn write(&self, path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn env(&self) -> Vec<(&'static str, String)> {
        let mut env = vec![
            ("SHELL", self.shell.clone()),
            // Never pick up commands belonging to the developer's parent session.
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".into()),
            ("HOME", self.dir.display().to_string()),
            ("PS1", "$ ".into()),
            ("ENV", String::new()),
            ("BASH_SILENCE_DEPRECATION_WARNING", "1".into()),
            ("TERM", "xterm-256color".into()),
            ("XDG_RUNTIME_DIR", "/tmp".into()),
            (
                "XDG_CONFIG_HOME",
                self.dir.join("xdg-config").display().to_string(),
            ),
            (
                "XDG_STATE_HOME",
                self.dir.join("xdg-state").display().to_string(),
            ),
        ];
        env.extend_from_slice(&self.env_overrides);
        env
    }
    fn command(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args([
                "--state",
                self.global().to_str().unwrap(),
                "--config",
                self.config().to_str().unwrap(),
            ])
            .args(args)
            .env_remove("NUI_YALIJ_STATE")
            .env_remove("NUI_YALIJ_CONFIG")
            .env_remove("NUI_YALIJ_SESSION")
            .env_remove("NUI_YALIJ_TERMINAL")
            .envs(self.env())
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let output = self.command(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
    fn wait(&self, about: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out: {about}; global: {:?}; session 1: {}; log: {:?}",
                fs::read_to_string(self.global()),
                self.read(1),
                fs::read_to_string(self.dir.join("global.kdl.server.log"))
            );
            thread::sleep(Duration::from_millis(40));
        }
    }
    fn pid(&self, id: u64, terminal: u64) -> Option<u32> {
        let doc: kdl::KdlDocument = self.read(id).parse().ok()?;
        doc.get("session")?
            .children()?
            .nodes()
            .iter()
            .find(|node| {
                node.name().value() == "terminal"
                    && node.get(0).and_then(kdl::KdlValue::as_integer) == Some(terminal as i128)
            })?
            .get("pid")?
            .as_integer()
            .and_then(|pid| u32::try_from(pid).ok())
    }
    fn pane_terminals(&self, id: u64) -> Vec<u64> {
        let Ok(doc) = self.read(id).parse::<kdl::KdlDocument>() else {
            return Vec::new();
        };
        fn collect(doc: &kdl::KdlDocument, ids: &mut Vec<u64>) {
            for n in doc.nodes() {
                match n.name().value() {
                    "session" | "workspace" | "window" => {
                        if let Some(children) = n.children() {
                            collect(children, ids);
                        }
                    }
                    "pane" => {
                        if let Some(id) = n.get("terminal").and_then(kdl::KdlValue::as_integer) {
                            ids.push(id as u64);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut ids = Vec::new();
        collect(&doc, &mut ids);
        ids
    }
    fn stop(&self) {
        self.ok(&["kill", "--apply"]);
        self.wait("server shutdown", || !self.read(1).contains("pid="));
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.command(&["kill", "--apply"]);
        // Kill replies before final persistence; don't remove a live owner's directory.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let output = self.command(&["kill"]);
            if String::from_utf8_lossy(&output.stdout).contains("no server") {
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Tui {
    screen: Arc<Mutex<vt100::Parser>>,
    /// All the client wrote, for what is no drawing: answers to pass on.
    raw: Arc<Mutex<Vec<u8>>>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
}
impl Tui {
    fn start(home: &Home, args: &[&str]) -> Tui {
        let mut command = CommandBuilder::new(BIN);
        command.args([
            "--state",
            home.global().to_str().unwrap(),
            "--config",
            home.config().to_str().unwrap(),
        ]);
        command.args(args);
        Tui::spawn(home, command)
    }
    /// A shell running `script` in the PTY, `{nui}` in it naming this binary
    /// with the home's state and config.
    fn shell(home: &Home, script: &str) -> Tui {
        let nui = format!(
            "{BIN} --state {} --config {}",
            home.global().display(),
            home.config().display()
        );
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", &script.replace("{nui}", &nui)]);
        Tui::spawn(home, command)
    }
    fn spawn(home: &Home, mut command: CommandBuilder) -> Tui {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        for (key, value) in home.env() {
            command.env(key, value);
        }
        for key in [
            "NUI_YALIJ_STATE",
            "NUI_YALIJ_CONFIG",
            "NUI_YALIJ_SESSION",
            "NUI_YALIJ_TERMINAL",
        ] {
            command.env_remove(key);
        }
        command.cwd(&home.dir);
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let size = |n| NonZeroU16::new(n).unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            size(ROWS),
            size(COLS),
            HISTORY,
        )));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let (output, written) = (screen.clone(), raw.clone());
        thread::spawn(move || {
            let mut buffer = [0; 8192];
            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                written.lock().unwrap().extend_from_slice(&buffer[..count]);
                output.lock().unwrap().process(&buffer[..count]);
            }
        });
        Tui {
            screen,
            raw,
            writer: pair.master.take_writer().unwrap(),
            child,
            master: pair.master,
        }
    }
    fn send(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).unwrap();
        self.writer.flush().unwrap();
        thread::sleep(Duration::from_millis(80));
    }
    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }
    fn raw(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()).into_owned()
    }
    fn copied(&self) -> Option<String> {
        let raw = self.raw();
        let data = raw.rsplit_once("\x1b]52;c;")?.1.split_once('\x07')?.0;
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let (mut value, mut bits) = (0u32, 0);
        let mut bytes = Vec::new();
        for digit in data.bytes().take_while(|&b| b != b'=') {
            value = (value << 6) | alphabet.iter().position(|&b| b == digit)? as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                bytes.push((value >> bits) as u8);
            }
        }
        String::from_utf8(bytes).ok()
    }
    fn rows(&self) -> Vec<String> {
        self.screen.lock().unwrap().screen().rows(0, COLS).collect()
    }
    /// The rows the screen around scrolled away, oldest first.
    fn history(&self) -> Vec<String> {
        let mut parser = self.screen.lock().unwrap();
        let (mut history, mut offset) = (Vec::new(), parser.screen().scrollback_len());
        while offset > 0 {
            parser.screen_mut().set_scrollback(offset);
            let taken = offset.min(ROWS as usize);
            history.extend(parser.screen().rows(0, COLS).take(taken));
            offset -= taken;
        }
        parser.screen_mut().set_scrollback(0);
        history
    }
    fn wait(&self, about: &str, condition: impl Fn(&Tui) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !condition(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {about}; screen:\n{}\nlast written: {:?}",
                self.text(),
                self.raw()
                    .chars()
                    .rev()
                    .take(600)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<String>()
            );
            thread::sleep(Duration::from_millis(40));
        }
    }
    fn text_is(&self, text: &str) {
        self.wait(text, |tui| tui.text().contains(text));
    }
    fn view(&self) {
        self.wait("the view", |tui| !tui.text().contains(" native "));
    }
    fn prompt(&self) {
        self.wait("a prompt", |tui| tui.rows()[0].starts_with('$'));
    }
    fn exited(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.exit_code(), 0, "{}", self.text());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "client did not exit: {}",
                self.text()
            );
            thread::sleep(Duration::from_millis(40));
        }
    }
    fn detach(&mut self, toggle: &str) {
        self.send(toggle);
        self.text_is(" native ");
        self.send("q");
        self.exited();
    }
    fn resize(&mut self, rows: u16, cols: u16) {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        thread::sleep(Duration::from_millis(150));
    }
}
impl Drop for Tui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn update_from_a_pane_verifies_install_then_relaunches_its_viewer() {
    // The global update path scans runtime directories. Isolate both locations,
    // and share them with another catalog to prove this update leaves it alone.
    let mut home = Home::under(Path::new("/tmp"), "pane-update");
    let runtime = home.dir.join("run").display().to_string();
    let mut unrelated = Home::new("update-unrelated");
    unrelated.env_overrides = vec![
        ("XDG_RUNTIME_DIR", runtime.clone()),
        ("TMPDIR", runtime.clone()),
    ];
    let install = home.dir.join("install");
    home.env_overrides = vec![
        ("XDG_RUNTIME_DIR", runtime.clone()),
        ("TMPDIR", runtime),
        ("CARGO_INSTALL_ROOT", install.display().to_string()),
        (
            "PATH",
            format!(
                "{}:{}:/usr/bin:/bin:/usr/sbin:/sbin",
                home.dir.join("tools").display(),
                install.join("bin").display()
            ),
        ),
    ];
    let installed = install.join("bin/nui-yalij");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::copy(BIN, &installed).unwrap();
    fs::copy(BIN, home.dir.join("engine")).unwrap();
    let updated = home.dir.join("updated");
    home.write(
        &updated,
        r#"#!/bin/sh
[ "$1" = --version ] || printf '%s\n' "$*" >> "$HOME/relaunch-calls"
exec "$HOME/engine" "$@"
"#,
    );
    let bad_update = home.dir.join("bad-update");
    home.write(&bad_update, "#!/bin/sh\nprintf 'nui-yalij 0.0.0\\n'\n");
    let cargo = home.dir.join("tools/cargo");
    home.write(
        &cargo,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/install-calls"
[ "$1" = install ] || exit 8
case "$FAIL_UPDATE" in
    install) exit 7 ;;
    verify) replacement=bad-update ;;
    *)
        until [ -e "$HOME/finish-install" ]; do sleep 0.05; done
        replacement=updated
        ;;
esac
cp "$HOME/$replacement" "$CARGO_INSTALL_ROOT/bin/replacement" || exit 9
mv "$CARGO_INSTALL_ROOT/bin/replacement" "$CARGO_INSTALL_ROOT/bin/nui-yalij"
"#,
    );
    for path in [updated, bad_update, cargo] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    home.write(
        &home.config().join("profiles/work.kdl"),
        "theme accent=green\n",
    );
    let mut other_catalog = Tui::start(&unrelated, &[]);
    other_catalog.prompt();
    let other_pid = unrelated.pid(1, 1).unwrap();
    let mut other_viewer = Tui::start(&home, &[]);
    other_viewer.prompt();
    let mut viewer = Tui::start(&home, &["--profile", "work", "attach", "selected"]);
    viewer.prompt();
    let old_pid = home.pid(2, 1).unwrap();
    other_viewer.send("nui-yalij attach selected\r");
    home.wait("second viewer attached to selected", || {
        home.ok(&["list"])
            .lines()
            .any(|line| line.starts_with("selected ") && line.ends_with("clients: 2"))
    });

    viewer.send("FAIL_UPDATE=install nui-yalij update --apply --relaunch\r");
    viewer.text_is("cargo install failed");
    assert_eq!(home.pid(2, 1), Some(old_pid));
    let version = env!("CARGO_PKG_VERSION");
    viewer.send(&format!(
        "FAIL_UPDATE=verify nui-yalij update {version} --apply --relaunch\r"
    ));
    viewer.text_is("installer did not produce");
    assert_eq!(home.pid(2, 1), Some(old_pid));
    assert!(!home.dir.join("relaunch-calls").exists());

    // Invoke the old runnable copy after the deliberately bad install.
    viewer.send(&format!(
        "\"$HOME/engine\" update {version} --apply --relaunch\r"
    ));
    home.wait("successful installation is underway", || {
        fs::read_to_string(home.dir.join("install-calls"))
            .is_ok_and(|text| text.lines().count() == 3)
    });
    // Someone else can type into the same terminal while Cargo runs.
    other_viewer.send("\r");
    home.write(&home.dir.join("finish-install"), "ready");
    other_viewer.exited();
    home.wait(
        "the initiating viewer has a new pane in the same profile and session",
        || {
            home.pid(2, 1).is_some_and(|pid| pid != old_pid)
                && fs::read_to_string(home.global())
                    .is_ok_and(|text| text.contains("session=2 profile=work"))
        },
    );
    viewer.send("printf 'after-relaunch-%d\\n' 42\r");
    viewer.text_is("after-relaunch-42");
    let calls = fs::read_to_string(home.dir.join("relaunch-calls")).unwrap();
    assert!(calls.contains("--profile work attach selected"), "{calls}");
    let new_pid = home.pid(2, 1).unwrap();
    viewer.send("nui-yalij update --apply --relaunch\r");
    home.wait("latest update also restarts and reattaches", || {
        home.pid(2, 1).is_some_and(|pid| pid != new_pid)
            && fs::read_to_string(home.global())
                .is_ok_and(|text| text.contains("session=2 profile=work"))
    });
    viewer.send("printf 'after-latest-%d\\n' 42\r");
    viewer.text_is("after-latest-42");
    let installs = fs::read_to_string(home.dir.join("install-calls")).unwrap();
    let pinned = installs.lines().nth(2).unwrap();
    assert!(
        pinned.contains(&format!(" --version {version} ")),
        "{pinned}"
    );
    let latest = installs.lines().last().unwrap();
    assert!(
        latest.contains(" --force ") && !latest.contains(" --version "),
        "{latest}"
    );
    assert_eq!(unrelated.pid(1, 1), Some(other_pid));
    other_catalog.send("printf 'still-running-%d\\n' 42\r");
    other_catalog.text_is("still-running-42");
}

#[test]
fn navigation_file_edits_stop_reconnect_and_legacy_migration() {
    let home = Home::new("core");
    // the old application's shape: workspaces were windows of tabs
    home.write(&home.global(), "toggle ctrl-g\nsession main { terminal 1 command=\"/bin/sh\"; window { tab { pane terminal=1 } } }");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    assert!(home.dir.join("global.kdl.legacy.kdl").exists());
    assert!(!home.read(1).contains("toggle"));
    tui.send("printf '\\033[21;1Hhello-%s\\n' $((6 * 7))\r");
    tui.text_is("hello-42");
    tui.send(PANEL_KEY);
    tui.text_is("panes");
    assert!(
        tui.rows()
            .iter()
            .skip(ROWS as usize / 2)
            .any(|row| row.contains("hello-42"))
    );
    tui.send("rlogs\r");
    home.wait("pane name", || home.read(1).contains("pane logs"));
    tui.send("hhhr");
    tui.send("\x7f\x7f\x7f\x7fdev\r");
    home.wait("session name", || home.read(1).contains("session dev"));
    tui.send("\x1b");
    tui.view();

    home.write(
        &home.session(1),
        &home.read(1).replace("pane logs", "pane edited"),
    );
    tui.send(PANEL_KEY);
    tui.text_is("1 edited");
    home.write(&home.session(1), "session {");
    tui.text_is("session 1:");
    tui.send("j");
    assert_eq!(
        home.read(1),
        "session {",
        "invalid external edits must stay untouched"
    );
    let valid = fs::read_to_string(home.dir.join("global.kdl.legacy.kdl")).unwrap();
    // Restore a valid single-session state (with a stable identity).
    home.write(
        &home.session(1),
        &valid.replace("session main", "session dev id=1"),
    );
    home.wait("valid edit accepted", || home.pid(1, 1).is_some());
    tui.send("s\r");
    tui.text_is("stopped");
    tui.send("\r");
    tui.view();
    tui.send("echo after-restart\r");
    tui.text_is("after-restart");
    let pid = home.pid(1, 1).unwrap();
    tui.detach(PANEL_KEY);
    assert_eq!(home.pid(1, 1), Some(pid));
    let mut again = Tui::start(&home, &["attach", "dev"]);
    again.text_is("after-restart");
    assert_eq!(home.pid(1, 1), Some(pid));
    assert!(
        home.ok(&["kill"])
            .contains("would stop 1 session server(s), 1 connected")
    );
    assert_eq!(home.pid(1, 1), Some(pid));
    again.detach(PANEL_KEY);
    assert!(
        home.ok(&["list"])
            .contains("dev  id: 1  workspaces: 1  windows: 1  panes: 1")
    );
    home.stop();
}

#[test]
fn fs_arranges_terminals_by_folders_and_points_where_native_does() {
    let home = Home::new("fs");
    let dir = home.dir.display().to_string();
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send("mkdir -p one two && cd one\r");
    home.wait("the shell in one", || {
        home.read(1).contains(&format!("{dir}/one"))
    });
    // a second terminal where the first is, entered; it goes to two
    tui.send(PANEL_KEY);
    tui.text_is("panes");
    tui.send("rfirst\r");
    home.wait("first named", || home.read(1).contains("pane first"));
    tui.send("asecond\r\r");
    tui.wait("the second shell", |tui| tui.rows()[0].trim_end() == "$");
    tui.send("cd ../two\r");
    home.wait("the shell in two", || {
        home.read(1).contains(&format!("{dir}/two"))
    });
    let top = |tui: &Tui| tui.rows()[..ROWS as usize / 2].join("\n");
    let bottom = |tui: &Tui| tui.rows()[ROWS as usize / 2..].join("\n");
    tui.send("printf '\\0337\\033[22;1Hfixed-under-panel\\0338'\r");
    tui.text_is("fixed-under-panel");
    let original_bottom = bottom(&tui);
    assert!(original_bottom.contains("fixed-under-panel"));
    // The full-size terminal stays at its original coordinates under navigation.
    tui.send(PANEL_KEY);
    tui.wait("second previewed", |tui| {
        top(tui).contains(" windows") && top(tui).contains("cd ../two")
    });
    tui.wait("where it was opened", |tui| bottom(tui) == original_bottom);
    // the fs representation points to the same terminal, in its folder
    tui.send("]");
    tui.wait("fs at second", |tui| {
        !top(tui).contains(" workspaces")
            && top(tui).contains(" ~/two")
            && top(tui).contains("cd ../two")
    });
    // back out, and to the folder next to it: its items; into it, the screen
    // of its terminal
    tui.send("hk");
    tui.wait("one/ hovered", |tui| {
        top(tui).contains(" ~/one") && !top(tui).contains("mkdir")
    });
    tui.send("l");
    tui.wait("first previewed", |tui| {
        top(tui).contains("mkdir -p one two")
    });
    assert_eq!(bottom(&tui), original_bottom);
    // the native one points to it as well, and fs again
    tui.send("[");
    tui.wait("native at first", |tui| {
        top(tui).contains(" windows") && top(tui).contains("mkdir -p one two")
    });
    tui.send("]");
    tui.wait("fs at first", |tui| {
        !top(tui).contains(" workspaces") && top(tui).contains("mkdir -p one two")
    });
    // only to move in: nothing to remove
    tui.send("x");
    assert!(!tui.text().contains("Remove?"));
    tui.send("\r");
    tui.view();
    home.wait("first entered", || !home.read(1).contains("active=2"));
    tui.send("echo in-$((40 + 2))\r");
    tui.text_is("in-42");
    // the panel opens again on the tab it showed last
    tui.send(PANEL_KEY);
    tui.wait("fs again", |tui| {
        top(tui).contains(" ~/one") && !top(tui).contains(" workspaces")
    });
    tui.send("\x1b");
    tui.view();
    tui.detach(PANEL_KEY);
    home.stop();
}

#[test]
fn same_and_different_sessions_share_only_session_state() {
    let home = Home::new("multi");
    // Simultaneous startup must reuse the one coordinator/session owner.
    let mut a = Tui::start(&home, &["attach", "main"]);
    let mut b = Tui::start(&home, &["attach", "main"]);
    a.prompt();
    b.prompt();
    let pid = home.pid(1, 1).unwrap();
    a.send("echo shared-output\r");
    b.text_is("shared-output");
    assert_eq!(home.pid(1, 1), Some(pid));
    let mut c = Tui::start(&home, &["attach", "other"]);
    c.prompt();
    assert_ne!(home.pid(2, 1), Some(pid));
    assert!(!c.text().contains("shared-output"));

    // Edit a foreign session without entering it, then return to the original.
    a.send(PANEL_KEY);
    a.text_is("panes");
    a.send("hhhjlllrforeign\r");
    home.wait("edit reaches the other owner", || {
        home.read(2).contains("pane foreign")
    });
    a.send("\x1b");
    a.view();
    a.text_is("shared-output");
    assert_eq!(home.pid(1, 1), Some(pid));
    c.send(PANEL_KEY);
    c.text_is("1 foreign");
    c.send("\x1b");
    c.view();

    // Both clients add against the latest authoritative state: no lost update.
    a.send(PANEL_KEY);
    b.send(PANEL_KEY);
    a.text_is("panes");
    b.text_is("panes");
    a.send("aone\r");
    b.send("atwo\r");
    home.wait("both additions kept", || {
        home.read(1).matches("pane ").count() == 3
    });
    a.send("\r");
    a.view();
    b.send("\x1b");
    b.view();
    a.send("echo focused-together\r");
    b.text_is("focused-together");

    // A global presence edit moves only that connection, not either session's state.
    let global = fs::read_to_string(home.global()).unwrap();
    let doc: kdl::KdlDocument = global.parse().unwrap();
    let root = doc.get("catalog").unwrap();
    let first = root
        .children()
        .unwrap()
        .nodes()
        .iter()
        .find(|node| node.name().value() == "client")
        .unwrap();
    let client = first.get(0).unwrap().as_integer().unwrap();
    let edited = global.replace(
        &format!("client {client} session=1"),
        &format!("client {client} session=2"),
    );
    home.write(&home.global(), &edited);
    // Startup races can assign a/b ids in either order.
    home.wait("the moved client", || {
        a.text().trim_end() == "$" || b.text().trim_end() == "$"
    });
    c.send("echo shared-other\r");
    home.wait("the moved client sees other", || {
        a.text().contains("shared-other") || b.text().contains("shared-other")
    });
    home.stop();
    a.exited();
    b.exited();
    c.exited();
}

#[test]
fn per_instance_profiles_static_reload_and_live_session_override() {
    let home = Home::new("decoration");
    home.write(
        &home.config().join("decoration.kdl"),
        "keys { panel ctrl-a }\ntheme accent=red",
    );
    let plugin = home.config().join("profiles/work.lua");
    home.write(
        &plugin,
        r#"return {
        layouts = { tabs = function(c) return { areas = { [c.active] = c.area }, draw = {
            {x=c.area.x,y=c.area.y,text="WORK",style={fg=c.theme.accent}}
        } } end },
        update = function(s) error("a profile must never run automatic state hooks") end
    }"#,
    );
    home.write(
        &home.config().join("profiles/work.kdl"),
        "keys { panel ctrl-b }\ntheme accent=green\nplugin work.lua",
    );
    let mut plain = Tui::start(&home, &["attach", "main"]);
    plain.prompt();
    let pid = home.pid(1, 1).unwrap();
    let mut work = Tui::start(&home, &["--profile", "work", "attach", "main"]);
    work.text_is("WORK");
    assert_eq!(home.pid(1, 1), Some(pid));
    assert!(!plain.text().contains("WORK"));
    plain.send("\x01");
    plain.text_is("panes");
    work.send("\x02");
    work.text_is("panes");
    assert!(!work.text().contains("automatic state hooks"));
    plain.send("\x1b");
    plain.view();
    work.send("\x1b");
    work.view();

    // Global edits remain static until reload; a per-instance override still wins.
    home.write(
        &home.config().join("decoration.kdl"),
        "keys { panel ctrl-c }\ntheme accent=blue",
    );
    thread::sleep(Duration::from_millis(350));
    plain.send("\x01");
    plain.text_is("panes");
    plain.send("\x1b");
    plain.view();
    home.ok(&["reload"]);
    plain.send("\x01");
    assert!(!plain.text().contains(" native "));
    plain.send("\x03");
    plain.text_is("panes");
    plain.send("\x1b");
    plain.view();
    work.send("\x02");
    work.text_is("panes");
    work.send("\x1b");
    work.view();

    // Session overrides apply live, above BOTH viewers' chosen profiles.
    home.write(
        &home.decoration(1),
        "keys { panel ctrl-d }\ntheme accent=yellow",
    );
    thread::sleep(Duration::from_millis(450));
    plain.send("\x04");
    plain.text_is("panes");
    plain.send("\x1b");
    plain.view();
    work.send("\x04");
    work.text_is("panes");
    work.send("\x1b");
    work.view();
    let code = fs::read_to_string(&plugin).unwrap();
    home.write(
        &plugin,
        "return { layouts = { tabs = function() error('bad layout') end } }",
    );
    let reload = home.command(&["reload"]);
    assert!(!reload.status.success());
    assert!(String::from_utf8_lossy(&reload.stderr).contains("bad layout"));
    work.text_is("WORK");
    home.write(&plugin, &code.replace("WORK", "RELOADED"));
    assert!(!work.text().contains("RELOADED"));
    home.ok(&["reload"]);
    work.text_is("RELOADED");
    home.write(&home.decoration(1), "theme typo=red");
    thread::sleep(Duration::from_millis(350));
    plain.send("\x04");
    plain.text_is("panes");
    plain.send("\x1b");
    plain.view();
    assert_eq!(
        fs::read_to_string(home.decoration(1)).unwrap(),
        "theme typo=red"
    );
    home.write(&home.config().join("decoration.kdl"), "theme typo=red");
    assert!(!home.command(&["reload"]).status.success());
    plain.send("\x04");
    plain.text_is("panes");
    plain.send("\x1b");
    plain.view();
    assert_eq!(home.pid(1, 1), Some(pid));
    // Removing the accepted session version restores the inherited layers.
    fs::remove_file(
        home.decoration(1)
            .with_extension("kdl.history")
            .join("00000001.kdl"),
    )
    .unwrap();
    thread::sleep(Duration::from_millis(450));
    plain.detach("\x03");
    work.detach("\x02");
    assert_eq!(home.pid(1, 1), Some(pid));
}

#[test]
fn config_history_rejects_bad_drafts_and_rolls_back_after_deletion() {
    let home = Home::new("config-history");
    let draft = home.config().join("decoration.kdl");
    let history = home.config().join("decoration.kdl.history");
    let one = history.join("00000001.kdl");
    let two = history.join("00000002.kdl");
    home.write(&draft, "keys { panel f1 }");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    assert_eq!(fs::read_to_string(&one).unwrap(), "keys { panel f1 }");
    home.write(&draft, "keys { panel f2 }");
    home.ok(&["reload"]);
    assert_eq!(fs::read_to_string(&two).unwrap(), "keys { panel f2 }");

    for invalid in [
        "keys {",
        "keys { panel f1; direct-nav f1 }",
        "plugin missing.lua",
    ] {
        home.write(&draft, invalid);
        assert!(!home.command(&["reload"]).status.success(), "{invalid}");
        assert!(!history.join("00000003.kdl").exists());
    }
    home.stop();
    tui.exited();
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send("\x1bOQ");
    tui.text_is(" native ");
    tui.send("\x1bOQ");
    tui.view();

    // Leaving the last imported draft in place does not resurrect it.
    home.write(&draft, "keys { panel f2 }");
    fs::remove_file(&two).unwrap();
    thread::sleep(Duration::from_millis(450));
    tui.send("\x1bOP");
    tui.text_is(" native ");
    tui.send("\x1bOP");
    tui.view();
    fs::remove_file(&one).unwrap();
    home.wait("a new default config", || {
        fs::read_to_string(&one).is_ok_and(|text| text.starts_with("editor \"vi\"\n"))
    });
    tui.send(PANEL_KEY);
    tui.text_is(" native ");
}

#[test]
fn plugins_and_inside_attach_route_to_the_typing_instance() {
    let home = Home::new("plugin");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/example.lua");
    home.write(
        &home.config().join("decoration.kdl"),
        &format!("plugin \"{}\"", example.display()),
    );
    home.write(&home.global(), "session main { terminal 1 command=\"/bin/sh\"; terminal 2 command=\"/bin/sh\"; workspace { window layout=columns { pane terminal=1; pane terminal=2 } } }");
    let mut tui = Tui::start(&home, &[]);
    tui.wait("two framed columns", |tui| {
        let rows = tui.rows();
        rows[0].starts_with('▸') && rows[1].starts_with('$') && rows[1].contains("│$")
    });
    tui.send(PANEL_KEY);
    tui.text_is("panes");
    tui.send("n");
    home.wait("third pane", || home.pane_terminals(1).len() == 3);
    tui.send("\r");
    tui.wait("three columns", |tui| {
        tui.rows()[1].matches('$').count() == 3
    });
    tui.send("exit\r");
    home.wait("successful exit closes pane", || {
        home.pane_terminals(1).len() == 2
    });

    let mut watcher = Tui::start(&home, &["attach", "main"]);
    watcher.wait("two columns", |tui| tui.rows()[1].contains("│$"));
    tui.send(&format!("{BIN} attach other\r"));
    home.wait("the other session", || {
        home.read(2).contains("session other")
    });
    tui.wait("switched to other", |tui| tui.rows()[0].trim_end() == "$");
    assert!(
        watcher.rows()[1].contains("│$"),
        "inside attach must not drag other viewers along"
    );
    watcher.detach(PANEL_KEY);
    tui.detach(PANEL_KEY);
}

#[test]
fn programs_talk_to_the_terminal_around_through_the_client() {
    let home = Home::new("terminal");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    // the client asks the terminal around it; answer as Ghostty would
    tui.wait("questions", |tui| {
        tui.raw().contains("\x1b]11;?\x07\x1b]4;0;?")
    });
    assert!(tui.raw().contains("\x1b[>7u"));
    tui.send("\x1b[?5u\x1b]11;rgb:1111/2222/3333\x1b\\\x1b[?62;22c");

    // shift with enter, in kitty's escape codes, reaches a program asking for them...
    tui.send("printf '\\033[>1u'; stty raw -echo; printf ready-$((40+1)); k=$(dd bs=1 count=7 2>/dev/null); stty sane; printf '\\033[<u'; printf 'got-1:%s\\n' \"$k\" | tr '\\033' E\r");
    tui.text_is("ready-41");
    tui.send("\x1b[13;2u");
    tui.text_is("got-1:E[13;2u");
    // ...and as enter to one that doesn't
    tui.send("stty raw -echo; printf ready-$((40+2)); k=$(dd bs=1 count=1 2>/dev/null); stty sane; printf 'got-2:%s\\n' \"$k\" | tr '\\r' R\r");
    tui.text_is("ready-42");
    tui.send("\x1b[13;2u");
    tui.text_is("got-2:R");

    // focus, to a program asking for it
    tui.send("printf '\\033[?1004h'; stty raw -echo; printf ready-$((40+3)); k=$(dd bs=1 count=3 2>/dev/null); stty sane; printf '\\033[?1004l'; printf 'got-3:%s\\n' \"$k\" | tr '\\033' E\r");
    tui.text_is("ready-43");
    tui.send("\x1b[O");
    tui.text_is("got-3:E[O");
    tui.send("\x1b[I");

    // the colors of the terminal around answer the programs inside
    tui.send("stty raw -echo; printf '\\033]11;?\\007'; k=$(dd bs=1 count=24 2>/dev/null); stty sane; printf 'got-4:%s\\n' \"$k\" | tr '\\033\\007' EB\r");
    tui.text_is("got-4:E]11;rgb:1111/2222/3333B");

    // copies to the clipboard, titles and progress pass on to it
    tui.send("printf '\\033]52;c;aGVsbG8=\\007\\033]2;title-%s\\007\\033]9;4;3\\007' $((40+5))\r");
    tui.wait("passed on", |tui| {
        let raw = tui.raw();
        raw.contains("\x1b]52;c;aGVsbG8=\x07")
            && raw.contains("\x1b]2;title-45\x07")
            && raw.contains("\x1b]9;4;3;0\x07")
    });
    // Ctrl+Alt+K also toggles the top container on a Ukrainian layout.
    tui.send("\x1b[1083::107;7u");
    tui.text_is("panes");
    tui.text_is("working");
    tui.send("\x1b[27u");
    tui.view();

    // a terminal around without kitty's escape codes gets xterm's modifyOtherKeys
    let mut plain = Tui::start(&home, &["attach", "main"]);
    // This is a shared screen. The first command can already have scrolled
    // away; wait for the live prompt below the color reply instead.
    plain.wait("shared shell prompt", |t| {
        let rows = t.rows();
        rows.iter()
            .skip_while(|row| !row.contains("got-4:E]11;rgb:1111/2222/3333B"))
            .any(|row| row.trim_end() == "$")
    });
    plain.wait("questions", |tui| tui.raw().contains("\x1b[c"));
    plain.send("\x1b[?62;22c");
    plain.wait("modifyOtherKeys", |tui| tui.raw().contains("\x1b[>4;2m"));
    plain.detach(&"\x1b[27;7;127~".repeat(2));
    plain.wait("taken back", |tui| tui.raw().contains("\x1b[>4;0m"));
    tui.detach(PANEL_KEY);
    tui.wait("taken back", |tui| tui.raw().contains("\x1b[<u"));
}

#[test]
fn a_command_inside_a_pane_toggles_navigation_of_the_instance_typing() {
    let home = Home::new("command");
    home.write(
        &home.config().join("profiles/work.kdl"),
        "commands { panel navi }",
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    // first on the PATH of the terminals of the session, and nowhere else
    tui.send("command -v t\r");
    tui.text_is("global.kdl.sessions/1/bin/t");
    // the path reads as the panel
    tui.send("clear\r");
    tui.view();
    tui.send("t\r");
    tui.text_is("panes");
    tui.send("\x1b");
    tui.view();
    // another profile's command is there too, but not this instance's
    tui.send("navi\r");
    tui.text_is("navi is not a command of this instance");

    // decoration renames it, or unbinds it; reload rewrites them
    home.write(
        &home.config().join("decoration.kdl"),
        "commands { panel nav }",
    );
    home.ok(&["reload"]);
    tui.send("clear; t; nav\r");
    tui.text_is("not found");
    tui.text_is("panes");
    tui.send("\x1b");
    tui.view();
    // a session's decoration wins, live
    home.write(&home.decoration(1), "commands { panel s }");
    thread::sleep(Duration::from_millis(450));
    tui.send("clear; nav; s\r");
    tui.text_is("not found");
    tui.text_is("panes");
    tui.send("q");
    tui.exited();
}

#[test]
fn last_typing_client_owns_shared_terminal_size() {
    let home = Home::new("resize");
    let mut a = Tui::start(&home, &[]);
    a.prompt();
    let mut b = Tui::start(&home, &[]);
    b.prompt();
    a.resize(20, 60);
    a.send("stty size\r");
    a.text_is("20 60");
    b.text_is("20 60");
    b.resize(25, 90);
    b.send("stty size\r");
    a.text_is("25 90");
    b.text_is("25 90");
    assert!(
        !fs::read_to_string(home.global())
            .unwrap()
            .contains("message"),
        "resize must not query a nonexistent server TTY"
    );
    a.detach(PANEL_KEY);
    b.detach(PANEL_KEY);
}

#[test]
fn the_terminal_around_keeps_the_history_of_the_terminal_watched() {
    let home = Home::new("history");
    // attaching twice from the same terminal around
    // a shell not interactive drops PS1 for what it runs
    let mut tui = Tui::shell(
        &home,
        "export PS1='$ '; {nui} attach main; {nui} attach main",
    );
    tui.prompt();
    let numbers = |history: &[String], from: u32| -> Vec<u32> {
        history
            .iter()
            .filter_map(|row| row.trim().parse().ok())
            .filter(|n| (from..from + 1000).contains(n))
            .collect()
    };
    // what scrolls away goes into its history, in order, once; the rows the
    // screen still shows are not history yet
    tui.send("seq 1000 1099\r");
    let expected = (1000..=1070).collect::<Vec<_>>();
    tui.wait("the history", |tui| {
        numbers(&tui.history(), 1000) == expected
    });
    let history = tui.history();
    // Attachment can also push pre-existing outer rows into history.
    assert_eq!(
        history
            .iter()
            .filter(|row| row.trim_end() == "$ seq 1000 1099")
            .count(),
        1
    );
    assert_eq!(numbers(&history, 1000), expected);
    assert!(tui.rows()[0].starts_with("1071") && tui.rows()[29].starts_with('$'));

    // a program on the alternate screen gets the alternate screen around,
    // keys told apart there too, and leaves the history as it was
    tui.send("printf '\\033[?1049halt-%s' $((6 * 7)); sleep 1; printf '\\033[?1049l'\r");
    tui.text_is("alt-42");
    assert!(tui.raw().contains("\x1b[?1049h\x1b[>7u"));
    tui.wait("the main screen", |tui| {
        tui.raw().contains("\x1b[<u\x1b[?1049l") && !tui.text().contains("alt-42")
    });
    // the line typed pushed the top row away; the switch back to the main
    // screen and the history it releases are two messages, so wait for both
    tui.wait("the row the typed line pushed away", |tui| {
        numbers(&tui.history(), 1000) == (1000..=1071).collect::<Vec<_>>()
    });

    // a program clearing its history clears it around
    tui.send("printf '\\033[3J'\r");
    tui.wait("the history cleared", |tui| tui.history().is_empty());
    tui.send("seq 2000 2099\r");
    tui.wait("the history", |tui| {
        numbers(&tui.history(), 2000).len() == 71
    });
    assert_eq!(
        numbers(&tui.history(), 1000),
        (1073..=1099).collect::<Vec<_>>()
    );

    // another terminal around gets the history it never had
    let mut other = Tui::start(&home, &["attach", "main"]);
    other.wait("the history", |tui| {
        numbers(&tui.history(), 2000) == (2000..=2070).collect::<Vec<_>>()
    });
    other.detach(PANEL_KEY);

    // attaching again from the same one: what it has stays once
    tui.send(PANEL_KEY);
    tui.text_is(" native ");
    tui.send("q");
    tui.wait("attached again", |tui| {
        tui.raw().matches("\x1b[>7u").count() >= 2
    });
    tui.text_is("2099");
    assert_eq!(
        numbers(&tui.history(), 2000),
        (2000..=2070).collect::<Vec<_>>()
    );
    tui.detach(PANEL_KEY);
}

#[test]
fn repl_completes_then_requires_explicit_yes_even_with_apply() {
    let home = Home::new("repl");
    let mut cancelled = Tui::start(&home, &["--repl"]);
    cancelled.text_is("Command");
    cancelled.send("\r");
    cancelled.text_is("Session");
    cancelled.send("\x1b");
    cancelled.text_is("Command");
    cancelled.send("\r");
    cancelled.text_is("Session");
    cancelled.send("\r");
    cancelled.text_is("Session name:");
    cancelled.send("draft\r");
    cancelled.text_is("Apply? (N/y)");
    cancelled.send("\r");
    cancelled.exited();
    assert!(!home.global().exists());

    let mut accepted = Tui::start(&home, &["--repl", "attach", "draft"]);
    accepted.text_is("Apply? (N/y)");
    assert!(!home.global().exists());
    accepted.send("y\r");
    accepted.prompt();
    home.wait("session created", || home.read(1).contains("session draft"));
    accepted.detach(PANEL_KEY);
    let pid = home.pid(1, 1).unwrap();

    let mut no = Tui::start(&home, &["kill", "--repl", "--apply"]);
    no.text_is("Apply? (N/y)");
    no.send("n\r");
    no.exited();
    assert_eq!(home.pid(1, 1), Some(pid));
    let mut yes = Tui::start(&home, &["kill", "--repl"]);
    yes.text_is("Apply? (N/y)");
    yes.send("y\r");
    yes.exited();
    home.wait("server stopped", || !home.read(1).contains("pid="));
}

#[test]
fn terminal_exits_open_navigation_but_nested_shells_and_commands_do_not() {
    let home = Home::new("exit-navigation");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let original = home.pid(1, 1).unwrap();

    tui.send("PS1='nested> ' /bin/sh\r");
    tui.wait("nested shell", |tui| {
        tui.rows().iter().any(|row| row.starts_with("nested>"))
    });
    tui.send("exit\r");
    tui.wait("outer shell", |tui| tui.text().trim_end().ends_with('$'));
    tui.view();
    assert_eq!(home.pid(1, 1), Some(original));
    tui.send("/bin/sh -c 'exit 9'; printf 'command-returned\\n'\r");
    tui.wait("command returned", |tui| {
        tui.rows()
            .iter()
            .any(|row| row.trim_end() == "command-returned")
    });
    tui.view();
    assert_eq!(home.pid(1, 1), Some(original));

    for (ending, code) in [
        ("exit\r", Some(0)),
        ("\x04", Some(0)),
        ("exit 5\r", Some(5)),
        ("kill -KILL $$\r", None),
    ] {
        let pid = home.pid(1, 1).unwrap();
        tui.send("printf '\\033[22;1Hretained-output\\n'\r");
        tui.wait("output before exit", |tui| {
            tui.rows()
                .iter()
                .any(|row| row.trim_end() == "retained-output")
        });
        tui.send(ending);
        tui.text_is(" native ");
        home.wait("terminal exit persisted", || {
            let state = home.read(1);
            state.contains("status=exited")
                && home.pid(1, 1).is_none()
                && code.is_none_or(|code| state.contains(&format!("exit={code}")))
        });
        tui.wait("exited terminal kept below navigation", |tui| {
            tui.rows()
                .iter()
                .skip(ROWS as usize / 2 + 1)
                .any(|row| row.contains("retained-output"))
        });
        assert!(!tui.text().contains(": restart"), "{}", tui.text());
        tui.send("\r");
        tui.view();
        tui.prompt();
        home.wait("enter restarts the terminal", || {
            home.pid(1, 1).is_some_and(|next| next != pid)
        });
    }
    tui.detach(PANEL_KEY);
}

#[test]
fn terminal_exits_only_move_focused_viewers_and_leave_navigation_alone() {
    let home = Home::new("exit-viewers");
    home.write(&home.global(), "session main { terminal 1 command=\"/bin/sh\"; terminal 2 command=\"/bin/sh\"; workspace { window { pane one terminal=1; pane two terminal=2 } } }");
    let mut a = Tui::start(&home, &[]);
    a.prompt();
    let mut b = Tui::start(&home, &["attach", "main"]);
    b.prompt();
    b.send(&format!("{PANEL_KEY}]"));
    b.text_is(" native ");
    b.send("\x1b");
    b.view();
    let mut browser = Tui::start(&home, &["attach", "main"]);
    browser.prompt();
    browser.send(&format!("{PANEL_KEY}jr"));
    browser.text_is("Rename:");
    browser.send("draft");
    browser.text_is("twodraft");
    let mut other = Tui::start(&home, &["attach", "other"]);
    other.prompt();
    let other_pid = home.pid(2, 1).unwrap();

    // An inactive pane ending must not pull viewers out of the running pane.
    let background = home.pid(1, 2).unwrap();
    assert_eq!(unsafe { libc::kill(background as i32, libc::SIGKILL) }, 0);
    home.wait("inactive terminal exited", || home.pid(1, 2).is_none());
    a.view();
    b.view();
    browser.text_is("twodraft");

    a.send("exit\r");
    a.text_is(" native ");
    b.text_is(" native ");
    // The automatically opened panel keeps each viewer's representation.
    home.wait("fs representation retained", || {
        fs::read_to_string(home.global())
            .unwrap()
            .contains("representation=fs")
    });
    browser.text_is("Rename:");
    browser.text_is("twodraft");
    other.view();
    assert_eq!(home.pid(2, 1), Some(other_pid));
    other.send("printf 'still-running\\n'\r");
    other.wait("other session still interactive", |tui| {
        tui.rows()
            .iter()
            .any(|row| row.trim_end() == "still-running")
    });

    a.send("q");
    a.exited();
    b.send("q");
    b.exited();
    browser.send("\x1b");
    browser.send("q");
    browser.exited();
    other.detach(PANEL_KEY);
}

#[test]
fn shutdown_restarts_from_independent_session_states() {
    let home = Home::new("restart");
    let mut a = Tui::start(&home, &["attach", "main"]);
    a.prompt();
    let mut b = Tui::start(&home, &["attach", "other"]);
    b.prompt();
    let first = home.pid(1, 1).unwrap();
    let second = home.pid(2, 1).unwrap();
    assert!(
        !home.command(&["server"]).status.success(),
        "a second coordinator must not replace the owner"
    );
    // Each session file has a held owner lock, not one lock per client.
    let lock = fs::File::open(home.session(1).with_file_name("state.kdl.lock")).unwrap();
    assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
    a.send("exit 5\r");
    a.text_is("exited"); // Long program labels may truncate the numeric status.
    home.wait("exit persisted", || {
        let state = home.read(1);
        state.contains("status=exited") && state.contains("exit=5")
    });
    home.stop();
    a.exited();
    b.exited();
    home.wait("socket removed", || {
        String::from_utf8_lossy(&home.command(&["kill"]).stdout).contains("no server")
    });
    assert_eq!(unsafe { libc::kill(first as i32, 0) }, -1);
    assert_eq!(unsafe { libc::kill(second as i32, 0) }, -1);

    let mut again = Tui::start(&home, &["attach", "main"]);
    again.text_is(" native ");
    again.text_is("exited");
    assert!(home.read(1).contains("exit=5"));
    assert!(home.pid(1, 1).is_none());
    let mut other = Tui::start(&home, &["attach", "other"]);
    other.prompt();
    assert_ne!(home.pid(2, 1), Some(second));
    again.send("\r");
    again.prompt();
    assert_ne!(home.pid(1, 1), Some(first));
    again.send(PANEL_KEY);
    again.text_is("panes");
    again.send("Q");
    again.exited();
    other.exited();
    home.wait("Q stops every owner", || {
        !home.read(1).contains("pid=") && !home.read(2).contains("pid=")
    });
}

#[test]
fn stopped_pane_without_navigation_shows_the_configured_restart_key() {
    let home = Home::new("no-navigation");
    home.write(
        &home.global(),
        "catalog version=1 { session 1; containers {} }",
    );
    home.write(
        &home.session(1),
        "session main id=1 { terminal 1 command=\"/bin/sh\" status=stopped; workspace { window { pane terminal=1 } } }",
    );
    home.write(&home.config().join("decoration.kdl"), "keys { restart f1 }");
    let mut tui = Tui::start(&home, &[]);
    tui.text_is("stopped · f1: restart");
    assert!(home.pid(1, 1).is_none());
    tui.send("\x1bOP");
    tui.prompt();
}

#[test]
fn kill_reaps_a_process_that_ignores_hangup() {
    let home = Home::new("force-kill");
    home.write(
        &home.global(),
        r#"session main {
        terminal 1 command="/bin/sh" { args "-c" "trap '' HUP; printf READY; exec sleep 30" }
        workspace { window { pane terminal=1 } }
    }"#,
    );
    let mut tui = Tui::start(&home, &[]);
    tui.text_is("READY");
    let pid = home.pid(1, 1).unwrap();
    home.stop();
    tui.exited();
    assert_eq!(
        unsafe { libc::kill(pid as i32, 0) },
        -1,
        "kill left the session's process running"
    );
}

#[test]
fn deleting_one_client_node_disconnects_only_that_instance() {
    let home = Home::new("presence");
    let mut a = Tui::start(&home, &[]);
    a.prompt();
    let mut b = Tui::start(&home, &[]);
    b.prompt();
    let pid = home.pid(1, 1).unwrap();
    let text = fs::read_to_string(home.global()).unwrap();
    let mut doc: kdl::KdlDocument = text.parse().unwrap();
    let clients = doc
        .get_mut("catalog")
        .unwrap()
        .children_mut()
        .as_mut()
        .unwrap()
        .nodes_mut();
    let index = clients
        .iter()
        .position(|node| node.name().value() == "client")
        .unwrap();
    clients.remove(index);
    home.write(&home.global(), &doc.to_string());
    a.exited();
    b.send("echo still-here\r");
    b.text_is("still-here");
    assert_eq!(home.pid(1, 1), Some(pid));
    b.detach(PANEL_KEY);
}

#[test]
fn configuration_and_skill_commands_are_local_explicit_and_never_overwrite() {
    let home = Home::new("config-cli");
    let config = home.config().join("decoration.kdl");
    assert_eq!(home.ok(&["config"]).trim(), config.to_str().unwrap());
    let template = home.ok(&["config", "show"]);
    assert!(template.contains("double-escape-ms=300") && template.contains("search \"/\""));
    assert!(home.ok(&["config", "init"]).contains("--apply"));
    home.ok(&["config", "check"]);
    assert!(!home.config().exists());
    assert_eq!(
        home.ok(&["skill"]),
        include_str!("../skills/nui-yalij/SKILL.md")
    );
    assert!(home.ok(&["help"]).contains("skill"));
    assert!(!home.global().exists());
    assert!(!home.dir.join("global.kdl.server.log").exists());
    home.ok(&["config", "init", "--apply"]);
    assert_eq!(fs::read_to_string(&config).unwrap(), template);
    assert!(
        !home
            .command(&["config", "init", "--apply"])
            .status
            .success()
    );
    assert_eq!(home.ok(&["config", "show"]), template);
    let profile = home.config().join("profiles/work.kdl");
    assert_eq!(
        home.ok(&["--profile", "work", "config", "path"]).trim(),
        profile.to_str().unwrap()
    );
    home.ok(&["--profile", "work", "config", "init", "--apply"]);
    home.ok(&["--profile", "work", "config", "check"]);
    home.write(&config, "gestures hold-escape-ms=-1");
    assert!(!home.command(&["config", "check"]).status.success());
    assert_eq!(home.ok(&["config", "show"]), "gestures hold-escape-ms=-1");
    assert!(!home.global().exists());
}

#[test]
fn navigation_gestures_are_per_instance_use_reports_or_repeats_and_can_be_disabled() {
    let home = Home::new("gestures");
    home.write(
        &home.config().join("profiles/quiet.kdl"),
        "gestures double-escape-ms=0 hold-escape-ms=0",
    );
    home.write(
        &home.config().join("profiles/repeat.kdl"),
        "gestures double-escape-ms=0",
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    // Check routing before the navigation gestures switch to Normal.
    tui.send(&format!("'{BIN}' config path\r"));
    tui.text_is(home.config().join("decoration.kdl").to_str().unwrap());
    let mut quiet = Tui::start(&home, &["--profile", "quiet"]);
    quiet.prompt();
    tui.send(&NORMAL_KEY.repeat(2));
    tui.wait("legacy double chord opens navigation", |tui| {
        tui.text().contains(" native ")
    });
    assert!(!quiet.text().contains(" native "));
    tui.send(PANEL_KEY);
    tui.view();
    quiet.send(&NORMAL_KEY.repeat(2));
    thread::sleep(Duration::from_millis(750));
    assert!(!quiet.text().contains(" native "));
    // A single press on a terminal without releases is never a guessed hold.
    tui.send(NORMAL_KEY);
    thread::sleep(Duration::from_millis(750));
    assert!(!tui.text().contains(" native "));

    // Negotiate kitty event types. A short press/release cancels the hold timer.
    tui.send("\x1b[?7u\x1b[?62;22c");
    tui.send(&format!("{NORMAL_KEY}{NORMAL_RELEASE}"));
    thread::sleep(Duration::from_millis(750));
    assert!(!tui.text().contains(" native "));
    tui.send(&format!(
        "{NORMAL_KEY}{NORMAL_RELEASE}{NORMAL_KEY}{NORMAL_RELEASE}"
    ));
    tui.wait("reported double chord opens navigation", |tui| {
        tui.text().contains(" native ")
    });
    tui.send(PANEL_KEY);
    tui.view();
    tui.send(NORMAL_KEY);
    tui.wait(
        "reported hold opens navigation without repeat events",
        |tui| tui.text().contains(" native "),
    );
    tui.send("\x1b[127;7:2u\x1b[127;7:2u");
    assert!(
        tui.text().contains(" native "),
        "repeats must not close the panel"
    );
    tui.send(&format!("{NORMAL_RELEASE}\x1b"));
    tui.view();
    tui.send(&format!("{NORMAL_KEY}\x1b[O"));
    thread::sleep(Duration::from_millis(750));
    assert!(
        !tui.text().contains(" native "),
        "focus loss cancels a pending hold"
    );
    tui.send(&format!("\x1b[I{NORMAL_RELEASE}"));

    let mut repeat = Tui::start(&home, &["--profile", "repeat"]);
    repeat.prompt();
    repeat.send(NORMAL_KEY);
    thread::sleep(Duration::from_millis(400));
    // A held key repeats until release, not just twice. Keep sending until
    // the panel opens so a single busy-runner scheduling gap cannot end the
    // simulated hold before its threshold.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !repeat.text().contains(" native ") && Instant::now() < deadline {
        repeat.send(NORMAL_KEY);
    }
    repeat.wait("legacy hold opens navigation during auto-repeat", |tui| {
        tui.text().contains(" native ")
    });
    repeat.send(PANEL_KEY);
    repeat.view();

    // Live session decoration overrides all profiles, including precise holds.
    home.write(
        &home.decoration(1),
        "gestures double-escape-ms=0 hold-escape-ms=0",
    );
    tui.send(&format!(
        "{NORMAL_KEY}{NORMAL_RELEASE}{NORMAL_KEY}{NORMAL_RELEASE}"
    ));
    assert!(!tui.text().contains(" native "));
    tui.send(NORMAL_KEY);
    thread::sleep(Duration::from_millis(750));
    assert!(!tui.text().contains(" native "));
    tui.send(NORMAL_RELEASE);
    tui.detach(PANEL_KEY);
    quiet.detach(PANEL_KEY);
    repeat.detach(PANEL_KEY);
}

#[test]
fn slash_search_is_live_then_frozen_across_sessions_without_affecting_other_clients() {
    let home = Home::new("search");
    home.write(&home.global(), r#"
        session alpha id=1 {
            terminal 1 command="/bin/sh"
            terminal 2 command="/bin/sh"
            workspace local { window editor { pane console terminal=1; pane notes terminal=2 } }
        }
        session beta id=2 {
            terminal 1 command="/bin/sh"
            terminal 2 command="/bin/sh"
            workspace project { window target { pane remote-one terminal=1; pane remote-two terminal=2 } }
        }
    "#);
    let mut tui = Tui::start(&home, &["attach", "alpha"]);
    tui.prompt();
    let mut watcher = Tui::start(&home, &["attach", "alpha"]);
    watcher.prompt();
    tui.send("printf '\\033[21;1Horiginal-%s\\n' $((40+2))\r");
    tui.text_is("original-42");
    tui.send(&format!("{PANEL_KEY}/"));
    tui.text_is("1/4 panes");
    assert!(
        tui.rows()
            .iter()
            .skip(ROWS as usize / 2)
            .any(|row| row.contains("original-42"))
    );
    tui.send("reote\x1b[H\x1b[C\x1b[C\x1b[200~m\x1b[201~\x1b[F");
    tui.text_is("1/2 panes");
    tui.send("z");
    tui.text_is("No matching panes");
    tui.send("\x7f");
    tui.text_is("1/2 panes");
    assert!(!watcher.text().contains(" native ") && !watcher.text().contains("Search /"));
    tui.send("\r");
    tui.text_is("Search / remote");
    let old = home.read(2);
    assert!(old.contains("pane remote-two terminal=2"), "{old}");
    home.write(
        &home.session(2),
        &old.replace(
            "pane remote-two terminal=2",
            "pane remote-two terminal=2\n            pane remote-new terminal=1",
        ),
    );
    home.wait("new matching pane", || home.read(2).contains("remote-new"));
    thread::sleep(Duration::from_millis(350));
    assert!(
        tui.text().contains("1/2 panes"),
        "a frozen list must not acquire a new match"
    );
    tui.send("j");
    tui.text_is("2/2 panes");
    tui.send("\r");
    tui.prompt();
    home.wait("search enters foreign session", || {
        fs::read_to_string(home.global())
            .unwrap()
            .contains("client 1 session=2")
    });
    assert!(!watcher.text().contains(" native "));
    assert!(home.read(2).contains("active=2"));
    tui.send(&format!("{PANEL_KEY}r/"));
    tui.text_is("Rename:");
    assert!(!tui.text().contains("Search /"));
    tui.send("\x1b");
    tui.text_is(" native ");
    tui.send("]/");
    tui.text_is("1/5 panes");
    // Query paste is literal, not a navigation operation, in fs too.
    tui.send("\x1b[200~remote-two\x1b[201~");
    tui.text_is("1/1 panes");
    tui.send("\x1b");
    tui.text_is(" native ");
    tui.send("\x1b");
    tui.prompt();
    tui.detach(PANEL_KEY);
    watcher.detach(PANEL_KEY);
}

#[test]
fn prototype_welcome_runs_for_creation_not_attach_and_skips_a_bad_script() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new("activities");
    home.write(
        &home.config().join("profiles/work.kdl"),
        "keys { panel ctrl-g }",
    );
    let script = home.dir.join("created.sh");
    home.write(&script, "#!/bin/sh\nprintf '%s %s %s %s\\n' \"$NUI_YALIJ_SESSION\" \"$NUI_YALIJ_PANE\" \"$NUI_YALIJ_TERMINAL\" \"$NUI_YALIJ_CONFIG\" >> \"$NUI_YALIJ_STATE.calls\"\n");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    home.write(&home.global(), "catalog version=1 { activities { activity Greet builtin=welcome; activity Broken script=missing; activity Track script=created.sh; on pane-created { run Broken; run Track; run Greet } } }");
    let mut tui = Tui::start(&home, &["--profile", "work", "attach", "main"]);
    tui.prompt();
    tui.text_is("Ctrl+G Panel");
    tui.text_is("Activity: Greet");
    tui.text_is("Glossary");
    let calls = || fs::read_to_string(home.dir.join("global.kdl.calls")).unwrap_or_default();
    home.wait("one creation", || calls().lines().count() == 1);
    assert!(
        calls()
            .trim_end()
            .ends_with(&format!(" 1 {}", home.config().display()))
    );
    let global = fs::read_to_string(home.global()).unwrap();
    assert!(
        global.contains("script=missing")
            && global.contains("message ")
            && global.contains("missing:"),
        "{global}"
    );
    let other = Tui::start(&home, &["attach", "main"]);
    other.prompt();
    assert!(!other.text().contains("type to dismiss"));
    tui.send("\x07anew\r\r");
    tui.text_is("Activity: Greet");
    other.text_is(if cfg!(target_os = "macos") {
        "Ctrl+Alt+Cmd+Space Panel"
    } else {
        "Ctrl+Alt+Super+Space Panel"
    });
    home.wait("two creations", || calls().lines().count() == 2);
    assert_ne!(calls().lines().next(), calls().lines().nth(1));
}

#[test]
fn navigation_tabs_keep_their_own_cursors_and_share_cut_and_copy() {
    let home = Home::new("navigation-tabs");
    home.write(&home.global(), r#"session main {
        terminal 1 command="/bin/sh"; terminal 2 command="/bin/sh"; terminal 3 command="/bin/sh"
        workspace work { window source { pane move-me terminal=1; pane stays terminal=2 }; window dest { pane here terminal=3 } }
    }"#);
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    let pid = home.pid(1, 1);
    tui.send(&format!("{PANEL_KEY}dt"));
    tui.text_is(" Tab 2 ");
    tui.send("hjlp");
    home.wait("same pane moves to the destination window", || {
        home.read(1).contains("window dest active=2")
    });
    assert_eq!(home.pid(1, 1), pid);

    tui.send("j{");
    tui.text_is("main › work › source › stays");
    tui.send("}");
    tui.text_is("main › work › dest › move-me");
    tui.send("y{p");
    home.wait("other tab can paste the shared copy", || {
        home.pane_terminals(1).len() == 4
    });
    assert_eq!(home.pid(1, 1), pid);

    tui.send("rparked");
    tui.text_is("Rename:");
    tui.text_is("parked");
    tui.send("\x1b[1;3C");
    tui.wait("the other tab does not inherit the prompt", |t| {
        !t.text().contains("Rename:") && t.text().contains("main › work › dest › move-me")
    });
    tui.send("\x1b[1;3D");
    tui.text_is("parked");
    tui.send("\x1b");

    tui.send(PANEL_KEY);
    tui.view();
    tui.send(PANEL_KEY);
    tui.text_is(" Tab 2 ");
    tui.text_is("main › work › source › stays");
    tui.send("T");
    tui.wait("close the first tab and keep the second cursor", |t| {
        !t.text().contains(" Tab 2 ") && t.text().contains("main › work › dest › move-me")
    });
}

#[test]
fn prototype_native_shelf_and_visits_order() {
    let home = Home::new("shelf");
    home.write(&home.global(),r#"session main {
        terminal 1 command="/bin/sh"; terminal 2 command="/bin/sh"; terminal 3 command="/bin/sh"
        workspace { window left { pane one terminal=1; pane two terminal=2 }; window right { pane three terminal=3 } }
    }"#);
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    let pid = home.pid(1, 1);
    let catalog = || fs::read_to_string(home.global()).unwrap_or_default();
    tui.send(&format!("{PANEL_KEY}d"));
    home.wait("cut mark", || catalog().contains("shelf cut level=pane"));
    tui.send("hjp");
    home.wait("moved, not restarted", || {
        !catalog().contains("shelf cut") && home.read(1).contains("window right active=2")
    });
    assert_eq!(home.pid(1, 1), pid);
    tui.send("yp");
    home.wait("new independent pane terminals", || {
        let ids = home.pane_terminals(1);
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        unique.len() == 5 && ids.into_iter().all(|id| home.pid(1, id).is_some())
    });
    tui.send("\x1b");
    tui.text_is(" native ");
    tui.send("\x1b[H");
    home.wait("workspace jump", || catalog().contains("focus=workspace"));
    tui.send("\x1b[F");
    home.wait("pane jump", || catalog().contains("focus=pane"));
    tui.send("k\r");
    tui.view();
    tui.send("echo here\r");
    let before = home.pane_terminals(1);
    tui.send(BOTTOM_KEY);
    tui.text_is("▸ bottom");
    assert!(tui.rows().iter().skip(15).any(|s| s.contains("▸ bottom")));
    let visits = || {
        let d: kdl::KdlDocument = catalog().parse().unwrap();
        d.get("catalog")
            .unwrap()
            .children()
            .unwrap()
            .get("client")
            .unwrap()
            .children()
            .unwrap()
            .get("visits")
            .unwrap()
            .children()
            .unwrap()
            .nodes()
            .iter()
            .map(|n| n.get(0).unwrap().as_integer().unwrap())
            .collect::<Vec<_>>()
    };
    let order = visits();
    assert!(order.len() >= 2, "{order:?}");
    tui.send("J");
    assert_eq!(visits()[1], order[0]);
    assert_eq!(before, home.pane_terminals(1));
    tui.send("\x1b");
    tui.view();
}

#[test]
fn name_prompts_edit_in_the_middle_and_move_the_visible_cursor() {
    let home = Home::new("prompt-caret");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(&format!("{PANEL_KEY}r\x15abcd"));
    tui.text_is("abcd");
    // The pane label can change when the foreground program is first
    // observed. Measure the caret relative to its current prompt.
    let caret = |t: &Tui| {
        let screen = t.screen.lock().unwrap();
        let cursor = screen.screen().cursor_position();
        screen
            .screen()
            .rows(0, COLS)
            .enumerate()
            .find_map(|(y, row)| {
                let (before, _) = row.split_once("abcd")?;
                (cursor.0 == y as u16).then(|| cursor.1.saturating_sub(before.width() as u16))
            })
    };
    tui.wait("cursor at the end of the prompt", |t| caret(t) == Some(4));
    tui.send("\x1b[D\x1b[D");
    tui.wait("cursor moved two cells left", |t| caret(t) == Some(2));
    tui.send("\x1b[3~\x1b[200~é!\x1b[201~\x1b[1;7D<\x1b[1;7C>\r");
    home.wait("edited name saved", || home.read(1).contains("<abé!d>"));
    tui.send("afrst\x1b[H\x1b[Ci\r");
    home.wait("create uses the same input", || {
        home.read(1).contains("first")
    });
}

#[test]
fn four_sides_stack_and_keep_session_tabs_alive_when_hidden() {
    let home = Home::new("container-shells");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let mut watcher = Tui::start(&home, &[]);
    watcher.prompt();

    tui.send(&format!("{LEFT_KEY}{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.send("saved=left; printf 'LEFT_%s\\n' READY\r");
    tui.text_is("LEFT_READY");
    tui.send(LEFT_KEY);
    tui.wait("left container hidden", |t| !t.text().contains("▸ left"));
    watcher.send(LEFT_KEY);
    watcher.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    watcher.text_is("LEFT_READY");
    watcher.send(LEFT_KEY);
    tui.send(LEFT_KEY);
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.text_is("LEFT_READY");
    tui.send(NORMAL_KEY);
    tui.text_is("▸ left · Ctrl+Alt+I: insert");
    tui.send(&format!("{LEFT_KEY}{LEFT_KEY}"));
    tui.text_is("▸ left · Ctrl+Alt+I: insert");

    tui.send(&format!("{RIGHT_KEY}{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.text_is("▸ right · Ctrl+Alt+Backspace: normal");
    tui.send("printf 'RIGHT_%s\\n' \"\x24{saved:-fresh}\"\r");
    tui.text_is("RIGHT_fresh");
    tui.send(&NORMAL_KEY.repeat(2));
    tui.text_is("▸ top");
    let catalog = || fs::read_to_string(home.global()).unwrap();
    home.wait("double chord preserves both side panels", || {
        catalog().contains("overlays left right top")
    });

    tui.send(BOTTOM_KEY);
    tui.text_is("▸ bottom");
    tui.send(&NORMAL_KEY.repeat(2));
    home.wait("double chord raises existing navigation", || {
        catalog().contains("overlays left right bottom top")
    });
    tui.send(TOP_KEY);
    tui.text_is("▸ bottom");
    tui.send(&format!("{LEFT_KEY}{INSERT_KEY}"));
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.send("printf 'STILL_%s\\n' \"$saved\"\r");
    tui.text_is("STILL_left");
    tui.send("exit\r");
    tui.text_is("exited · enter: restart");
    assert!(!watcher.text().contains("STILL_left"));
    assert!(!watcher.text().contains("▸ left"));
    home.wait("exit is saved for the tab", || {
        home.read(1).contains("status=exited")
    });
    tui.send("\r");
    tui.send("printf 'FRESH_%s\\n' \"\x24{saved:-process}\"\r");
    tui.text_is("FRESH_process");
}

#[test]
fn container_tabs_edit_and_follow_the_main_pane_after_restart() {
    let home = Home::new("container-tabs");
    let a = home.dir.join("alpha-cwd");
    let b = home.dir.join("beta-cwd");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    home.write(
        &home.global(),
        &format!(
            r#"
        session main {{
            terminal 1 command="/bin/sh" cwd={a:?}
            terminal 2 command="/bin/sh" cwd={b:?}
            workspace {{ window {{ pane alpha terminal=1; pane beta terminal=2 }} }}
        }}
    "#
        ),
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(&format!("{LEFT_KEY}{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.send("printf 'ROOT_%s\\n' \"$PWD\"\r");
    tui.text_is("ROOT_/");
    tui.send(NORMAL_KEY);
    tui.send("\t\taA-build\r");
    tui.text_is("terminal-1  A-build");
    tui.send("K");
    tui.text_is("A-build  terminal-1");
    tui.send("d]p");
    tui.text_is("terminal-1  A-build");
    tui.send("r\x15A-console\r");
    tui.text_is("terminal-1  A-console");
    tui.send("[x\r");
    home.wait("only the chosen local tab was removed", || {
        home.read(1).matches("tab terminal-1").count() == 1
    });
    tui.send(INSERT_KEY);
    tui.send("saved=alpha; printf 'LOCAL_%s\\n' \"\x24{PWD##*/}\"\r");
    tui.text_is("LOCAL_alpha-cwd");
    tui.send(&format!("{LEFT_KEY}{DIRECT_NAV}"));
    tui.text_is(" native ");
    tui.send("j\r");
    tui.view();
    tui.send(LEFT_KEY);
    tui.text_is("▸ left · Ctrl+Alt+I: insert");
    assert!(!tui.text().contains("A-console"));
    tui.send(INSERT_KEY);
    tui.send("printf 'LOCAL_%s-%s\\n' \"\x24{PWD##*/}\" \"\x24{saved:-fresh}\"\r");
    tui.text_is("LOCAL_beta-cwd-fresh");

    tui.send(&format!("{LEFT_KEY}{DIRECT_NAV}"));
    tui.text_is(" native ");
    tui.send("k\r");
    tui.view();
    tui.send(LEFT_KEY);
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.text_is("A-console");
    tui.send("printf 'KEPT_%s\\n' \"$saved\"\r");
    tui.text_is("KEPT_alpha");
    home.stop();
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(LEFT_KEY);
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.text_is("A-console");
    tui.send("printf 'RESTARTED_%s\\n' \"\x24{PWD##*/}\"\r");
    tui.text_is("RESTARTED_alpha-cwd");
}

#[test]
fn global_search_shows_three_columns_and_opens_a_pane_from_retained_output() {
    let home = Home::new("global-search");
    let cwd = home.dir.join("scout-location");
    fs::create_dir(&cwd).unwrap();
    home.write(
        &home.global(),
        &format!(
            r#"
        session main {{
            terminal 1 command="/bin/sh" cwd={cwd:?}
            terminal 2 command="/bin/sh"
            workspace {{ window {{ pane source terminal=1; pane scout-name terminal=2 }} }}
        }}
        session elsewhere {{
            terminal 1 command="/bin/sh"
            workspace {{ window {{ pane far-terminal terminal=1 }} }}
        }}
    "#
        ),
    );
    let mut tui = Tui::start(&home, &["attach", "main"]);
    let mut other = Tui::start(&home, &["attach", "elsewhere"]);
    tui.prompt();
    other.prompt();
    other.send("printf 'retained-%s\\n' scout; seq 1 60\r");
    other.wait("output has scrolled off the screen", |t| {
        t.rows().iter().any(|r| r == "60") && !t.text().contains("retained-scout")
    });

    tui.send(SEARCH_KEY);
    tui.text_is("Pane search");
    tui.send("\tj");
    tui.wait("j selects the second name", |t| {
        t.rows()
            .iter()
            .any(|r| r.contains("Preview") && r.contains("scout-name"))
    });
    tui.send("k");
    tui.wait("k selects the first name", |t| {
        t.rows()
            .iter()
            .any(|r| r.contains("Preview") && r.contains("source"))
    });
    tui.send("\tscout\t");
    for title in ["Name · 1", "Location · 1", "Content · 1"] {
        tui.text_is(title);
    }
    tui.send("l");
    tui.wait("location preview", |t| {
        t.rows()
            .iter()
            .any(|r| r.contains("Preview") && r.contains("source"))
    });
    tui.send("l");
    tui.wait("history result preview", |t| {
        t.rows()
            .iter()
            .any(|r| r.contains("Preview") && r.contains("far-terminal"))
    });
    tui.text_is("retained-scout");
    tui.send("h");
    tui.wait("h moves back a column", |t| {
        t.rows()
            .iter()
            .any(|r| r.contains("Preview") && r.contains("source"))
    });
    tui.send("l\r");
    tui.wait("search portal closes the popup", |t| {
        !t.text().contains("Pane search")
    });
    tui.send("printf 'PORTAL_%s\\n' FAR\r");
    other.text_is("PORTAL_FAR");
}

#[test]
fn search_portals_shared_tabs_over_the_origin_and_local_tabs_over_their_pane() {
    let home = Home::new("tab-portals");
    home.write(
        &home.global(),
        r#"
        session main {
            terminal 1 command="/bin/sh"
            terminal 2 command="/bin/sh"
            workspace { window { pane alpha terminal=1; pane beta terminal=2 } }
        }
    "#,
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(&format!("{LEFT_KEY}\tr\x15source-local\r{INSERT_KEY}"));
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.send("saved=private; printf 'LOCAL_%s\\n' READY\r");
    tui.text_is("LOCAL_READY");
    tui.send(&format!(
        "{LEFT_KEY}{RIGHT_KEY}{PREVIOUS_ROW}r\x15shared-runner\r{INSERT_KEY}"
    ));
    tui.text_is("▸ right · Ctrl+Alt+Backspace: normal");
    tui.send("saved=shared; printf 'GLOBAL_%s\\n' READY\r");
    tui.text_is("GLOBAL_READY");
    tui.send(&format!("{RIGHT_KEY}{DIRECT_NAV}"));
    tui.text_is(" native ");
    tui.send("j\r");
    tui.view();
    home.wait("beta is active", || {
        home.read(1).contains("window active=2")
    });

    let mut other = Tui::start(&home, &[]);
    other.prompt();
    tui.send(SEARCH_KEY);
    tui.text_is("Pane search");
    tui.send("shared-runner");
    other.send(DIRECT_NAV);
    other.text_is(" native ");
    other.send("k\r");
    home.wait("another viewer activates alpha", || {
        !home.read(1).contains("window active=2")
    });
    tui.send("\r");
    tui.text_is("▸ right · Ctrl+Alt+Backspace: normal");
    tui.text_is("GLOBAL_READY");
    home.wait("the shared tab opens over the original beta pane", || {
        home.read(1).contains("window active=2")
    });

    tui.send(SEARCH_KEY);
    tui.text_is("Pane search");
    tui.send("source-local\r");
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.text_is("LOCAL_READY");
    home.wait("the local tab selects its alpha pane", || {
        !home.read(1).contains("window active=2")
    });
    tui.send("printf 'TAB_%s\\n' \"$saved\"\r");
    tui.text_is("TAB_private");
}

#[test]
fn settings_editor_is_fullscreen_private_and_only_applies_valid_saves() {
    let home = Home::new("fullscreen-config");
    let editor = home.dir.join("test-editor");
    home.write(
        &editor,
        r#"#!/bin/sh
printf 'CONFIG EDITOR: '
stty size
head -n 1 "$1"
IFS= read -r choice
case "$choice" in
  good) printf '\nkeys { panel f1 }\n' >> "$1" ;;
  bad) printf '\nkeys {\n' >> "$1" ;;
esac
"#,
    );
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o700)).unwrap();
    home.write(
        &home.config().join("decoration.kdl"),
        &format!("editor \"{}\"\n", editor.display()),
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let observer = Tui::start(&home, &[]);
    observer.prompt();

    tui.send(&format!("{TOP_KEY}{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.text_is("Ctrl+Alt+Backspace: normal");
    tui.send(CONFIG_KEY);
    tui.text_is("CONFIG EDITOR: 30 110");
    tui.text_is("editor \"");
    assert!(!tui.text().contains("Ctrl+Alt+Backspace: normal"));
    assert!(!observer.text().contains("CONFIG EDITOR"));
    tui.send(SEARCH_KEY);
    tui.text_is("Pane search");
    tui.send("not-a-pane");
    tui.send("\x1b");
    tui.wait("search returns to the editor", |t| {
        t.text().contains("CONFIG EDITOR: 30 110") && !t.text().contains("Pane search")
    });
    tui.send(&format!("{PASSTHROUGH_KEY}good\r{PASSTHROUGH_KEY}"));
    tui.text_is("Ctrl+Alt+Backspace: normal");
    let history = home.config().join("decoration.kdl.history");
    assert!(
        fs::read_to_string(history.join("00000002.kdl"))
            .unwrap()
            .contains("panel f1")
    );

    tui.send(CONFIG_KEY);
    tui.text_is("CONFIG EDITOR: 30 110");
    tui.send("bad\r");
    tui.text_is("Config unchanged");
    assert!(!history.join("00000003.kdl").exists());
    tui.send(TOP_KEY);
    tui.wait("container closed", |t| {
        !t.text().contains("Ctrl+Alt+Backspace: normal")
    });
    tui.send("\x1bOP");
    tui.text_is("Ctrl+Alt+Backspace: normal");
}

fn shell_editor_alias(shell: &Path, startup_path: &str, startup: &str) {
    // The path and arguments contain characters that must never be treated as code.
    let mut home = Home::new(&format!(
        "shell-editor-{} a'# b",
        shell.file_name().unwrap().to_string_lossy()
    ));
    home.shell = shell.to_str().unwrap().into();
    home.write(&home.dir.join(startup_path), startup);
    home.write(
        &home.global(),
        r#"session main { terminal 1 command="/bin/sh"; workspace { window { pane terminal=1 } } }"#,
    );
    home.write(
        &home.dir.join("test-editor"),
        r#"test "$#" -eq 2 && test -f "$2" || exit 1
printf 'ALIAS EDITOR: %s\n' "$1"
IFS= read -r choice
if [ "$choice" = save ]; then
    printf '\nkeys { panel f1 }\n' >> "$2"
fi
"#,
    );
    let decoration = home.config().join("decoration.kdl");
    home.write(
        &decoration,
        r#"editor "lazyvim" "two words ; $HOME '#" shell=#true"#,
    );
    let started = home.dir.join("editor-shell-started");
    home.ok(&["config", "check"]);
    assert!(!started.exists());

    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    assert!(!started.exists());
    tui.send(CONFIG_KEY);
    tui.text_is("ALIAS EDITOR: two words ; $HOME '#");
    assert!(started.exists());
    tui.send("save\r");
    tui.prompt();
    let revision = home.config().join("decoration.kdl.history/00000002.kdl");
    home.wait("settings from the alias are accepted", || {
        fs::read_to_string(&revision).is_ok_and(|text| text.contains("panel f1"))
    });

    home.write(&decoration, r#"editor "missing-lvim" shell=#true"#);
    home.ok(&["reload"]);
    tui.send(CONFIG_KEY);
    tui.text_is("check your shell config");
    assert!(
        fs::read_dir(home.config().join(".edits"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn settings_editor_can_use_a_bash_alias() {
    shell_editor_alias(
        Path::new("/bin/bash"),
        ".bashrc",
        r#"printf 'started\n' >> "$HOME/editor-shell-started"
alias lazyvim='/bin/sh "$HOME/test-editor"'
"#,
    );
}

#[test]
fn settings_editor_can_use_a_nushell_alias() {
    // The release checks install Nushell. Cargo-only runs need not have it.
    let search = std::env::var_os("PATH").unwrap_or_default();
    if let Some(nu) = std::env::split_paths(&search)
        .map(|dir| dir.join("nu"))
        .find(|path| path.is_absolute() && path.is_file())
    {
        shell_editor_alias(
            &nu,
            "xdg-config/nushell/config.nu",
            r#"'started' | save --append ($env.HOME | path join editor-shell-started)
alias lazyvim = ^/bin/sh ($env.HOME | path join test-editor)
"#,
        );
    }
}

#[test]
fn direct_surfaces_work_without_any_navigation_containers() {
    let home = Home::new("direct-surfaces");
    home.write(
        &home.global(),
        "catalog version=1 { containers { container left edge=left width=35 } }",
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(DIRECT_NAV);
    tui.text_is(" native ");
    assert!(tui.rows()[0].contains(" native "));
    assert!(!tui.text().contains(" Global "));
    tui.send(DIRECT_FILES);
    tui.wait("file tree picked", |t| t.rows()[0].contains(" fs "));
    tui.send(DIRECT_LIST);
    tui.text_is("fs · asc · 1/1 panes");
    tui.send("hl]");
    tui.text_is("workspace + window · asc · 1/1 panes");
    tui.send("[");
    tui.text_is("fs · desc · 1/1 frames");
    tui.send(DIRECT_VISITS);
    tui.text_is(" visits ");
    tui.send("\r");
    tui.wait("visits closed", |t| !t.text().contains(" visits "));
    tui.send(DIRECT_NAV);
    tui.text_is(" native ");
    tui.send("\x1b");
    tui.view();
    tui.prompt();
}

#[test]
fn the_surface_shortcut_follows_navigation_and_can_be_rebound() {
    let home = Home::new("relocated-navigation");
    home.write(
        &home.global(),
        r#"
        catalog version=1 {
            containers {
                container navigator edge=right width=60 shows=navigation
                container left edge=left width=40
            }
        }
    "#,
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(PANEL_KEY);
    tui.text_is("▸ navigator");
    home.write(
        &home.config().join("decoration.kdl"),
        r#"keys { panel f1; "container:navigator" f2 }"#,
    );
    home.ok(&["reload"]);

    tui.send("\x1bOP");
    tui.view();
    tui.send(&format!("\x1bOQ{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.text_is("▸ navigator · Ctrl+Alt+Backspace: normal");
    tui.send("\x1bOP");
    tui.wait("navigator hidden", |t| !t.text().contains("▸ navigator"));
    tui.send("\x1bOP");
    tui.text_is("▸ navigator · Ctrl+Alt+Backspace: normal");
    tui.send(LEFT_KEY);
    tui.text_is("▸ left");
    tui.send(&format!(
        "{NORMAL_KEY}{NORMAL_RELEASE}{NORMAL_KEY}{NORMAL_RELEASE}"
    ));
    tui.text_is("▸ navigator · Ctrl+Alt+Backspace: normal");
    tui.text_is("· left");
    tui.send(NORMAL_KEY);
    tui.text_is("▸ navigator · Ctrl+Alt+I: insert");
    tui.send("\t");
    tui.text_is(" native ");
}

#[test]
fn containers_route_to_the_last_focused_one_without_closing_the_others() {
    let home = Home::new("containers");
    home.write(
        &home.config().join("decoration.kdl"),
        r#"keys { "container:extra" f2 }"#,
    );
    home.write(&home.global(), "catalog version=1 { containers { container top edge=top height=50 shows=navigation; container bottom edge=bottom height=35 shows=visits; container extra edge=bottom height=35 shows=visits border=#true } }");
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    let observer = Tui::start(&home, &["attach", "main"]);
    observer.prompt();
    let catalog = || fs::read_to_string(home.global()).unwrap();
    // Visits first: it must neither swallow the navigation toggle nor leave focus behind.
    tui.send(&format!("{BOTTOM_KEY}{PANEL_KEY}"));
    tui.text_is("▸ top");
    tui.text_is("· bottom");
    // A drawer: the title on top, one heavy line facing the terminal.
    let line = |t: &Tui| t.rows()[ROWS as usize / 2 - 1].clone();
    assert!(tui.rows()[0].starts_with(" ▸ top"));
    assert!(line(&tui).starts_with('━'));
    for (start, end) in [
        ("\x01", "\x05"),
        ("\x1b[1;7D", "\x1b[1;7C"),
        ("\x1b[57356u", "\x1b[57357u"),
    ] {
        tui.send(start);
        home.wait("StartLine focuses workspace", || {
            catalog().contains("focus=workspace")
        });
        tui.send(end);
        home.wait("EndLine focuses pane", || catalog().contains("focus=pane"));
    }
    // Switching the front container preserves a pending rename and routes paste to it only when focused.
    tui.send(&format!("r{BOTTOM_KEY}"));
    tui.text_is("▸ bottom");
    tui.text_is("· top");
    assert!(line(&tui).starts_with('─') && !line(&tui).contains('━'));
    tui.send("\x1b[200~should-not-type\x1b[201~");
    tui.send(&format!("{PANEL_KEY}\x1b[200~-kept\x1b[201~\r"));
    home.wait("paste reached the restored rename", || {
        home.read(1).contains("-kept")
    });
    assert!(!home.read(1).contains("should-not-type"));
    // A named placement of the same surface has its own visibility and border.
    tui.send("\x1bOQ");
    tui.text_is("▸ extra");
    assert!(!tui.text().contains("· bottom"));
    assert!(tui.rows().iter().any(|r| r.starts_with("━ ▸ extra")));
    tui.send("\x1bOQ");
    tui.text_is("▸ top");
    tui.text_is("· bottom");
    assert!(!observer.text().contains("bottom "));
    tui.send(PANEL_KEY);
    tui.text_is("▸ bottom");
    tui.view();
    tui.send(&format!("{PANEL_KEY}{BOTTOM_KEY}\r"));
    // Frames in between can show navigation alone or both, so wait for the last.
    tui.wait("visits closed in front of navigation", |t| {
        let text = t.text();
        text.contains("▸ top") && !text.contains("▸ bottom") && !text.contains("· bottom")
    });
    tui.send("\x1b");
    tui.view();
}

#[test]
fn shared_panes_keep_separate_scroll_positions_for_each_viewer() {
    let home = Home::new("pane-scrollback");
    home.write(
        &home.global(),
        r#"
        session main {
            terminal 1 command="/bin/sh"
            terminal 2 command="/bin/sh"
            workspace { window { pane alpha terminal=1; pane beta terminal=2 } }
        }
    "#,
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let mut observer = Tui::start(&home, &[]);
    observer.prompt();
    tui.send("i=1; while [ $i -le 90 ]; do printf 'alpha-%03d\\n' \"$i\"; i=$((i+1)); done; printf 'A-LIVE-%d\\n' 123\r");
    observer.text_is("A-LIVE-123");
    tui.text_is("A-LIVE-123");
    let alpha = |t: &Tui| {
        t.rows()[2]
            .trim()
            .strip_prefix("alpha-")?
            .parse::<u32>()
            .ok()
    };
    let live = alpha(&tui).unwrap();
    let old = live - 36;
    tui.send(&"\x1b[<64;5;4M".repeat(12));
    tui.wait("twelve notches move exactly 36 rows", |t| {
        alpha(t) == Some(old)
    });
    assert!(!tui.text().contains("A-LIVE-123"));
    assert_eq!(alpha(&observer), Some(live));

    let outer_history = tui.history();
    observer.send("printf 'A-NEW-%d\\n' 456\r");
    observer.text_is("A-NEW-456");
    assert_eq!(alpha(&tui), Some(old));
    assert_eq!(
        tui.history(),
        outer_history,
        "don't scroll the outer terminal under a pinned view"
    );

    tui.send(DIRECT_NAV);
    tui.text_is(" native ");
    tui.send("j\r");
    tui.view();
    tui.prompt();
    tui.send("i=1; while [ $i -le 65 ]; do printf 'beta-%03d\\n' \"$i\"; i=$((i+1)); done; printf 'B-LIVE-%d\\n' 789\r");
    tui.text_is("B-LIVE-789");
    let beta = |t: &Tui| {
        t.rows()[2]
            .trim()
            .strip_prefix("beta-")?
            .parse::<u32>()
            .ok()
    };
    let beta_page = beta(&tui).unwrap() - u32::from(ROWS - 1);
    tui.send("\x1b[5;7~");
    tui.wait("Page Up uses the visible height", |t| {
        beta(t) == Some(beta_page)
    });

    tui.send(DIRECT_NAV);
    tui.text_is(" native ");
    tui.send("k\r");
    tui.wait("alpha returns to its bookmarked line", |t| {
        alpha(t) == Some(old) && !t.text().contains(" native ")
    });
    observer.text_is("A-NEW-456");
    tui.send("x");
    tui.text_is("A-NEW-456");
    tui.send(DIRECT_NAV);
    tui.text_is(" native ");
    tui.send("j\r");
    tui.wait("beta keeps its separate bookmark", |t| {
        beta(t) == Some(beta_page)
    });
    assert!(!tui.text().contains("B-LIVE-789"));
}

#[test]
fn short_viewer_scrolls_by_three_rows_even_across_the_history_boundary() {
    let home = Home::new("short-viewer");
    let mut owner = Tui::start(&home, &[]);
    owner.prompt();
    let mut viewer = Tui::start(&home, &[]);
    viewer.prompt();
    viewer.resize(10, COLS);
    let top = |t: &Tui| t.rows()[0].trim().parse::<u32>().ok();

    owner.send("printf '\\033[3J\\033[2J\\033[H'; seq 1 28\r");
    viewer.wait("live view of a taller screen with no history", |t| {
        top(t) == Some(20)
    });
    viewer.send("\x1b[<64;5;4M");
    viewer.wait("the wheel can reach earlier live rows", |t| {
        top(t) == Some(17)
    });
    viewer.send("\x1b[<65;5;4M");
    viewer.wait("back to live", |t| top(t) == Some(20));

    owner.send("printf '\\033[3J\\033[2J\\033[H'; seq 101 150\r");
    viewer.wait("live tail in the short view", |t| top(t) == Some(142));
    owner.wait("live tail in the tall view", |t| top(t) == Some(122));
    viewer.send("\x1b[5;7~");
    viewer.wait("one page is nine rows here", |t| top(t) == Some(133));
    for first in [130, 127, 124, 121, 118] {
        viewer.send("\x1b[<64;5;4M");
        viewer.wait("a three-row step", |t| top(t) == Some(first));
    }
    viewer.send("\x1b[<66;5;4M\x1b[<67;5;4M\x1b[<64;5;4m");
    assert_eq!(top(&viewer), Some(118));
    for first in [121, 124, 127, 130, 133] {
        viewer.send("\x1b[<65;5;4M");
        viewer.wait("a three-row step back", |t| top(t) == Some(first));
    }
    viewer.send("\x1b[6;7~");
    viewer.wait("back to the live tail", |t| top(t) == Some(142));
}

#[test]
fn container_shells_scroll_and_sessions_keep_the_sizes_containers_are_dragged_to() {
    let home = Home::new("container-drag");
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    // left: 35% of 110 columns, its line the 38th from top to bottom, with
    // the rules of the rows joined; shell output starts at column one
    let column = |t: &Tui, x: usize| {
        t.rows()
            .iter()
            .map(|r| r.chars().nth(x).unwrap_or(' '))
            .collect::<String>()
    };
    let line = |t: &Tui, x: usize| column(t, x).chars().filter(|c| "┃┨┫".contains(*c)).count();
    tui.send(&format!("{LEFT_KEY}{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.send("seq 1 100\r");
    let last = |t: &Tui| t.rows().iter().any(|r| r.starts_with("100 "));
    tui.wait("the shell's output", last);
    let top = |t: &Tui| t.rows()[2].split_whitespace().next()?.parse::<u32>().ok();
    let live = top(&tui).unwrap();
    tui.send(&"\x1b[<64;5;10M".repeat(4));
    tui.wait("the wheel looks back", |t| {
        top(t) == Some(live - 12) && !last(t)
    });
    tui.send("\x1b[<65;5;10M");
    tui.wait("three rows forward", |t| top(t) == Some(live - 9));
    tui.send("x");
    tui.wait("typing shows the screen again", |t| {
        top(t) == Some(live) && t.rows().iter().any(|r| r.starts_with("$ x"))
    });
    tui.send("\x15");
    // Hover advertises the grip. Dragging previews its position, while the
    // session keeps its old size until the button comes up.
    tui.wait("the grip", |t| line(t, 37) == ROWS as usize);
    tui.send("\x1b[<35;38;12M");
    tui.wait("resize pointer", |t| {
        t.raw().contains("\x1b]22;ew-resize\x07")
    });
    tui.send("\x1b[<0;38;12M\x1b[<32;55;12M");
    tui.wait("preview of width", |t| line(t, 54) == ROWS as usize);
    assert!(!home.read(1).contains("container left width=50"));
    tui.send("\x1b[<3;55;12M");
    home.wait("the session keeps the width", || {
        home.read(1).contains("container left width=50")
    });
    tui.wait("the container follows", |t| {
        line(t, 54) == ROWS as usize && line(t, 37) == 0
    });
    // another instance of the session opens it at that size
    let mut other = Tui::start(&home, &["attach", "main"]);
    other.prompt();
    other.send(LEFT_KEY);
    other.wait("the size of the session", |t| line(t, 54) == ROWS as usize);
    other.resize(18, COLS);
    let short = live + u32::from(ROWS - 18);
    other.wait("the shorter container has its own live crop", |t| {
        top(t) == Some(short)
    });
    other.send("\x1b[5;7~");
    other.wait(
        "Page Up uses the 14 visible rows instead of the taller shell",
        |t| top(t) == Some(short - 13),
    );
    assert_eq!(top(&tui), Some(live));
    // a program asking for the mouse gets the wheel, where it is inside
    tui.send("printf '\\033[?1000h\\033[?1006h'; cat\r");
    thread::sleep(Duration::from_millis(300));
    tui.send("\x1b[<64;5;10M");
    tui.text_is("^[[<64;5;8M");
}

#[test]
fn ls_all_is_a_navigation_view_and_an_independent_right_drawer() {
    let home = Home::new("ls-all");
    home.write(
        &home.global(),
        r#"session main {
        terminal 1 command="/bin/sh"; terminal 2 command="/bin/sh"
        workspace alpha { window build { pane one terminal=1 } }
        workspace beta { window test { pane two terminal=2 } }
    }"#,
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(&format!("{PANEL_KEY}]]"));
    tui.text_is("fs · asc · 1/2 panes");
    tui.send("hl]");
    tui.text_is("workspace + window · asc · 1/2 panes");
    tui.text_is("beta /test");
    tui.send("[");
    tui.text_is("fs · desc · 1/2 frames");
    tui.send(RIGHT_KEY);
    tui.text_is("▸ right");
    tui.text_is("fs · asc · 1/2 panes");
    tui.send("]j");
    tui.text_is("workspace + window · asc · 2/2 panes");
    tui.send("\r");
    tui.wait("the top cursor was not displaced", |t| {
        !t.text().contains("▸ right") && t.text().contains("fs · desc · 1/2 frames")
    });
    tui.send("]]");
    tui.text_is(" windows ");
    tui.send("\x1b");
    tui.view();
    tui.send("\x1b\x1c");
    tui.text_is("workspace + window · asc · 2/2 panes");
    tui.send("k\r");
    tui.wait("entered from fullscreen", |t| !t.text().contains("LsAll"));
    home.wait("first workspace active again", || {
        !home.read(1).contains("active=2")
    });
}

#[test]
fn split_focus_does_not_add_a_frame_visit() {
    let home = Home::new("frame-visits");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send(&format!(
        "{SPLIT_KEY}v{SPLIT_KEY}h{SPLIT_KEY}l{DIRECT_LIST}"
    ));
    tui.text_is("2/2 panes");
    tui.send("l");
    tui.text_is("1/1 frames");
    tui.send(&format!("{DIRECT_LIST}{BOTTOM_KEY}]"));
    tui.text_is("most-visited");
    tui.text_is("1/1 frames");
    tui.text_is("1×");
    tui.send("\r");
    tui.wait("returned to the last focused split member", |t| {
        t.rows()[0]
            .split_once('│')
            .is_some_and(|(_, right)| right.starts_with('▸'))
    });
}

#[test]
fn git_activity_draws_lazily_and_leaves_terminal_text_alone() {
    let home = Home::new("git-activity");
    let repo = home.dir.join("tree");
    home.write(&repo.join("tracked"), "new\n");
    home.write(&repo.join("loose"), "untracked\n");
    for args in [["init", "-q"], ["add", "tracked"]] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    home.write(
        &home.global(),
        &format!(
            r#"session main {{
        terminal 1 command="/bin/sh" cwd="{}"
        workspace {{ window {{ pane work terminal=1 }} }}
    }}"#,
            repo.display()
        ),
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.wait("equal staged and untracked portions", |t| {
        t.rows()[0].ends_with("━━━━━━━╍╍╍╍╍╍╍")
    });
    tui.send("printf '\\033[1;100Hkept-text\\r\\n'\r");
    tui.wait("the bar yields to live terminal output", |t| {
        let row = &t.rows()[0];
        row.contains("kept-text") && !row.contains('╍')
    });
    tui.send("cd ..\r");
    home.wait("directory updated", || !home.read(1).contains("/tree\""));
    tui.send("printf '\\033[2J\\033[H'\r");
    tui.wait("no stale repository bar", |t| {
        t.rows()[0].starts_with('$') && !t.rows()[0].contains('╍')
    });
}

#[test]
fn visits_preview_the_selected_pane_as_navigation_does() {
    let home = Home::new("visits-preview");
    home.write(
        &home.global(),
        r#"session main {
        terminal 1 command="/bin/sh"; terminal 2 command="/bin/sh"
        workspace { window first { pane one terminal=1 }; window second { pane two terminal=2 } }
    }"#,
    );
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    tui.send("echo first-marker\r");
    tui.text_is("first-marker");
    tui.send(PANEL_KEY);
    tui.text_is(" native ");
    tui.send("hj\r\r");
    tui.view();
    tui.send("echo second-marker\r");
    tui.text_is("second-marker");
    tui.send(BOTTOM_KEY);
    tui.text_is("▸ bottom");
    // One heavy line with the title faces the terminal; the rest is flush.
    let bottom = |t: &Tui| t.rows()[ROWS as usize - 10..].to_vec();
    tui.wait("the title on the line facing the terminal", |t| {
        bottom(t)[0].starts_with("━ ▸ bottom")
    });
    let right = |t: &Tui| {
        bottom(t)
            .iter()
            .map(|r| r.chars().skip(COLS as usize / 2 + 1).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    tui.wait("the preview of the selected visit", |t| {
        right(t).contains("second-marker")
            && bottom(t).iter().any(|row| row.contains(" 1/2 frames "))
    });
    tui.send("]");
    tui.text_is("most-visited");
    tui.wait("typing did not add pane visits", |t| {
        t.text().matches("1×").count() == 2
    });
    tui.send("]");
    tui.text_is("long-visited");
    tui.send("[");
    tui.text_is("most-visited");
    tui.send("[");
    tui.text_is("last-visited");
    tui.send("j");
    tui.wait("the preview follows the selection", |t| {
        right(t).contains("first-marker") && !right(t).contains("second-marker")
    });
    tui.send("\r");
    tui.wait("entered the selected visit", |t| {
        !t.text().contains("▸ bottom") && t.rows()[1].starts_with("first-marker")
    });
}

#[test]
fn prototype_vimcp_copies_cells_in_the_terminal_and_navigation() {
    let home = Home::new("vimcp");
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    tui.send("printf '\\033[2J\\033[Habcdef\\n012345\\n'\r");
    tui.wait("text at known cells", |t| t.rows()[0].starts_with("abcdef"));
    let visual = || {
        let d: kdl::KdlDocument = fs::read_to_string(home.global()).unwrap().parse().unwrap();
        d.get("catalog")
            .unwrap()
            .children()
            .unwrap()
            .get("client")
            .unwrap()
            .children()
            .unwrap()
            .get("vimcp")
            .cloned()
    };
    tui.send("\x1b[118;7u y");
    home.wait("screen entry and Space leave no selection", || {
        visual().is_some_and(|v| v.get("anchor-x").is_none() && v.get("block").is_none())
    });
    assert!(!tui.raw().contains("\x1b]52;c;"));
    tui.send("\x1b[118;2uljV\x03\x1b[99;9u");
    assert!(!tui.raw().contains("\x1b]52;c;"));
    tui.send("y");
    tui.wait("rectangle copied", |t| {
        t.raw().contains("\x1b]52;c;YWIKMDE=\x07")
    });
    tui.send("\x1b[100;7u");
    home.wait("Ctrl+Alt+D switches to linear selection", || {
        visual().is_some_and(|v| v.get("anchor-x").is_some() && v.get("block").is_none())
    });
    tui.send("vy");
    tui.wait("linear selection keeps the anchor when copied", |t| {
        t.raw().contains("\x1b]52;c;YWJjZGVmCjAx\x07")
    });
    tui.send("\x1b");
    home.wait("Escape clears selection only", || {
        visual().is_some_and(|v| v.get("anchor-x").is_none())
    });
    tui.send("\x1b[118;7u");
    home.wait("Ctrl+Alt+V starts a new rectangle here", || {
        visual().is_some_and(|v| {
            v.get("block").and_then(|b| b.as_bool()) == Some(true)
                && v.get("anchor-x").and_then(|n| n.as_integer()) == Some(2)
        })
    });
    tui.send("\x1b\x1b");
    home.wait("second Escape leaves Vimcp", || visual().is_none());
    tui.send("\x1b[118:86;8u");
    home.wait("shifted entry anchors a rectangle", || {
        visual().is_some_and(|v| v.get("anchor-x").is_some() && v.get("block").is_some())
    });
    tui.send("\x1b\x1b");
    home.wait("leave block copy", || visual().is_none());
    tui.send(PANEL_KEY);
    tui.text_is(" native ");
    let rows = tui.rows();
    let y = rows.iter().position(|r| r.contains(" native ")).unwrap();
    let x = rows[y].split_once("native").unwrap().0.chars().count() + 1;
    let y = y + 1;
    tui.send(TERMINAL_COPY);
    home.wait("navigation falls back to screen copy", || {
        visual().is_some()
    });
    tui.send(&format!(
        "\x1b[<0;{x};{y}M\x1b[<32;{end};{y}M\x1b[<0;{end};{y}m",
        end = x + 5
    ));
    tui.wait("mouse release auto-copies panel cells", |t| {
        t.raw().contains("\x1b]52;c;bmF0aXZl\x07")
    });
    tui.send("\x1b\x1b");
    home.wait("leave Vimcp over navigation", || visual().is_none());
    tui.text_is(" native ");
    tui.send("\x1b");
    tui.view();
}

#[test]
fn terminal_copy_reads_pane_and_focused_drawer_history_without_chrome() {
    let home = Home::new("terminal-copy");
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    let populate = |tui: &mut Tui, label: &str| {
        tui.send(&format!(
            "printf '\\033[3J\\033[2J\\033[H{label}\\n'; seq 1 80\r"
        ));
        tui.wait("marker has scrolled into terminal history", |t| {
            t.rows().iter().any(|r| r.starts_with("80")) && !t.text().contains(label)
        });
    };
    populate(&mut tui, "pane-history");
    tui.send(&format!("{TERMINAL_COPY}y{}", "\x1b[5;7~".repeat(4)));
    tui.wait("keyboard copy can move into pane history", |t| {
        t.rows()[0] == "pane-history"
    });
    assert!(tui.copied().is_none(), "entry must not anchor a selection");
    tui.send(&format!("v{}y", "l".repeat("pane-history".len() - 1)));
    tui.wait("copy the retained line", |t| {
        t.copied().as_deref() == Some("pane-history")
    });
    tui.send("\x1b\x1b");
    tui.wait("leaving copy restores live view", |t| {
        !t.text().contains("pane-history")
    });

    tui.send(&format!("{LEFT_KEY}{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    populate(&mut tui, "tab-history");
    tui.send(&format!(
        "{TERMINAL_COPY}{}v{}y",
        "\x1b[5;7~".repeat(4),
        "l".repeat("tab-history".len() - 1)
    ));
    tui.wait(
        "copy the focused tab output, not drawer chrome or the main pane",
        |t| t.rows()[2].starts_with("tab-history") && t.copied().as_deref() == Some("tab-history"),
    );
}

#[test]
fn pane_drag_scrolls_past_both_visible_edges_and_preserves_the_anchor() {
    let home = Home::new("drag-scroll");
    let mut tui = Tui::start(&home, &["attach", "main"]);
    tui.prompt();
    tui.send("printf '\\033[3J\\033[2J\\033[H'; seq 1 100\r");
    tui.wait("show the live end", |t| {
        let rows = t.rows();
        rows.iter().any(|r| r == "100") && rows.last().is_some_and(|r| r.starts_with('$'))
    });
    let top = |t: &Tui| t.rows()[0].trim().parse::<u32>().ok();
    let live = top(&tui).unwrap();
    tui.send(&format!("\x1b[<0;{COLS};5M\x1b[<32;1;1M"));
    tui.wait(
        "holding the top edge scrolls more than the first step",
        |t| top(t).is_some_and(|row| row <= live - 9),
    );
    tui.send("\x1b[<0;1;1m");
    let copied_rows = |t: &Tui| -> Option<Vec<u32>> {
        t.copied()?.lines().map(|line| line.parse().ok()).collect()
    };
    tui.wait(
        "selection reaches back to the original anchor and leaves the view scrolled",
        |t| {
            let Some(rows) = copied_rows(t) else {
                return false;
            };
            rows.first().copied() == top(t)
                && rows.last() == Some(&(live + 4))
                && rows.windows(2).all(|pair| pair[0] + 1 == pair[1])
        },
    );
    let pinned = top(&tui).unwrap();
    let outside = ROWS + 1;
    tui.send(&format!("\x1b[<0;1;4M\x1b[<32;{COLS};{outside}M"));
    tui.wait("dragging below the pane scrolls toward live output", |t| {
        top(t).is_some_and(|row| row >= pinned + 3)
    });
    tui.send(&format!("\x1b[<0;{COLS};{outside}m"));
    tui.wait(
        "downward selection includes rows beyond the old bottom",
        |t| {
            t.copied().is_some_and(|copied| {
                copied.lines().next().and_then(|line| line.parse().ok()) == Some(pinned + 3)
                    && copied
                        .lines()
                        .filter_map(|line| line.parse::<u32>().ok())
                        .any(|row| row >= pinned + u32::from(ROWS))
            })
        },
    );
}

#[test]
fn pane_drag_copies_the_screen_at_press_and_keeps_history_cells_intact() {
    let home = Home::new("mouse-copy");
    // Old starter files must work without edits. An explicit opt-out still
    // leaves scrolling and selection to the outer terminal.
    home.write(&home.config().join("decoration.kdl"), "mouse native\n");
    home.write(&home.config().join("profiles/outer.kdl"), "mouse outer\n");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.wait("mouse motion reports in a plain pane", |t| {
        t.raw().contains("\x1b[?1002h")
    });
    let mut owner = Tui::start(&home, &["--profile", "outer"]);
    owner.prompt();
    owner.wait("the outer terminal can keep its own mouse", |t| {
        t.raw().contains("\x1b[?1006l")
    });

    owner.send("printf '\\033[3J\\033[2J\\033[Habcdef\\n012345\\n'\r");
    tui.wait("known cells at the top", |t| {
        t.rows()[0].trim_end() == "abcdef"
    });
    let before = tui.history();
    tui.send("\x1b[<0;2;1M");
    owner.send(
        "i=1; while [ $i -le 80 ]; do printf '%03d%104sWXY\\n' \"$i\" ''; i=$((i+1)); done\r",
    );
    owner.wait("new output reaches the other viewer", |t| {
        t.rows()
            .iter()
            .any(|r| r.starts_with("080") && r.ends_with("WXY"))
    });
    assert_eq!(tui.rows()[0].trim_end(), "abcdef");
    assert_eq!(tui.history(), before);
    tui.send("\x1b[<32;3;2M\x1b[<0;3;2m");
    tui.wait("a drag copies the cells shown when it began", |t| {
        t.raw().contains("\x1b]52;c;YmNkZWYKMDEy\x07")
    });
    tui.wait("history export resumes", |t| {
        t.history()
            .iter()
            .any(|r| r.starts_with("030") && r.ends_with("WXY"))
    });

    tui.send("\x1b[5;7~");
    tui.wait("the first history row keeps its last columns", |t| {
        t.rows()[0].ends_with("WXY")
    });
    tui.send("\x1b[<0;108;1M\x1b[<32;109;1M\x1b[<0;111;1m");
    tui.wait(
        "a release over the edge still copies the last three cells",
        |t| t.raw().contains("\x1b]52;c;V1hZ\x07"),
    );
    tui.send("\x1b[6;7~");
    tui.wait("leaving the drag still allows scrolling", |t| {
        t.rows().iter().any(|r| r.starts_with("080"))
    });

    tui.send("\x1b[<0;2;1M\x1b[O");
    owner.send("printf 'finished-%d\\n' 123\r");
    tui.text_is("finished-123");
}

#[test]
fn launchers_send_queued_pi_and_noopi_notices_to_other_sessions() {
    let home = Home::new("agent-notices");
    for name in ["pi", "noopi"] {
        let path = home.dir.join("agents").join(name);
        home.write(
            &path,
            r#"#!/bin/sh
if [ "$1" = "--no-extensions" ]; then
    printf 'PLAIN_%s\n' "${0##*/}"
    exit 0
fi
[ "$1" = "-e" ] && [ -f "$2" ] && [ "$3" = "fixture" ] || exit 1
grep -q agent_settled "$2" || exit 1
[ "$NUI_YALIJ_AGENT" = "${0##*/}" ] || exit 1
printf '\033]777;nui-agent;%s;{"event":"pi-session","id":"notify-123456"}\007' "$NUI_YALIJ_AGENT"
printf '\033]777;nui-agent;%s;%s\007' "$NUI_YALIJ_AGENT" \
    '{"event":"settled","error":false,"user":"question-blue","answer":"answer-green"}'
"#,
        );
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut source = Tui::start(&home, &["attach", "work"]);
    source.prompt();
    let mut other = Tui::start(&home, &["attach", "other"]);
    other.prompt();
    other.send(&format!("{LEFT_KEY}{PANEL_KEY}"));
    other.text_is("▸ top");
    // Install no global extension. Resolve the real command from the live pane's path.
    source.send("PATH=\"$PATH:$HOME/agents\"; export PATH; pi --no-extensions\r");
    source.text_is("PLAIN_pi");
    assert!(!other.text().contains("pi · Info"));
    source.send("pi fixture; noopi fixture\r");
    source.wait("the completion notice leaves room for the badge", |t| {
        let rows = t.rows();
        rows[0].ends_with("[pi:…123456]") && rows[1].contains("pi · Info")
    });
    source.send(&format!("\x1b[<0;{COLS};1M\x1b[<0;{COLS};1m"));
    source.wait("near a notice, the badge still copies", |t| {
        t.copied().as_deref() == Some("notify-123456")
    });
    other.text_is("pi · Info");
    other.text_is("question-blue");
    other.text_is("answer-green");
    let click = "\x1b[<0;105;1M\x1b[<0;105;1m";
    other.send(click);
    home.wait("click attaches only this client to work", || {
        home.ok(&["list"])
            .lines()
            .any(|s| s.starts_with("work ") && s.ends_with("clients: 2"))
    });
    other.text_is("noopi · Info");
    other.send(click);
    other.wait("click clears the notice and containers", |t| {
        let text = t.text();
        !text.contains("noopi · Info") && !text.contains("▸ top") && !text.contains("▸ left")
    });
    assert!(
        !fs::read_to_string(home.global())
            .unwrap()
            .contains("question-blue")
    );
    assert!(!home.read(1).contains("answer-green"));

    // A dismissed toast still appears in the left drawer. Its row can
    // jump to the original live pane, without saving any excerpt to disk.
    other.send(LEFT_KEY);
    other.text_is("Notifications · 2");
    other.text_is("noopi · Info");
    other.send("k");
    other.text_is("question-blue");
    other.send("\r");
    other.wait("focus from the list closes the drawer", |t| {
        !t.text().contains("Notifications ·")
    });
}

#[test]
fn pi_launchers_consume_a_resume_uuid_as_the_session_not_a_message() {
    let home = Home::new("pi-resume");
    for name in ["pi", "noopi"] {
        let path = home.dir.join("agents").join(name);
        home.write(
            &path,
            r#"#!/bin/sh
[ "$1" = "-e" ] && [ "$2" = "$NUI_YALIJ_PI_EXTENSION" ] || exit 1
shift 2
printf '%s received %s: %s|%s|%s\n' "$NUI_YALIJ_AGENT" "$#" "$1" "$2" "$3"
"#,
        );
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let id = "12345000-1234-4321-8765-321fed686ac0";
    tui.send(&format!(
        "PATH=\"$PATH:$HOME/agents\"; export PATH; id={id}\r"
    ));
    tui.send("noopi --resume $id; pi -r $id 'actual prompt'\r");
    tui.text_is(&format!("noopi received 2: --session|{id}|"));
    tui.text_is(&format!("pi received 3: --session|{id}|actual prompt"));

    tui.send("noopi --resume; pi --resume 'tell me more'; noopi --resume -- $id\r");
    tui.text_is("noopi received 1: --resume||");
    tui.text_is("pi received 2: --resume|tell me more|");
    tui.text_is(&format!("noopi received 3: --resume|--|{id}"));
    tui.send("pi --resume 12345000-1234-4321-8765-nothex686ac0\r");
    tui.text_is("pi received 2: --resume|12345000-1234-4321-8765-nothex686ac0|");
}

#[test]
fn rex_pi_badge_keeps_clicks_and_hover_across_focus_changes_per_viewer() {
    let mut home = Home::new("rex-pi");
    home.write(&home.config().join("profiles/outer.kdl"), "mouse outer\n");
    let id = "12345000-1234-4321-8765-321fed686ac0";
    home.write(
        &home.global(),
        &format!(
            r#"
        session main id=1 {{
            terminal 1 command="/bin/sh"
            workspace {{ window {{ pane saved terminal=1 pi-command=pi pi-session="{id}" }} }}
        }}
    "#
        ),
    );
    // The server starts in Ghostty. Only the Rex viewer should opt in, even
    // when the first viewer inherited a parent block variable.
    home.env_overrides = vec![
        ("TERM_PROGRAM", "ghostty".into()),
        ("REX_BLOCK", "block:inherited".into()),
    ];
    let ghostty = Tui::start(&home, &[]);
    let label = "[pi:…686ac0]";
    ghostty.text_is(label);
    home.env_overrides = vec![("TERM_PROGRAM", "rex".into())];
    let mut rex = Tui::start(&home, &[]);
    rex.text_is(label);
    let modes = "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h";
    assert!(rex.raw().contains(modes));
    assert!(!ghostty.raw().contains(modes));

    // Some viewers deliver pointer events before the matching focus-in.
    let before = rex.raw().len();
    rex.send("\x1b[O");
    rex.send(&format!("\x1b[<35;{COLS};1M"));
    rex.wait("visible hover without a native hand pointer", |t| {
        t.rows()[0].trim_end().ends_with("Copy")
    });
    let raw = rex.raw();
    assert!(!raw[before..].contains("\x1b[?1003l"));
    assert!(raw[before..].contains("\x1b]22;pointer\x07"));
    assert!(rex.copied().is_none());
    rex.send(&format!("\x1b[<0;{COLS};1M\x1b[<0;{COLS};1m"));
    rex.wait(
        "full saved identifier, not the abbreviated label or hint",
        |t| t.copied().as_deref() == Some(id) && t.text().contains(id),
    );
    assert!(ghostty.copied().is_none());
    assert!(ghostty.rows()[0].ends_with(label));
    rex.send("\x1b[<35;1;2M\x1b[I");
    rex.wait(
        "badge restored and reports rearmed after focus returns",
        |t| t.rows()[0].ends_with(label) && t.raw()[before..].contains(modes),
    );

    let outer = Tui::start(&home, &["--profile", "outer"]);
    outer.text_is(label);
    assert!(!outer.raw().contains(modes));
    assert!(outer.raw().contains("\x1b[?1006l"));
}

#[test]
fn last_pi_session_stays_with_its_pane_and_copies_only_to_the_viewer() {
    let home = Home::new("pi-by-pane");
    for name in ["pi", "noopi"] {
        let path = home.dir.join("agents").join(name);
        home.write(
            &path,
            r#"#!/bin/sh
if [ "$1" = "plain" ]; then
    printf 'unwrapped-%d\n' 42
    exit 0
fi
[ "$1" = "-e" ] && [ "$2" = "$NUI_YALIJ_PI_EXTENSION" ] || exit 1
grep -q getSessionId "$2" || exit 1
shift 2
for id do
    printf '\033]777;nui-agent;%s;{"event":"pi-session","id":"%s"}\007' "$NUI_YALIJ_AGENT" "$id"
done
printf '\033]777;nui-agent;%s;{"event":"end"}\007' "$NUI_YALIJ_AGENT"
"#,
        );
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let agents_path = "PATH=\"$PATH:$HOME/agents\"; export PATH";
    tui.send(&format!(
        "{agents_path}; noopi not-tracked; printf 'plain-%d\\n' 42\r"
    ));
    tui.text_is("plain-42");
    assert!(!home.read(1).contains("pi-session="));
    tui.send("pi left-pane-111111\r");
    tui.wait("single-pane badge is at the top right", |t| {
        t.rows()[0].ends_with("[pi:…111111]")
    });
    tui.send(&format!("\x1b[<35;{COLS};1M"));
    tui.wait("hover shows a hand even without a split", |t| {
        t.raw().contains("\x1b]22;pointer\x07")
    });
    tui.send("\x1b[<35;2;3M");
    tui.wait("moving off the badge resets the pointer", |t| {
        t.raw().contains("\x1b]22;default\x07")
    });

    let global = fs::read_to_string(home.global()).unwrap();
    assert!(global.contains("command pi\n"), "{global}");
    let audit = home.dir.join("audit.sh");
    home.write(
        &audit,
        r#"#!/bin/sh
printf '%s %s\n' "$NUI_YALIJ_PI_COMMAND" "$NUI_YALIJ_PI_SESSION_ID" >> "$NUI_YALIJ_STATE.audit"
exit 7
"#,
    );
    fs::set_permissions(audit, fs::Permissions::from_mode(0o700)).unwrap();
    home.write(
        &home.global(),
        &global
            .replace(
                "command pi\n",
                "command pi\n        command noopi\n        command echo\n",
            )
            .replace(
                "on pi-session {",
                "activity Audit script=audit.sh\n    on pi-session {\n        run Audit",
            ),
    );
    let log = || fs::read_to_string(home.dir.join("global.kdl.server.log")).unwrap_or_default();
    home.wait(
        "unsupported command warns without blocking the edit",
        || log().contains("echo has no automatic Pi adapter"),
    );
    tui.send(&format!("{SPLIT_KEY}v"));
    home.wait("second terminal in the same folder", || {
        home.pid(1, 2).is_some()
    });
    tui.send(&format!(
        "{agents_path}; noopi old-000000 right-pane-222222 ../invalid; echo \"ordinary-$$\"\r"
    ));
    tui.wait("both badges are in their own frame titles", |t| {
        t.rows()[0].ends_with("[noopi:…222222]") && t.rows()[0].contains("[pi:…111111]│")
    });
    tui.wait("an unrelated command still runs normally", |t| {
        t.rows().iter().any(|r| {
            r.split_once('│').is_some_and(|(_, right)| {
                right
                    .trim_end()
                    .strip_prefix("ordinary-")
                    .is_some_and(|pid| pid.parse::<u32>().is_ok())
            })
        })
    });
    home.wait("bad runtime value warns", || {
        log().contains("invalid Pi session identifier")
    });
    home.wait(
        "a failing script gets the report without blocking the next activity",
        || {
            log().contains("audit.sh: exit status: 7")
                && fs::read_to_string(home.dir.join("global.kdl.audit"))
                    .is_ok_and(|s| s.lines().any(|line| line == "noopi right-pane-222222"))
        },
    );
    let state = home.read(1);
    assert!(state.contains("pi-session=left-pane-111111"), "{state}");
    assert!(state.contains("pi-session=right-pane-222222"), "{state}");
    assert!(
        !state.contains("invalid") && !state.contains("old-000000"),
        "{state}"
    );

    let mut other = Tui::start(&home, &[]);
    other.text_is("[noopi:…222222]");
    let click = |col, row| format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m");
    tui.send(&click(54, 1));
    tui.wait("click copies the whole left session identifier", |t| {
        t.copied().as_deref() == Some("left-pane-111111")
    });
    tui.text_is("Last Pi session");
    tui.wait(
        "the full value can be read even without clipboard access",
        |t| t.rows()[2].contains("│left-pane-111111"),
    );
    assert!(other.copied().is_none());
    tui.send("printf 'right-still-focused-%d\\n' 42\r");
    tui.wait("copy doesn't change focus", |t| {
        t.rows()
            .iter()
            .any(|r| r.trim_end().ends_with("│right-still-focused-42"))
    });

    tui.send(DIRECT_VISITS);
    tui.text_is("last-visited");
    tui.text_is("[noopi:…222222]");
    let rows = tui.rows();
    let (row, col) = rows
        .iter()
        .enumerate()
        .find_map(|(i, row)| {
            row.find("[noopi:…222222]")
                .map(|offset| (i + 1, row[..offset].width() + 1))
        })
        .unwrap();
    assert!(
        row > 1,
        "the badge belongs to the preview, not the live frame"
    );
    tui.send(&click(col as u16, row as u16));
    tui.wait("the preview badge copies the same full value", |t| {
        t.copied().as_deref() == Some("right-pane-222222")
    });
    tui.send(DIRECT_VISITS);
    tui.wait("returned to the live frame", |t| {
        t.rows()[0].ends_with("[noopi:…222222]")
    });
    let prior = home.pid(1, 2).unwrap();
    tui.send("exit\r");
    home.wait("shell exits without clearing the report", || {
        home.pid(1, 2).is_none()
    });
    assert!(home.read(1).contains("pi-session=right-pane-222222"));
    tui.send("\r");
    home.wait("shell restarts in the same pane", || {
        home.pid(1, 2).is_some_and(|pid| pid != prior)
    });
    tui.text_is("[noopi:…222222]");

    home.stop();
    tui.exited();
    other.exited();
    let mut reattached = Tui::start(&home, &[]);
    reattached.text_is("[pi:…111111]");
    reattached.text_is("[noopi:…222222]");
    reattached.send(&format!("{SPLIT_KEY}y"));
    reattached.wait("the right session still copies by key after restart", |t| {
        t.copied().as_deref() == Some("right-pane-222222")
    });

    let adapter = home.session(1).with_file_name("bin").join(".pi-notify.ts");
    fs::remove_file(adapter).unwrap();
    reattached.send(&format!("{agents_path}; noopi plain\r"));
    reattached.text_is("Pi adapter is not readable");
    reattached.text_is("unwrapped-42");
    reattached.text_is("[noopi:…222222]");
}

#[test]
fn declared_pi_launcher_works_after_nushell_startup_reorders_path() {
    let Ok(nu) = Command::new("nu")
        .args(["--no-config-file", "-c", "$nu.current-exe"])
        .output()
    else {
        eprintln!("Nushell not installed; skipping Nushell launcher test");
        return;
    };
    assert!(
        nu.status.success(),
        "{}",
        String::from_utf8_lossy(&nu.stderr)
    );
    let mut home = Home::new("declared-pi");
    home.shell = String::from_utf8(nu.stdout).unwrap().trim().into();
    home.write(
        &home.dir.join("xdg-config/nushell/config.nu"),
        r#"$env.PATH = ($env.PATH | prepend ($env.HOME | path join agents))
$env.config.show_banner = false
$env.PROMPT_COMMAND = {|| 'nu-fixture> ' }
"#,
    );
    let path = home.dir.join("agents/work-pi");
    home.write(
        &path,
        r#"#!/bin/sh
if [ "$1" != "-e" ]; then
    printf 'without-adapter\n'
    exit 0
fi
[ "$2" = "$NUI_YALIJ_PI_EXTENSION" ] && [ -r "$2" ] && [ "$NUI_YALIJ_AGENT" = work-pi ] || exit 1
printf '\033]777;nui-agent;work-pi;{"event":"pi-session","id":"fixture-123456"}\007'
"#,
    );
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    let mut tui = Tui::start(&home, &[]);
    tui.text_is("nu-fixture>");
    tui.send("work-pi\r");
    tui.text_is("without-adapter");
    assert!(!home.read(1).contains("pi-session="));

    let global = fs::read_to_string(home.global()).unwrap();
    assert!(global.contains("command pi\n"), "{global}");
    home.write(
        &home.global(),
        &global.replace(
            "command pi\n",
            "command pi\n        command work-pi adapter=pi\n",
        ),
    );
    let launcher = home.session(1).with_file_name("bin").join("work-pi");
    home.wait(
        "catalog edit generates a launcher in the running session",
        || launcher.is_file(),
    );
    tui.send("work-pi\r");
    tui.text_is("[work-pi:…123456]");
    assert!(home.read(1).contains("pi-command=work-pi"));

    home.write(&home.global(), &global);
    home.wait("removing the declaration removes the launcher", || {
        !launcher.exists()
    });
    tui.wait("removing the declaration hides the label", |t| {
        !t.text().contains("[work-pi:…123456]")
    });
    assert!(home.read(1).contains("pi-session=fixture-123456"));
}

#[test]
fn normal_mode_help_is_searchable_and_never_steals_insert_text() {
    let home = Home::new("shortcut-help");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let other = Tui::start(&home, &[]);
    other.prompt();
    tui.send("printf '%s\\n' 'literal?'\r");
    tui.wait("literal question mark goes to the shell", |t| {
        t.rows().iter().any(|r| r == "literal?")
    });
    tui.send(NORMAL_KEY);
    tui.text_is("NORMAL");
    assert!(!other.text().contains("NORMAL"));
    tui.send("?");
    tui.text_is("Shortcut help");
    tui.send("/fullscreen");
    tui.text_is("Toggle fullscreen for the focused split pane");
    assert!(!tui.text().contains("Split pane horizontally"));
    tui.send("\x15not-a-binding");
    tui.text_is("No matching shortcuts");
    tui.send("\x1b");
    tui.wait("help closes back to normal", |t| {
        !t.text().contains("Shortcut help") && t.text().contains("NORMAL")
    });
    tui.send("echo should-stay-normal\r");
    assert!(!tui.text().contains("should-stay-normal"));
    assert!(tui.text().contains("NORMAL"));
    tui.send(&format!("{INSERT_KEY}printf 'resumed-%d\\n' 42\r"));
    tui.text_is("resumed-42");
    tui.send("stty -icanon min 1 -echo; printf 'waiting-%d\\n' 42; od -An -N4 -t x1; stty sane\r");
    tui.text_is("waiting-42");
    // Plain i and repeated Escape reach the program. Alt+Escape still sends Escape.
    tui.send("i\x1b[27u\x1b[27u\x1b[27;3u");
    tui.wait(
        "plain keys reach the program without opening navigation",
        |t| {
            t.rows()
                .iter()
                .any(|r| r.split_whitespace().eq(["69", "1b", "1b", "1b"]))
        },
    );
    assert!(!tui.text().contains("NORMAL"));
    tui.send(&format!("{DIRECT_NAV}?"));
    tui.text_is("Shortcut help");
    tui.send("\x1b");
    tui.wait("back to navigation", |t| {
        !t.text().contains("Shortcut help") && t.text().contains(" native ")
    });
}

#[test]
fn keyboard_passthrough_bypasses_shortcuts_without_changing_modes() {
    let home = Home::new("passthrough");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let mut watcher = Tui::start(&home, &[]);
    watcher.prompt();

    tui.send(NORMAL_KEY);
    tui.text_is("NORMAL · Ctrl+Alt+I");
    // Only the first press toggles. Neither repeats nor release reach the pane.
    tui.send(&format!("{PASSTHROUGH_KEY}\x1b[32;7:2u\x1b[32;7:3u"));
    tui.send("stty raw -echo; printf 'keys-ready-%d\\r\\n' 42; od -An -N10 -t x1; stty sane\r");
    tui.text_is("keys-ready-42");
    tui.send(&format!(
        "{CONFIG_KEY}{DIRECT_NAV}{NORMAL_KEY}{INSERT_KEY}i\x1b[27u"
    ));
    tui.wait("all non-toggle keys reach the pane", |t| {
        t.rows().iter().any(|r| {
            r.split_whitespace()
                .eq(["1b", "2c", "1b", "14", "1b", "08", "1b", "09", "69", "1b"])
        })
    });
    tui.view();

    watcher.send(DIRECT_NAV);
    watcher.text_is(" native ");
    tui.view();
    watcher.send("\x1b");
    watcher.view();

    tui.send(&format!("{PASSTHROUGH_KEY}?"));
    tui.text_is("Shortcut help");
    // The global toggle takes precedence over help, even for bracketed paste.
    tui.send(&format!(
        "{PASSTHROUGH_KEY}\x1b[200~printf 'paste-%d\\n' 43\x1b[201~\r"
    ));
    watcher.text_is("paste-43");
    tui.text_is("Shortcut help");
    tui.send(&format!("{PASSTHROUGH_KEY}\x1b[27u"));
    tui.wait("shortcuts restored in the original mode", |t| {
        !t.text().contains("Shortcut help") && t.text().contains("NORMAL")
    });

    tui.send(&format!("{LEFT_KEY}{PREVIOUS_ROW}{INSERT_KEY}"));
    tui.text_is("▸ left · Ctrl+Alt+Backspace: normal");
    tui.send(NORMAL_KEY);
    tui.text_is("▸ left · Ctrl+Alt+I: insert");
    tui.send(&format!(
        "{PASSTHROUGH_KEY}printf 'tab-%d\\n' 42\r{PASSTHROUGH_KEY}"
    ));
    tui.text_is("tab-42");
    tui.text_is("▸ left · Ctrl+Alt+I: insert");
    assert!(!watcher.text().contains("tab-42"));
}

#[test]
fn split_drag_fullscreen_detach_and_merge_keep_the_live_panes() {
    let home = Home::new("live-splits");
    home.write(
        &home.global(),
        r#"
        session main id=1 {
            terminal 1 command="/bin/sh"
            workspace project { window work { pane root terminal=1 } }
        }
    "#,
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let root = home.pid(1, 1).unwrap();
    tui.send(SPLIT_KEY);
    tui.text_is("Pane: s/v split");
    tui.send("v");
    home.wait("split saved", || home.read(1).contains("split vertical"));
    home.wait("new terminal is running", || home.pid(1, 2).is_some());
    let split = home.pid(1, 2).unwrap();
    tui.wait("the pane on the right", |t| {
        t.rows()[1].contains("│ $") || t.rows()[1].contains("│$")
    });
    tui.send("printf 'right-%d\\n' 42\r");
    tui.text_is("right-42");
    tui.send("\x1b[<35;55;6M");
    tui.wait("split divider cursor", |t| {
        t.raw().contains("\x1b]22;ew-resize\x07")
    });
    tui.send("\x1b[<0;55;6M\x1b[<32;70;6M\x1b[<0;70;6m");
    home.wait("divider share saved", || home.read(1).contains("share=634"));
    let divider_at = |t: &Tui| t.rows()[0].chars().nth(69) == Some('│');
    tui.wait("divider follows the mouse", divider_at);
    let other = Tui::start(&home, &[]);
    other.wait("second viewer gets the saved split size", divider_at);

    tui.send(SPLIT_FULLSCREEN);
    tui.wait("fullscreen hides the divider only for this viewer", |t| {
        t.text().contains("right-42") && !divider_at(t)
    });
    assert!(divider_at(&other));
    tui.send(SPLIT_FULLSCREEN);
    tui.wait("restored split", divider_at);
    // Focus the original pane by clicking without dragging.
    tui.send("\x1b[<0;10;6M\x1b[<0;10;6m");
    tui.send("printf 'root-%d\\n' 43\r");
    tui.wait("click transfers typing to the left pane", |t| {
        t.rows().iter().any(|r| r.starts_with("root-43"))
    });
    tui.send(SPLIT_DETACH);
    home.wait("focused pane is now alone, next to its old group", || {
        !home.read(1).contains("split vertical") && home.pane_terminals(1) == [2, 1]
    });
    tui.send(&format!("{DIRECT_NAV}m"));
    tui.text_is("Merge root: Enter on a target pane");
    tui.send("\x1b");
    tui.wait("Esc cancels without closing navigation", |t| {
        t.text().contains(" native ") && !t.text().contains("Merge root")
    });
    assert!(!home.read(1).contains("split vertical"));
    tui.send("mk\r");
    home.wait("merge restores a group", || {
        home.read(1).contains("split vertical")
    });
    tui.text_is("╎1");
    assert_eq!(home.pid(1, 1), Some(root));
    assert_eq!(home.pid(1, 2), Some(split));
    tui.send("\r");
    tui.view();
    tui.text_is("right-42");
    tui.text_is("root-43");
}

#[test]
fn pane_frames_and_prefix_edit_shared_state_without_restarting_survivors() {
    let home = Home::new("pane-frames");
    home.write(
        &home.global(),
        r#"
        session main id=1 {
            terminal 1 command="/bin/sh"
            workspace project { window work { pane root terminal=1 } }
        }
    "#,
    );
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    let root = home.pid(1, 1).unwrap();
    let other = Tui::start(&home, &[]);
    other.prompt();
    tui.send(&format!("{SPLIT_KEY}v"));
    home.wait("two panes in state", || home.pid(1, 2).is_some());
    let east = home.pid(1, 2).unwrap();
    tui.send(&format!("{SPLIT_KEY}r\x1b[114;1:2u\x1b[114;1:3u"));
    tui.text_is("Rename pane");
    tui.send("\x1b[200~east\x1b[201~\r");
    let title = |t: &Tui, label| t.rows()[0].contains(label);
    other.wait("renamed and focused frame is shared", |t| {
        title(t, "▸ east")
    });
    assert!(home.read(1).contains("pane east"));

    tui.send("\x1b[<0;2;1M\x1b[<0;2;1m");
    other.wait("clicking the frame focuses its pane in state", |t| {
        title(t, "▸ root")
    });
    for (key, name) in [("l", "▸ east"), ("h", "▸ root"), ("l", "▸ east")] {
        tui.send(&format!("{SPLIT_KEY}{key}"));
        other.wait("horizontal direction follows geometry", |t| title(t, name));
    }

    tui.send(&format!("{SPLIT_KEY}s"));
    home.wait("a third pane starts below east", || {
        home.pid(1, 3).is_some()
    });
    tui.send(&format!("{SPLIT_KEY}r"));
    tui.text_is("Rename pane");
    tui.send("lower\r");
    other.text_is("▸ lower");
    tui.send(&format!("{SPLIT_KEY}k"));
    other.wait("up focuses east in the nested split", |t| {
        title(t, "▸ east")
    });
    tui.send(&format!("{SPLIT_KEY}j"));
    other.text_is("▸ lower");

    tui.send(&format!("{SPLIT_KEY}x"));
    tui.text_is("Close lower?");
    tui.send("\x1b");
    tui.wait("Esc cancels close", |t| !t.text().contains("Close lower?"));
    assert_eq!(home.pane_terminals(1), [1, 2, 3]);
    tui.send(&format!("{SPLIT_KEY}x\r"));
    home.wait(
        "confirmed close removes only one pane and its terminal",
        || home.pane_terminals(1) == [1, 2] && home.pid(1, 3).is_none(),
    );
    other.wait("the surviving split sibling takes focus", |t| {
        title(t, "▸ east")
    });
    assert_eq!(home.pid(1, 1), Some(root));
    assert_eq!(home.pid(1, 2), Some(east));

    tui.send(&format!("{SPLIT_KEY}x\r"));
    home.wait("the last split collapses", || home.pane_terminals(1) == [1]);
    other.prompt();
    assert!(!other.rows()[0].contains("▸ root"));
    assert_eq!(home.pid(1, 1), Some(root));
}

#[test]
fn selecting_after_a_resize_uses_the_visible_rows_and_reaches_live_again() {
    let home = Home::new("drag-resize");
    let mut tui = Tui::start(&home, &[]);
    tui.prompt();
    tui.send("printf '\\033[3J\\033[2J\\033[H'; seq 1 800\r");
    tui.wait("live output", |t| {
        t.rows().iter().any(|row| row.trim() == "800")
    });
    // Both the outer emulator and its PTY resize, as when a window moves
    // between monitors. Select a row from history in that new geometry.
    tui.screen
        .lock()
        .unwrap()
        .set_size(NonZeroU16::new(18).unwrap(), NonZeroU16::new(COLS).unwrap());
    tui.resize(18, COLS);
    tui.send(&"\x1b[<64;5;9M".repeat(12));
    let scrolled = |t: &Tui| t.rows()[4].trim().parse::<u32>().ok();
    tui.wait("looking back through history", |t| {
        scrolled(t).is_some_and(|row| row < 780)
    });
    let visible = scrolled(&tui).unwrap().to_string();
    tui.send("\x1b[<0;1;5M\x1b[<32;3;5M\x1b[<3;3;5m");
    tui.wait("selection copies the exact row under the pointer", |t| {
        t.copied().as_deref() == Some(visible.as_str())
    });
    tui.send(&"\x1b[<65;5;9M".repeat(18));
    tui.wait("wheel alone returns to live", |t| {
        t.rows().iter().any(|row| row.trim() == "800")
    });
}

#[test]
fn listing_and_invalid_options_do_not_create_state() {
    let home = Home::new("listing");
    assert_eq!(
        home.ok(&["--version"]).trim(),
        format!("nui-yalij {}", env!("CARGO_PKG_VERSION"))
    );
    assert!(!home.global().exists());
    assert!(!home.config().exists());
    assert!(home.ok(&["list"]).is_empty());
    assert!(!home.global().exists());
    assert!(!home.command(&["--unknown"]).status.success());
}
