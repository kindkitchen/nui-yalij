//! Optional, transient worktree observations. The coordinator only polls a
//! channel and looks up exact directories; Git never runs in its event loop.
use std::{
    collections::{BTreeSet, HashMap},
    io::Read,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use crate::state::Session;

type Update = (String, Option<Status>);

#[derive(Default)]
pub struct Watcher {
    results: HashMap<String, Status>,
    pending: Option<Receiver<Update>>,
    next: Option<Instant>,
}

impl Watcher {
    pub fn get(&self, cwd: &str) -> Option<&Status> {
        self.results.get(cwd)
    }

    pub fn poll<'a>(&mut self, enabled: bool, sessions: impl Iterator<Item = &'a Session>) -> bool {
        if !enabled {
            let changed = !self.results.is_empty();
            *self = Self::default();
            return changed;
        }
        let mut changed = false;
        if let Some(rx) = &self.pending {
            loop {
                match rx.try_recv() {
                    Ok((dir, Some(status))) => {
                        changed |= self.results.insert(dir, status) != Some(status)
                    }
                    Ok((dir, None)) => changed |= self.results.remove(&dir).is_some(),
                    Err(TryRecvError::Empty) => return changed,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            self.pending = None;
            self.next = Some(Instant::now() + Duration::from_secs(8));
        }
        if self.next.is_some_and(|next| Instant::now() < next) {
            return changed;
        }
        let dirs: BTreeSet<_> = sessions
            .flat_map(|s| {
                s.windows()
                    .flat_map(|w| &w.panes)
                    .filter_map(|p| s.terminal(p.terminal)?.cwd.as_ref())
                    .filter(|cwd| !cwd.is_empty())
                    .cloned()
            })
            .collect();
        self.results.retain(|dir, _| dirs.contains(dir));
        self.next = Some(Instant::now() + Duration::from_secs(2));
        if dirs.is_empty() {
            return changed;
        }
        let (tx, rx) = mpsc::channel();
        if thread::Builder::new()
            .name("git-status".into())
            .spawn(move || {
                let mut worktrees = HashMap::new();
                for dir in dirs {
                    let status = root(&dir).and_then(|(path, submodule)| {
                        *worktrees
                            .entry(path)
                            .or_insert_with_key(|path| inspect(path, submodule))
                    });
                    if tx.send((dir, status)).is_err() {
                        break;
                    }
                }
            })
            .is_ok()
        {
            self.pending = Some(rx);
        }
        changed
    }
}

// Bound memory and time even for very large trees or a stalled Git process.
// No optional index writes, prompts, fetches or repository fsmonitor commands.
fn git(dir: &str, args: &[&str]) -> Option<Vec<u8>> {
    const LIMIT: u64 = 16 << 20;
    let mut child = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let pipe = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        if pipe.take(LIMIT + 1).read_to_end(&mut bytes).is_ok() && bytes.len() as u64 <= LIMIT {
            let _ = tx.send(bytes);
        }
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while reader.is_ok() && Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(exit)) if exit.success() => {
                return rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok();
            }
            Ok(Some(_)) => return None,
            Err(_) => break,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn root(dir: &str) -> Option<(String, bool)> {
    let output = git(
        dir,
        &[
            "rev-parse",
            "--show-toplevel",
            "--show-superproject-working-tree",
        ],
    )?;
    let mut lines = std::str::from_utf8(&output).ok()?.lines();
    let path = lines.next()?;
    if !path.starts_with('/') {
        return None;
    }
    Some((path.into(), lines.next().is_some()))
}

fn inspect(root: &str, submodule: bool) -> Option<Status> {
    let index = git(root, &["ls-files", "--stage", "-z"])?;
    let changes = git(
        root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    )?;
    Some(Status::parse(&index, &changes, submodule))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    // Half-file units: a partially staged path contributes to both sides.
    // Clean, staged/unstaged pairs (add, edit, delete), conflict.
    weights: [usize; 8],
    pub submodules: bool,
    pub dirty_submodule: bool,
}

impl Status {
    fn parse(index: &[u8], changes: &[u8], submodule: bool) -> Self {
        let mut status = Self {
            submodules: submodule,
            ..Self::default()
        };
        let mut tracked = 0usize;
        for file in index.split(|&b| b == 0) {
            status.submodules |= file.starts_with(b"160000 ");
            // Only stage zero is an ordinary index entry. Merge conflicts
            // have multiple stages but one unmerged status record.
            if file
                .split(|&b| b == b'\t')
                .next()
                .is_some_and(|s| s.ends_with(b" 0"))
            {
                tracked += 1;
            }
        }
        let mut records = changes.split(|&b| b == 0);
        while let Some(record) = records.next() {
            match record {
                [b'?', ..] => status.weights[2] += 2,
                [b'u', ..] => status.weights[7] += 2,
                [kind @ (b'1' | b'2'), b' ', x, y, b' ', sub, ..] => {
                    if *kind == b'2' {
                        records.next(); // The second NUL-delimited name of a rename/copy.
                    }
                    if *sub == b'S' {
                        status.submodules = true;
                        status.dirty_submodule = true;
                    }
                    if *x != b'D' {
                        tracked = tracked.saturating_sub(1);
                    }
                    let units = if *x != b'.' && *y != b'.' { 1 } else { 2 };
                    for (side, code) in [x, y].into_iter().enumerate() {
                        let group = match code {
                            b'.' => continue,
                            b'A' | b'C' => 1,
                            b'D' => 5,
                            _ => 3,
                        };
                        status.weights[group + side] += units;
                    }
                }
                _ => {}
            }
        }
        status.weights[0] = 2 * tracked;
        status.dirty_submodule |= submodule && status.weights[1..].iter().any(|&v| v != 0);
        status
    }

    /// Keep a tiny change visible, then give spare cells to the largest
    /// shortfall from the exact proportion.
    pub fn widths(self, width: usize) -> [usize; 8] {
        let mut sizes = self.weights.map(|w| usize::from(w != 0));
        let total: usize = self.weights.iter().sum();
        if total == 0 {
            sizes[0] = width;
            return sizes;
        }
        for _ in sizes.iter().sum::<usize>()..width {
            let i = (0..sizes.len())
                .max_by_key(|&i| (self.weights[i] * width) as i64 - (sizes[i] * total) as i64)
                .unwrap();
            sizes[i] += 1;
        }
        sizes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_files_not_names_or_conflict_stages() {
        let index = b"100644 abc 0\tclean\x00100644 abc 0\tother\0\
                      100644 abc 0\tadded\x00100644 abc 0\trenamed\0\
                      100644 abc 0\tpartial\x00160000 abc 0\tmodule\0\
                      100644 abc 1\tconflict\x00100644 abc 2\tconflict\0";
        let changes = b"1 A. N... added\x002 R. N... renamed\0? original\0\
                        1 MM N... partial\x001 .M S.M. module\0\
                        1 D. N... removed\0? untracked\nname\0u UU N... conflict\0";
        let status = Status::parse(index, changes, false);
        assert!(status.submodules && status.dirty_submodule);
        assert_eq!(status.weights, [4, 2, 2, 3, 3, 2, 0, 2]);
        assert_eq!(status.widths(18), status.weights);
    }

    #[test]
    fn compact_bar_preserves_rare_changes_and_clean_submodules() {
        let mut status = Status::parse(b"160000 abc 0\tchild\0", b"", false);
        assert!(status.submodules && !status.dirty_submodule);
        status.weights = [10000, 1, 0, 0, 0, 0, 1, 0];
        assert_eq!(status.widths(12), [10, 1, 0, 0, 0, 0, 1, 0]);
        assert_eq!(Status::default().widths(12)[0], 12);
    }
}
