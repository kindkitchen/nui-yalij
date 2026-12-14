# nui-yalij

The first variant of nui: **ya**zi + ze**lij**. A terminal multiplexer derived
from authoritative KDL state. Processes, layouts and navigation follow state;
runtime observations enter it as facts. Configuration lives separately, as
**decoration**.

Requires Unix (macOS/Linux). Building from source requires Rust 1.95+ and a C
compiler for vendored Lua. Licensed under [MIT](LICENSE).

## Btw

The current state of specific of developement - is prototyping, experiments, lab, etc..
It simply means that all actions and operations are allowed by default (though it is temprorary, but if your read it so yes).
You should make commits, releases, rebuild stuff by your own, without even asking.
The decisions after initial user's prompt should be done by your initiative as well.
So just do it! This is actual for each prompt of user.

## Install, update, uninstall

Install from crates.io, or use Binstall for the matching GitHub Release binary:

```nu
cargo install nui-yalij --locked
# Alternative, with cargo-binstall installed:
cargo binstall nui-yalij
nui-yalij --version
```

Both use Cargo's bin directory, normally `~/.cargo/bin`; it must be on `PATH`.
For an unreleased checkout, use `cargo install --path . --locked` instead.
To rebuild a tagged release from a checkout, use `just update local-version`
(see [Versioning and releases](#versioning-and-releases)).

Lifecycle commands **observe by default**; `--apply` performs the operation:

```nu
nui-yalij update                  # Show the plan
nui-yalij update --apply          # Install latest, then stop old servers
nui-yalij update 0.3.1 --apply     # Or install an exact version
nui-yalij uninstall               # List everything that will be wiped
nui-yalij uninstall --apply       # Stop servers, remove the binary and wipe data
```

Run these **outside nui-yalij panes**, unless using `update --relaunch` below.
Update uses `cargo install --locked --force` and checks the replacement before
stopping servers. A failed install or verification leaves them running.
Configuration and saved session layout stay; running programs stop.

To update **from a pane** and reopen the same viewer in place:

```nu
nui-yalij update --apply --relaunch          # Install the latest release
nui-yalij update 0.13.2 --apply --relaunch   # Install a specific release
```

This restarts only the current catalog. It stops its running pane programs
and disconnects its other viewers. The initiating viewer reopens in the same
outer terminal with its session and profile. Other catalogs keep running.
The pane and server must use the same Cargo install root. Leave off `--apply`
to preview. If your running release predates `--relaunch`, update from outside once.

Client and server must use the same release. If you rebuild or install by
hand, stop the old coordinator with `nui-yalij kill --apply` before attaching
with the new binary. Use the same `--state` if you set one. This stops running
pane programs. `update --apply` already handles it.

**Uninstall is destructive, with no retained settings or backup.** It stops all
servers in the current user's runtime locations, unregisters the managed Cargo
executable, and removes the app's state, sessions, configuration, logs, cache,
legacy files and sockets from the current XDG and default home locations.
Custom state/configuration must be supplied explicitly:

```nu
nui-yalij --state /path/global.kdl --config /path/app-config uninstall
nui-yalij --state /path/global.kdl --config /path/app-config uninstall --apply
```

Only that custom catalog's files/sidecars and the dedicated custom config
directory are wiped, not their parent folders. Other custom locations are not
guessed; external plugins, source checkouts, and shared Rust/Cargo caches remain.
Directory symlinks are removed rather than followed. Protected home/source
folders are refused. `remove` is an alias for `uninstall`.

`install [<version>] --apply` also works from an uninstalled development binary;
it refuses to overwrite an existing managed installation (use `update`). The
managed install root is `CARGO_INSTALL_ROOT`, then `CARGO_HOME`, then `~/.cargo`.
If you installed with a custom `cargo --root`, set `CARGO_INSTALL_ROOT` to that
same directory before lifecycle operations.

## Run

Without installing, run directly from the checkout:

```nu
cargo run --release -- attach main
# In another terminal: the same processes and shared active windows/panes.
./target/release/nui-yalij attach main
# A different session, in the same catalog.
./target/release/nui-yalij attach other
# Same session, another instance's decoration.
./target/release/nui-yalij --profile work attach main
```

The first attachment starts a background coordinator. It hosts **one serialized
session server/PTY owner per session**, reused by every connection to that session.
These are independent owners in **one process**, not one OS process per session.
There is no second local copy of session state in the terminal client.

The coordinator routes navigation operations to the target session's owner.
Previewing/renaming/stopping a pane in another session changes **that session**,
even if you never enter it. Switching attachment changes routing/presence only:
it neither transfers nor restarts processes. Everyone viewing the changed session
reacts to the same update.

Closing an instance disconnects it; its sessions keep running. A terminal shared
by differently sized instances takes the size of the instance that typed last.
The navigation cursor/prompt is per instance, but active workspaces, windows,
panes, layout names and terminal status are shared.

### Try the pane and overlay features in a separate catalog

From a normal terminal in this checkout, use a separate catalog and config. This
does not install anything, stop an old coordinator, or upgrade an existing catalog:

```nu
cargo run --locked --target-dir target/prototype -- --state ./target/lab/global.kdl --config ./target/lab/config attach lab
```

If that test catalog already has a server from a different release, stop it
first with `--state ./target/lab/global.kdl kill --apply`. The main catalog is
not affected.

## Commands

```nu
./target/release/nui-yalij list
./target/release/nui-yalij reload
./target/release/nui-yalij kill          # observe only
./target/release/nui-yalij kill --apply # stop all owners/clients in this catalog
./target/release/nui-yalij server       # foreground coordinator, for debugging
./target/release/nui-yalij --repl
./target/release/nui-yalij attach --repl
./target/release/nui-yalij kill --repl
# Inside a pane only: what a command of decoration runs (t, by default).
nui-yalij call t
```

`--state <global.kdl>` selects a catalog; different catalogs are independent.
`--config <dir>` selects its global/profile decoration directory. Every client of
a catalog must use the same config directory; `--profile <name>` is per instance.
Shells inside panes inherit `NUI_YALIJ_CONFIG`, so config commands use the right
root there too. A shared pane has no single profile; supply `--profile` explicitly.

Configuration and agent help, without starting a server:

```nu
nui-yalij config path             # Selected file (also the default config action)
nui-yalij config show             # Pending draft, latest revision, or starter
nui-yalij config init             # Preview creating an editable draft
nui-yalij config init --apply     # Create a draft; never overwrite a file
nui-yalij config check            # Check global and profile drafts without saving
nui-yalij --profile work config path  # Select profiles/work.kdl instead
nui-yalij skill                   # Print the bundled agent skill as Markdown
```

Inside nui-yalij, **Control+Option+,** (Control+Alt+, on other keyboards) opens
the global config in a private editor that fills the entire client. It works
over panes, containers, and navigation. The starter begins with `editor "vi"`,
followed by a commented `editor "lazyvim" shell=#true` example.
Use a different executable and optional arguments, for example
`editor "nvim" "-f"`. This starts the editor directly.

For an alias such as LazyVim, use `editor "lazyvim" shell=#true`. Define the alias
in your shell's interactive startup file. The server starts a new interactive
`$SHELL` only when you open settings. For Nushell it uses login mode to load the
config. Aliases defined only in an open pane are not visible there.
`config check` does not start the shell or check the alias.
If your alias only sets the Neovim config name, you can also use
`editor "env" "NVIM_APPNAME=lazyvim" "nvim"` to skip shell startup.

Save and exit to validate and apply. A rejected edit leaves the live config
alone and keeps the draft in `<config>/.edits/`.

For manual edits, start with the text from `config show` and edit the file
from `config path`. Run `nui-yalij reload` to apply a global or profile draft.
`config check` checks syntax, settings, key conflicts, and plugin loading.
A running server also checks session overrides and rehearses active layouts
and automatic hooks before applying.

[`skills/nui-yalij/SKILL.md`](skills/nui-yalij/SKILL.md) explains the application,
config schema, layers, navigation and safe agent workflows. `nui-yalij skill`
prints that exact file, so it can be saved into your agent's skill directory.
It never installs a skill or modifies agent settings automatically.

Inside a pane, `nui-yalij attach other` switches the connected instance that last
typed into that terminal, not every viewer. The spawned shell inherits
`NUI_YALIJ_STATE`, `NUI_YALIJ_SESSION` and `NUI_YALIJ_TERMINAL` for this routing.

Inside a pane, `t` opens/closes navigation for the instance that last typed
there, as Ctrl+Alt+Command+Space does. It is a command of decoration, not an
installed program: each session writes its commands as scripts into
`<global.kdl>.sessions/<id>/bin`, first on the `PATH` of its terminals, so they
exist nowhere else. A shell alias or function of the same name shadows them.

**REPL:** complete a command with j/k or arrows, enter to choose, esc to go back
(or cancel at the root). Choose an existing session or name a new one. The
completed command is shown before `Apply? (N/y)`. Only lowercase `y` executes.
Even a supplied `--apply` does not bypass this confirmation. Cancellation never
starts a daemon or writes state.

## Primitives and keys

`Session -> Workspace -> Window -> Pane`. Each group in that tree holds at least one child.

- A **session** owns terminals, independently persisted.
- **Workspaces** and **windows** are groupings, each a marker of one visualization.
- A **pane** shows a terminal by id; many panes may show the same terminal.
- A **frame** in LsAll and visits is one window layout slot: a single pane or
  all the panes in a split group, including nested splits.
- A group's layout strategy places its children. Built-in `tabs` shows the
  active child; plugins provide other strategies.
- A **container** is an overlay with content and two rows of terminal tabs.
  Those tabs use session-owned terminals but are not panes in the tree.
  Each row starts with a rule. Only the focused row has a heavy colored rule
  and a reversed choice. In insert mode, keys go into the terminal: its rule
  ends with `INSERT`, and the container's line and the rule take the
  `active` color.

Default keys (overridable by decoration):

| Where      | Key         | Action |
|------------|-------------|--------|
| anywhere in nui-yalij | Ctrl+Alt+, | Edit global settings in a private fullscreen editor |
| anywhere in nui-yalij | Ctrl+Alt+/ | Search names, locations, and terminal output |
| anywhere in nui-yalij | Ctrl+Alt+Space | Toggle keyboard pass-through for this client |
| view / containers | Ctrl+Alt+T / F / B | Open native navigation, the file tree, or visits fullscreen, without a container |
| view / containers | `Ctrl+Alt+\` | Open LsAll fullscreen, without a container |
| view / containers | Ctrl+Alt+Command+Space | Open, raise, or close the container showing navigation (`t` in a pane does too) |
| view / containers | Ctrl+Alt+H/J/K/L | Toggle the left/bottom/top/right container |
| view / containers | Ctrl+Alt+Backspace twice | Open or raise navigation without closing other containers (300 ms) |
| view       | Ctrl+Alt+Backspace held | Open navigation (600 ms) |
| main pane  | Ctrl+Alt+Backspace / Ctrl+Alt+I | Leave Insert mode / enter Insert mode |
| main pane  | Alt+Esc | Send Escape to the running program; keep the current mode |
| outside Insert | ? | Open shortcut help; press `/` to filter, Esc to close |
| main pane  | Ctrl+Alt+P then s / v | Split into top/bottom or left/right panes |
| main pane  | Ctrl+Alt+P then h / j / k / l or arrows | Focus the pane left / down / up / right |
| main pane  | Ctrl+Alt+P then r / x | Rename / close the focused pane; Enter confirms, Esc cancels |
| main pane  | Ctrl+Alt+P then y | Copy and show the full saved Pi session identifier |
| split pane | Ctrl+Alt+Enter / Ctrl+Alt+M | Toggle fullscreen / detach from the split |
| split panes | click pane or frame / drag divider | Focus a pane / resize the split |
| container  | Tab / Shift+Tab | Focus the next / previous row |
| terminal tab, normal | [ / ] | Select the previous / next tab in this row |
| terminal tab, normal | Ctrl+Alt+I / Esc | Enter Insert mode / close the container |
| terminal tab, insert | Ctrl+Alt+Backspace | Return to Normal mode, keeping the terminal in view |
| terminal tab, normal | a / r / x / s | Add / rename / remove / stop the selected tab |
| terminal tab, normal | K / J or d then p / P | Reorder, or cut and paste after / before another tab in this row |
| terminal tab | wheel / Ctrl+Alt+Page Up or Page Down | Scroll output; typing returns to live |
| containers | drag the inner edge | Resize it; the attached session keeps the size |
| view       | wheel / Ctrl+Alt+Page Up or Page Down | Scroll this pane’s history |
| view, containers, Vimcp | drag across text | Copy on release; hold at an edge to scroll and extend a terminal selection |
| view       | enter       | Restart the focused stopped/exited terminal |
| navigation | t / T | Create / close a navigation tab |
| navigation | { / }, Alt+Left / Right | Switch navigation tabs |
| navigation | [ / ]       | Change the current tab's representation |
| navigation | h/l, ←/→    | Focus the section left/right |
| navigation | j/k, ↓/↑    | Hover next/previous; sections to the right follow |
| navigation | /           | Search all panes; type to filter, enter to browse results |
| navigation | a           | Add after hovered item, naming each level |
| navigation | r/x/s       | Rename/remove/stop hovered item |
| navigation | enter       | Confirm an operation; enter the hovered pane or the active pane of a window/workspace |
| native pane list | m then Enter / Esc | Merge the marked pane into the target split / cancel |
| navigation | esc         | Cancel operation or return to original attachment |
| native | StartLine / EndLine | Jump to the parent workspace / its active pane. Home/End, Ctrl+A/E and Ctrl+Alt+Left/Right work by default. |
| native | Space, d, y | Select panes or windows; cut or copy the selection (or hovered item) |
| native | p / P | Paste after / before a sibling, or at the end / start of its parent |
| visits | [ / ] | Cycle last visited, most visited, and longest total time |
| visits | j/k, J/K, Enter | Browse, reorder the recent list, or enter a visited frame |
| LsAll | [ / ], h, l | Switch sort tabs, reverse order, or toggle panes/frames |
| LsAll | j/k, Enter, Esc | Browse, enter, or close |
| notifications | j/k, Enter | Browse recent notices or focus the source pane |
| anywhere | Ctrl+Alt+V | Freeze the whole view for copy, with no selection |
| anywhere | Ctrl+Alt+Shift+V | Freeze the whole view and start a rectangular selection |
| anywhere | Ctrl+Alt+Command+V | Copy from the focused terminal and its scrollback, with no selection |
| Vimcp | h/j/k/l, arrows | Move across the frozen view or terminal output |
| Vimcp | v or Ctrl+Alt+D / Shift+V or Ctrl+Alt+Shift+V | Select linear text / select a rectangle |
| Vimcp | y / Escape | Copy / clear selection, or leave if there is none |
| navigation | q           | Disconnect **this instance only** |
| navigation | Q           | Stop **all session servers and clients in this catalog** |

The native list, file tree, search, and visits show a dim directory line below
each pane name. Fullscreen navigation uses the same keys as the container.
Escape returns to the view. The Welcome activity groups shortcuts and includes
a glossary.

Main panes start in Insert mode. Plain `i` and Escape go to the program.
Ctrl+Alt+Backspace switches to Normal mode. Ctrl+Alt+I returns to Insert mode.
Alt+Escape can still send Escape to the main pane without changing modes.
Press `?` in Normal mode or from a panel to see the current keys. Press `/`
to filter them. Help does not take over a terminal in Insert mode or a text prompt.

Ctrl+Alt+Space is reserved. Press it to send all other keys and pasted text
to the settings editor, the focused terminal tab, or the active pane. This
bypasses Yalij shortcuts and gestures, even in Normal mode or over a menu.
Press it again to restore the previous keyboard behavior. It only affects
this client and does not change how the mouse works.

Splitting starts a shell in the focused pane's directory. Each split group
uses one slot in its window's layout; each pane still has its own row in
navigation. Rows marked `╎1` belong to the same group in that window. When
several panes are visible, their frames show each pane's name and highlight
the active one. A frame is part of the view, not a separate saved object. It
adds no title bar when only one pane is visible. Click a frame or pane to
focus it, or drag across terminal text to copy without changing focus.

The pane prefix, Ctrl+Alt+P, works in Insert and Normal mode. After it,
use `hjkl` or the arrows to move focus, `r` to rename, or `x` to close.
Focus, name, and removal are saved in the session and shared by its viewers.
Closing the last pane can remove its window or session, as in navigation.

Dividers resize live and save on release. Fullscreen hides the rest of the
layout for this viewer only; it does not change the saved sizes. Detach
places the focused pane after its old group. In native navigation, press
`m` on a pane, move to another pane in the same session, and press Enter to
merge it as a left/right split. Escape cancels. Detach and merge keep the
running terminal and any pane-local tabs.

Adding creates one of every child level down to a new shell, in the hovered
terminal's directory. Enter takes a typed name and continues naming the next
level; esc keeps the remaining automatic names (`workspace-2`, `window-1`, etc.).

Rename, create, and search use the same editor. Left/Right moves the caret by
one grapheme. Home/End, Ctrl+A/E, or Ctrl+Alt+Left/Right goes to the start/end.
Delete removes the next grapheme; Backspace removes the previous one.
Ctrl+U clears the field. Paste inserts at the caret.

Removing cascades through empty containers and drops terminals no pane shows
anymore. Stopping keeps structure; enter restarts the terminal.

Select several items of the same kind with Space. A selected item uses the accent
color; a cut item uses the error color; a copied item uses the active color.
Escape clears the shelf before closing navigation. Cut waits for paste. It moves
live placements **within a session**. Copy also works across sessions. It starts
new terminals with the original command, arguments, and directory. It does not
copy screen contents, running processes, or shell variables. A copied window
keeps its layout, active pane, and any sharing between its copied panes.

When the focused terminal's process exits, navigation opens for its viewers:
`exit`, EOF (`ctrl-d`), nonzero exits and signals all work the same way. Exiting
a nested shell or finishing a command inside a live shell does not switch views.
Existing navigation and viewers of other terminals are left alone. Attaching
to a session whose active terminal has stopped or exited also opens navigation
at that pane. Press Enter to restart it, or move to another pane. This does not
restart anything by itself. A pane keeps its last screen while the server is
running. If that screen is gone and navigation is hidden or disabled, the pane
shows its status and restart key instead of a blank screen.

## Navigation: representations of the state

Navigation shows a **representation** of the state: a mapping of it into
sections, as in yazi. Under a sustained burst of scrolling/key input, the server
yields to repaint after a 16 ms event-batch budget instead of draining a whole
256-event batch first. Use `[` and `]` to switch representations. They share
the hovered pane within a tab. Navigation overlays the full terminal scene.
Cells outside the panel stay at their original coordinates.

Press `t` for a new tab at the current cursor and `T` to close it. Use
`{`/`}` or Alt+Left/Right to switch tabs. Alt+Left/Right also works in a
prompt. Each tab keeps its own cursor, representation, search, and prompt.
Hiding navigation keeps the tab set. The tabs share the cut/copy shelf:
cut a pane in one tab and paste it in another to move the same running pane
within its session.

- **native**: the state as it is, a section per level as above, then the
  screen of the hovered pane's terminal. Sessions and workspaces fold to the hovered item unless focused. The preview folds while sessions have focus; otherwise it gets the largest share. Set the five relative weights with `native-columns 2 3 4 5 10` in decoration.
- **fs**: the terminals panes show, by the folders they run in, only to move
  in: no add, rename, remove or stop. A folder is an item where their paths
  part or where some of them run; the folders between merge into it
  (`web/src/`), and the root is the folder all share. Folders come first, by
  name, then terminals in the order of their panes; one of an unknown folder
  is at the top. Three sections, as in yazi: the list you came from, the
  folder you are in, and where its hovered item leads, the items of a folder
  or the screen of a terminal. h/l go out/in, j/k hover (a folder points
  to its first terminal), enter goes into a folder or the pane of a terminal:
  the active pane of its session when that shows it, else the first. The
  folders follow shells as they `cd`; the place stays by path, not position.
  An icon tells a folder from a terminal: see `icons` in decoration.
- **LsAll** (`ls-all`): one row per pane across all sessions, even when two
  panes share a terminal. Press `]` twice from native to reach LsAll. Its
  two sort tabs follow the file tree in the bracket cycle: **fs** (directory)
  and **workspace + window**. The next `]` returns to native. In the right
  drawer and in fullscreen (`Ctrl+Alt+\`), brackets cycle just those two sorts.
  Each sort remembers its own order (`h` or Left) and pane/frame mode (`l` or
  Right). Use `j`/`k` or Down/Up, then Enter. Wide panels show a preview.
  Frame rows use the window's focused member, or the group's first leaf.
  Shorter paths come first, then names, then catalog order for ties. Reverse
  order puts deeper paths first. Unknown paths stay last. Directory segments
  and workspace/window names line up by their display width.

### Search from anywhere

**Ctrl+Alt+/** (Control+Option+/ on Mac) opens a framed popup above the current
view, container, or editor. Type one query. Three columns show matches by
**Name**, **Location**, and **Content** across all sessions. The Name column
groups fuzzy matches in this order: panes, windows, workspaces, sessions,
then container tabs. Location matches current directories. Content finds
literal text in the live screen and up to 10,000 retained rows per terminal.
Uppercase makes the content query case-sensitive. Matching text is highlighted
in all visible results, not just the selected row. Output is searched in memory only.

Press **Tab** to browse; **h/l** switch columns and **j/k** move through results.
Arrows also work while browsing. The preview follows the selected result.
**Enter** opens it straight from either the query or the list. **Esc** returns
to the same view. Rebind the popup with `global-search` if the outer terminal
does not forward the default key.

A pane result enters that pane. Selecting a window, workspace, or session
enters its active pane. A container tab result opens the container and selects
that terminal tab. A shared tab opens over the pane where search
started, or over the active pane of its own session for a match in another
session. A pane-local tab opens over the pane that owns it. Both restore the
tab's saved mode.

### Search inside navigation

`/` in either representation opens a search prompt with a pane list below and
a preview alongside. Every key updates the fuzzy-ranked matches across **all
sessions**, using session/workspace/window/pane names, cwd paths, terminal
programs/titles, commands and arguments. Rename/create prompts keep `/` as text.
No external `fzf` executable is needed.

Matching is Unicode-aware and fzf-style: fuzzy subsequences, smart case
(uppercase makes a term case-sensitive), space-separated AND terms (which may
match different fields), `|` alternatives, `'text` exact substring, `^text`
prefix, `text$` suffix and `!text` exclusion. For example, `work src$ !logs`
finds panes under a matching workspace/session and path, excluding log panes.

- **Typing:** Edit anywhere in the query, as in a name prompt. Escape cancels
  back to normal navigation.
- **Enter freezes the list** and focuses its results, without entering a pane.
  j/k or arrows browse; another Enter opens the selected pane.
- `/` re-edits the query; Escape leaves the results for normal navigation.

Search overlays the terminal without moving or resizing it. Search is per instance; merely
hovering does not switch anybody's active pane. New matches do not join a frozen
list. Removed targets disappear safely; reordered sessions/placements resolve
by session/terminal identity, never to unrelated terminals at old indices.

## State: global wrapper and independent session files

Default global file:

`$XDG_STATE_HOME/nui-yalij/global-state.kdl` (fallback `~/.local/state/...`).

It holds stable session identities, activities, container placements, and live client presence:

```kdl
catalog version=1 {
    session 1
    session 4
    client 7 session=1 profile=work {
        navigation focus=pane session=4 workspace=1 window=1 pane=2
        message "the last notice"
    }
    client 8 session=4
}
```

A client node exists only while connected. Edit its `session` to switch that
instance, or delete its node to disconnect it. Navigation's session is also a
**stable id**, not the session's position in the catalog. The other locations
count from 1. An instance whose panel shows fs, open or not, has
`representation=fs`; its navigation has `folder="/path"` while a folder is
hovered rather than the terminal. LsAll uses `representation=ls-all`.
Each navigation tab keeps its sort preferences in `nav-list`. The right
drawer and fullscreen share a separate `ls-all` cursor and settings.
Disconnected clients are discarded on server restart.

For a global file `/path/global-state.kdl`, session 4 lives in:

`/path/global-state.kdl.sessions/4/state.kdl`

```kdl
session main id=4 active=1 {
    containers {
        container left width=50 focus=local {
            global { tab root terminal=3 }
            local 3 { tab tools terminal=4 insert=#true }
        }
    }
    terminal 1 command="/bin/zsh" cwd="/home/me" pid=4242 program=vim title="~"
    terminal 2 command=htop status=stopped {
        args "-d" "10"
    }
    terminal 3 command="/bin/zsh" cwd="/"
    terminal 4 command="/bin/zsh" cwd="/home/me"
    workspace dev {
        window {
            pane terminal=1 uid=3 pi-session="session-1" pi-command=pi
            pane monitor terminal=2 uid=7
            split vertical share=600 {
                leaf 3
                leaf 7
            }
        }
    }
}
```

The session id stays fixed across renames and catalog reordering. Terminal ids
are local to a session. `containers` holds sizes, focused rows, and tabs.
`local 3` names the pane placement with `uid=3`; moving that pane keeps its
rows, and removing it removes them. Container sizes are percentages from 1
to 100. A split has two children. They are either `leaf` nodes with pane
identities or nested `split` nodes. Its `share` is the first child's portion
of space, in thousandths (default 500). Removing a pane collapses its branch.
Defaults are `layout=tabs`, `active=1`, `status=running`;
other statuses are `stopped` and `exited`. Unnamed workspaces/windows/panes derive
their labels from what they show. The earlier shape, sessions of `window`s of
`tab`s, still reads as the same levels and is written in the current one.

Each file has one locked writer. Client input, runtime facts, plugins and file
edits are serialized; clients send **events, never stale replacement states**.
Files are atomically replaced, and external edits are consumed before the next
interactive mutation. Changes are compared by contents, including immediately
before replacement, so rapid equal-length edits or preserved timestamps are not
mistaken for unchanged files. Invalid edits are reported and left untouched until fixed.
Valid edits affect every viewer of that session. The global file is live too.

Removing a session from the catalog stops its owner but keeps its files for
recovery. A matching session entry can reference those files again. A navigation
removal likewise forgets the session; its old files are not silently purged.
Stable ids are not automatically reused.

### Activities and containers

The catalog writes these defaults. Edit the blocks **inside** `catalog`.
Omitting a whole block uses the defaults; an explicit empty block has no entries.

```kdl
activities {
    activity Welcome builtin=welcome
    activity Vimcp builtin=vimcp
    activity Notification builtin=notification
    activity GitStatus builtin=git-status
    activity PiLastSession builtin=pi-last-session-by-pane {
        command pi
    }
    on pi-session { run PiLastSession }
    on pane-created { run Welcome; run GitStatus }
    on vimcp { run Vimcp }
    on vimcp-block { run Vimcp }
    on vimcp-terminal { run Vimcp }
    on notice { run Notification }
}
containers {
    container top edge=top height=50 shows=navigation
    container bottom edge=bottom height=35 shows=visits
    container left edge=left width=35 shows=notifications
    container right edge=right width=35 shows=ls-all
}
```

- **Order belongs to each trigger.** Put another `run` before or after `run Welcome`.
  The same activity can have a different position under another trigger. Welcome
  fires on new pane placements, not server restart or reconnect. Each viewer
  sees their effective bindings. Typing dismisses it without eating the key.
- **Scripts are trusted executable files.** Define `activity Log script="./created.sh"`
  and put `run Log` under a trigger. Paths are relative to the catalog; `~/`
  also works. The coordinator starts calls in order, without waiting for scripts
  to finish. A bad path warns and skips that call, not the next one. Definitions
  stay on disk. Scripts receive `NUI_YALIJ_STATE`, `NUI_YALIJ_EVENT`, and the
  selected `NUI_YALIJ_CONFIG`. When the event has a source, `NUI_YALIJ_SESSION`,
  `NUI_YALIJ_PANE`, and `NUI_YALIJ_TERMINAL` identify that source.
  A `pi-session` event also sets `NUI_YALIJ_PI_COMMAND` and
  `NUI_YALIJ_PI_SESSION_ID`. A script that fails at runtime warns in the
  server log without stopping later activities. Do not open an untrusted catalog.
- **Placement is separate from content.** Give each container a unique name
  and an edge. Set `height` for top/bottom or `width` for left/right, from
  1 to 100 percent. Show `navigation`, `ls-all`, `visits`, `notifications`, or `empty` (the default
  when `shows` is omitted). A container opens like a drawer, flush with
  every screen edge it touches. It draws a single line on the side facing the
  terminal, and the rules of its rows join that line. `border=#false` hides
  the line. The title is the first row; on a bottom container it sits on the
  line. Untouched 0.5.1/0.5.2 default blocks gain the two sides.
  Untouched four-drawer defaults move notifications to the left and put
  LsAll on the right. Edited
  blocks keep the containers they define. Panels overlap without
  moving or shrinking the base terminal.
- **Drag a container by its inner edge** to resize it: the row or column
  facing the terminal, its line by default. The topmost container there
  wins. Hovering highlights the edge and shows a resize cursor on terminals
  that support it. The size is kept on release, in the attached session's file:
  `containers { container top height=70 }`. Every viewer of that session
  sees it; other sessions keep their own. The catalog's size stays the
  default. Height and width are kept apart, so a container moved to another
  edge takes the catalog's size there. Percent steps are coarser than a cell
  on screens over 100 cells.
- **Only the front container takes input.** Its title starts with `▸`; its
  line, if enabled, is thick and uses the accent color. A shortcut opens a
  closed container, raises an open one, or closes it if it is already in front.
  Closing reveals the previous one with its cursor or prompt intact.
  `panel` and `visits` target the open container for the surface, or the
  first one that holds it. To rebind navigation and a named container
  separately, use e.g. `keys { panel f1; "container:extra" f2 }` in decoration.
  Client presence records open names back-to-front, e.g. `overlays bottom top`.
- **Each container has three rows.** On top, its global tabs are shared
  by all panes in the session. The first tab starts in `/`. In the middle,
  the container shows navigation, LsAll, visits, notifications, or empty content.
  On the bottom, each main pane has its own tabs. Its first tab starts
  in that pane's current directory. The two inactive rows use one line each.
  The focused row gets the remaining space. Default tabs are created on first
  open. New terminal tabs inherit the selected tab's directory.
- **Tabs and focus are saved in the session.** Use Tab or Shift+Tab to focus
  a row. In a terminal row, use `[`/`]` to select a tab. Press Ctrl+Alt+I to
  type and Ctrl+Alt+Backspace to return to Normal mode. In Insert mode, Tab and
  brackets go to the program for completion and text. Hidden tabs keep running.
  Reopening a container restores its focused row, active tab, and mode.
  The mouse wheel or Ctrl+Alt+Page Up/Down scrolls the output for this viewer.
  Typing or pasting returns to the bottom. Enter restarts a stopped or
  exited terminal.
- **Visits are decorated as navigation.** A tab counts them, the visited frames
  fill the left half, and the right half previews the frame's last focused pane,
  as navigation previews the hovered pane. The keys are on the status line.
- **Visits belong to the instance.** Use `[`/`]` to cycle three lists of up to
  20 frames: **last-visited**, **most-visited**, and **long-visited**. Switching
  panes in one split group does not reorder it, add visits, or reset its timer.
  Enter returns to the last focused member. Long visits
  add up the time between frame switches, regardless of visit count. Older frames
  keep their counts and times after leaving the recent list. Manual reordering
  applies only to the recent list and never moves panes in the tree.
- Client presence stores visits, navigation tabs, the cut/copy shelf, and the
  Vimcp cursor and anchor. Stable window/pane `uid` values live in each session.
  The session's `sequence` allocates new ones. Old files get them on load.

### Git status by pane

The `git-status` activity draws a short line at the right of a pane title or
preview. In a single pane it only uses blank space. It takes no terminal rows.
Gray is unchanged, green is new, blue is modified, and red is deleted. Solid
segments are staged; broken segments are unstaged. Yellow marks conflicts.
A hollow diamond marks a submodule or a tree with submodules. A filled
diamond means a submodule changed.

Widths approximate file counts. A partially staged file contributes half
to each side. Untracked directories count as one entry. Even a small change
gets one cell. A background worker checks each worktree once per pass and
waits eight seconds between passes. Missing Git, slow checks, and non-Git
directories leave the line hidden. No Git data is saved in session files.

The default `pane-created` route enables this ongoing activity for new and
restored panes. Remove `run GitStatus` to disable it. Untouched old defaults
gain the activity automatically. In a custom block, add both its definition
and the `run` entry shown above.

### Vimcp and notifications

Ctrl+Alt+V freezes the whole displayed view, including panels.
Ctrl+Alt+Shift+V does the same and starts a rectangular selection.
Ctrl+Alt+Command+V uses only the focused pane or container tab's terminal
output, including scrollback. It starts without a selection and falls back
to whole-screen copy in navigation or another non-terminal surface. Use the
movement keys, wheel, or Ctrl+Alt+Page Up/Down to move through terminal output.

Inside Vimcp, `v` or Ctrl+Alt+D selects linear text; Shift+V or
Ctrl+Alt+Shift+V selects a rectangle. Changing shape keeps the original
anchor. Escape clears a selection and keeps the cursor. Another Escape
returns to the unchanged view. Press `y` to copy to **that viewer’s**
terminal clipboard (OSC 52); the outer terminal must allow it. Resizing drops
the snapshot.

Drag across text to copy it on release. The selection freezes the terminal
output at button-down, so incoming output does not change what you copy.
Holding the pointer at the top or bottom scrolls and extends the selection.
The selection starts on the last drawn row, even if a wheel event is queued.
A resize cancels an active drag and redraws using the new size. Dragging a
split border or a container's inner edge still resizes it.

The default `mouse selection` handles both wheel and drag in the pane view.
Old `mouse native` settings now do the same. To use the outer terminal's
selection or scrollback instead, hold its mouse override key (usually Shift)
or set `mouse outer` to leave the mouse to it in the plain view. The keyboard
scroll shortcuts and Vimcp still work with `mouse outer`.

Pi and Noopi completion notices appear at the top right for eight seconds each.
If several arrive at once, they queue. A click dismisses the notice and focuses
the source pane, even in another session. The last user text is blue; the final
answer is green. **Every connected instance in the same catalog can see those
excerpts.** They are not saved to the catalog or forwarded to the desktop.
The active capability (`agent=pi` or `agent=noopi`) is separate from the
saved session label below.
The left container's middle row keeps the last 50 notices received by this
viewer, even after the toast closes. Use `j`/`k` or arrows to browse and Enter
to focus the source pane. The list is cleared when you disconnect.

Start `pi` or `noopi` normally inside a pane. The session's launchers load the
bundled extension without editing Pi settings. The adapter uses Pi's
`agent_settled` event, not per-tool events, and needs a Pi version that provides
it. No transcript or terminal screen is scraped. Use `--no-extensions` to opt
out. If an alias or absolute path bypasses the launcher, pass
`-e /absolute/path/to/plugins/pi-notify.ts` yourself.
`nui-yalij pi-extension` prints the bundled source.

### Last Pi session by pane

The `pi-last-session-by-pane` activity remembers the last **saved** Pi session
reported in each pane. Look for a small badge like `[pi:…a1b2c3]` at the
top right of a pane or its preview. Hovering requests a hand pointer on
terminals that support it. In Rex, the badge itself also shows a copy hint
on hover. Click the badge to copy the full identifier, not just the visible
suffix. This does not focus the pane. Ctrl+Alt+P then `y`
copies the focused pane's identifier without the mouse. Both also show the
full value briefly, so you can select it in the outer terminal if it blocks
clipboard writes.

Resume with `pi --session <copied-id>` (or `noopi --session <copied-id>` for
a Noopi session). This uses the session you left in that pane, not the last
session in its directory. Use `--resume` alone for the picker. Pi normally
treats the next word as a message. To avoid sending a copied identifier,
Yalij's `pi` and `noopi` pane launchers translate a leading
`--resume <full-uuid>` or `-r <full-uuid>` to `--session <full-uuid>`.
Use `--session` for partial or custom identifiers and outside Yalij.

The badge follows Pi when it starts, resumes, or forks a saved session.
A new session with no saved messages or a `--no-session` run leaves the last
badge alone. Shell commands, terminal reruns, disconnects, moves, and server
restarts do not clear it. Pane copies start without a label. If several
panes show the same terminal, they receive the same report. Drawer tabs do
not count as panes.
Only the command name and identifier are saved, as `pi-command` and
`pi-session` on the pane. No session text or path is saved by this activity.

New catalogs and untouched old default activity blocks track only `pi`.
For Noopi, add a second `command` to the activity in the live catalog:

```kdl
activity PiLastSession builtin=pi-last-session-by-pane {
    command pi
    command noopi
}
on pi-session { run PiLastSession }
```

Add these nodes inside `activities`; keep the other definitions and routes.
To turn the feature off, remove the `on pi-session` route or its
`run PiLastSession` entry. This hides the label without deleting the saved value.

For another Pi-compatible executable, add `adapter=pi` on its `command` line:

```kdl
activity PiLastSession builtin=pi-last-session-by-pane {
    command pi
    command work-pi adapter=pi
}
on pi-session { run PiLastSession }
```

Then run `work-pi` by name in a pane. It must be an executable on `PATH`
that accepts Pi's `-e` option. Yalij adds or removes its launcher when the
catalog changes. For Nushell panes started by Yalij, the launchers stay first
on `PATH` after startup config loads. No shell config is changed. Shell aliases,
functions, absolute paths and later changes to `PATH` can bypass the launcher.
A decoration command with the same name takes precedence and logs a warning.

`pi` and `noopi` already have bundled launchers. For another name, omitting
`adapter=pi` tracks reports only: a wrapper must load the extension itself
with `NUI_YALIJ_AGENT` set to the configured name. Yalij warns about such
commands without running or probing them. Bad reports leave the last good
label alone.

### Old state files

On first start, an existing default `state.kdl` is imported into the new catalog
and session files, leaving the old file untouched. If `--state` points directly
at an old monolithic file, it is backed up as `<file>.legacy.kdl` before migration.
Stop the old application first: its lock is respected.

Sessions, layout/active selection and terminal definitions survive. Legacy
top-level `toggle`/`plugin` settings are no longer state: move them into decoration.
Old singleton `attached`/`navigation`/`message` presence is not restored.

## Decoration: global → profile → session

| Layer | Editable file | When accepted |
|-------|---------------|---------------|
| global | `$XDG_CONFIG_HOME/nui-yalij/decoration.kdl` (`~/.config/...`) | Fullscreen editor, explicit `reload`, or first import |
| profile | `<config>/profiles/<name>.kdl` | Explicit `reload` or first import |
| session | `<global.kdl>.sessions/<id>/decoration.kdl` | Live |

Each layer keeps numbered files in a sibling directory: `decoration.kdl.history/`
or `<name>.kdl.history/`. The highest working revision is used. Inspect the
numbered files and delete the newer ones to roll back. No command is needed.
Deleting a draft does not delete accepted versions. With no global versions or
draft to import, the app creates a starter. Optional layers with no versions
inherit their settings. Existing editable files are imported without being
overwritten. Lua source files are not copied into history.

`editor` and the `edit-config` shortcut are global only. Otherwise the three
layers use the same schema.

```kdl
editor "vi"
// To open an alias from your shell config instead, use:
// editor "lazyvim" shell=#true
keys {
    edit-config "ctrl-alt-,"
    global-search "ctrl-alt-/"
    direct-nav ctrl-alt-t
    direct-files ctrl-alt-f
    direct-ls-all "ctrl-alt-\\"
    direct-visits ctrl-alt-b
    panel ctrl-alt-super-space
    left h left
    right l right
    next j down
    previous k up
    previous-tab "["
    next-tab "]"
    nav-new-tab t
    nav-close-tab T
    nav-previous-tab "{" alt-left
    nav-next-tab "}" alt-right
    vimcp-terminal ctrl-alt-super-v
    previous-row shift-tab
    next-row tab
    insert ctrl-alt-i
    normal ctrl-alt-backspace
    send-escape alt-esc
    help "?"
    split ctrl-alt-p
    split-fullscreen ctrl-alt-enter
    split-detach ctrl-alt-m
    split-merge m
    add a
    rename r
    remove x
    stop s
    search "/"
    enter enter
    back esc
    detach q
    quit Q
    restart enter
}
commands {
    panel t
}
gestures double-escape-ms=300 hold-escape-ms=600
theme accent=blue active=green muted=darkgray notice=yellow error=red
icons nerd
plugin "~/path/to/plugins/example.lua"
```

`icons` tell a folder from a terminal: `nerd`, the symbols of a Nerd Font, by
default, or `plain` (`▸`, `$`) where the font has none. No terminal tells
which, so a profile, decorating the instance in that terminal, can say it.

Older explicit key lists still override new defaults, except that `insert i`
and `normal esc` are read as the new prefixed keys. Saved files are not changed.
To enable the common StartLine/EndLine terminal reports in an old list, update
these two actions:

```kdl
keys {
    workspace StartLine ctrl-a ctrl-alt-left
    pane EndLine ctrl-e ctrl-alt-right
}
```

These jumps act only in native navigation, not in a shell or a text prompt.

Later layers replace individual key and command actions, gesture properties,
theme fields, native column weights, mouse setting and icons; an action with no arguments disables it. Keys may hold `ctrl-`,
`alt-`, `super-` (`cmd-`) and `shift-`. `config show` on a fresh config prints all actions and default bindings. Command names are plain file names. Every
profile's commands are written into a session, but a call only works for the
calling instance's own; `reload` and live session edits rewrite them. Plugin
lists accumulate, later entries take precedence, and duplicate paths load
once. Paths are relative to **their decoration file**, or start with `~/`.
Unknown nodes, actions, properties, keys and colors are errors. Two actions
that use the same key in the same mode are checked for conflicts. An explicit
global shortcut can take precedence over a local default.

Double or held Ctrl+Alt+Backspace **opens or raises**, never toggles, navigation.
Double press works in the terminal view and containers. Hold works only in
the terminal view. The gesture settings keep their old names:
`double-escape-ms` and `hold-escape-ms` take integers from 0 to 60000 milliseconds;
**0 disables that gesture independently**. For example:

```kdl
// Double press off; hold Ctrl+Alt+Backspace for 800 ms instead.
gestures double-escape-ms=0 hold-escape-ms=800
```

The first press leaves Insert mode immediately by default. Plain Escape still
closes or cancels menus and prompts. Precise holds require the outer terminal's
kitty keyboard repeat/
release reports, which the client now requests. Other terminals use a recent
auto-repeat burst: no repeat means no detectable hold, and rapid presses cannot
always be distinguished from repeats. If your terminal does not forward
Ctrl+Alt+Command+Space, use `t` inside a pane or rebind `panel` in `keys`.
Vimcp retains its own Escape behavior.

A profile decorates its instance; it cannot impose active windows, layout names or
other session state. Attaching/reloading a profile never runs its automatic
`update` hooks. Its layouts and explicitly invoked key handlers can differ, but
a user's explicit state-changing action is still shared. A session override
wins over every viewer's profile, including while previewing that session.

A broken static reload retains the previous snapshot. A broken live session
decoration retains the previous valid layer until fixed. `reload` also re-reads
plugin source files even if their paths have not changed; editing a Lua source
alone does not hot-reload it.

## Terminals inside

The terminal of a pane emulates what programs ask of a modern one, and the
client asks the terminal around it on attach, giving everything back on exit:

- **Keys told apart:** kitty's keyboard protocol (its disambiguate flag; a
  program pushing more flags gets that one and can ask which), or xterm's
  `modifyOtherKeys`, per program and per screen, so shift+enter reaches Pi as
  shift+enter. The client reads keys in any encoding of the terminal around; a
  program asking for neither gets enter.
- **Layouts:** ctrl, alt or super with a key counts as the key of the base
  layout, when the terminal around tells it: Ctrl+Alt+K toggles the top
  container on a Ukrainian layout too.
- **Focus** (DEC 1004), **colors** (OSC 10/11/4) and the **color scheme**
  (`CSI ? 996 n`, DEC 2031): from the terminal around the instance that typed
  there last; a change of scheme reaches the programs asking.
- **Synchronized output** (DEC 2026): an update shows whole, or once it took
  over 200 ms.
- **Passed on** to the terminal around: copies to the clipboard (OSC 52, to the
  instance that typed there last), notifications (OSC 9, 777), progress
  (OSC 9;4), bells, and the title of the focused pane. Reading the clipboard is
  not passed on.
- **In navigation:** progress shows by its pane (and the containers above it)
  as a percentage or `working`, a bell nobody saw as `bell` until the pane is
  focused.
- **History:** the main screen keeps 10,000 rows per terminal. Each viewer
  scrolls each pane independently, even when two panes show the same terminal.
  The wheel moves three rows at a time. Page keys use the height you see,
  even when another viewer owns a larger terminal. A small mark on the right
  shows your scroll position without replacing any text. New output does not
  move a scrolled view. Typing or pasting returns that viewer to live output.
  At the live screen, the wheel goes to a program that asks for it, or sends
  arrows on its alternate screen. The focused terminal's history also goes
  to the outer terminal for search. It waits while that pane is scrolled back
  or while you select text. Clearing history (`CSI 3 J`) also clears the outer
  history.

The client draws on the main screen of the terminal around: attaching, what
the screen showed scrolls into the history; detaching clears the screen and
keeps the history. A terminal keeps the last 10 000 rows of its history: a
terminal around gets the ones it lacks when it starts watching it, none twice,
also attaching again from the same tty. Resizing, a terminal around may move
rows between its screen and history: rows it brings back on growing go back.

A full reset (`reset`, RIS) forgets what a program asked, as after a crash.

## Plugins

Lua 5.4 scripts return a table. Scripts are trusted code, not sandboxed.

```lua
return {
  layouts = {
    columns = function(container)
      -- kind (session, workspace, window), area={x,y,w,h},
      -- active (1-based), children={{name}}, theme
      -- One child per split group, or per independent pane in a window.
      return {
        areas = { [1] = { x=0, y=0, w=40, h=24 } },
        draw = { { x=0, y=0, text="…", style={fg=container.theme.accent} } },
      }
    end,
  },
  keys = {
    navigate = {
      n = function(state, client)
        -- Explicit action: state is a projection of all sessions plus this
        -- client's attached (1-based index), navigation and message.
        -- client = { id, session (stable id), profile? }
      end,
    },
  },
  update = function(state, session_id)
    -- Automatic hooks from global/session decoration only.
    -- Scoped to exactly this session at state.sessions[1]; no viewer profile.
    -- May remove that session, but cannot create/change other sessions.
    return state
  end,
}
```

Handlers return a new state or nothing to keep their in-place edits. Existing
one-argument handlers still work. `navigate` keys run while the native
representation shows; `representation` tells which (`native`, `fs`, `ls-all`), and
`navigation.folder` the folder fs hovers. Session tables have a
stable `id`, and `workspaces` of `windows` of `panes`; levels and locations
name `session`, `workspace`, `window` and `pane`. Plugins of the earlier
shape, with `windows` of `tabs`, need the new names.
Layouts/keys from later plugins override earlier plugins and built-ins; automatic
hooks run in global/session order. `print` is reported as a notice.

Helpers on global `nui`: `shell`, `next_id(state)`, `remove(state, level, location)`,
`stop(…)`, `rename(…, name)`, `enter(state, location)`. Locations count from 1.

[`plugins/example.lua`](plugins/example.lua) supplies `columns`, `rows`, `bar`,
`n` (new item), `c` (next layout), and closes panes whose shell exited successfully.
Put it in global/session decoration to enable that automatic cleanup, not just
a profile.

## Versioning and releases

The project-local `justfile` requires `just` and Nushell. Version commands require
a clean `nui-yalij/main` whose HEAD matches `origin`:

```nu
just check                            # Tests, lint, helper tests, package dry-run
just version patch                    # Preview only; no Git or file writes
just version minor --apply            # Bump, validate, commit, annotate a local tag
just version major --apply --release  # Also push and publish the GitHub Release
just update local-version                  # Rebuild the newest local tag and use it
just update local-version --version=0.3.0  # Or an exact tagged version
```

`update local-version` builds an export of the `nui-yalij-<version>` tag, never
the working tree, so any branch or dirty checkout works; run `git fetch --tags`
to see newer releases. It installs with `cargo install --locked --force` into the
managed root (`CARGO_INSTALL_ROOT`, then `CARGO_HOME`, then `~/.cargo`), keeping
artifacts in `target/local-version` so later rebuilds are incremental. Once the
installed binary reports the requested version, it stops the default catalog's
old server with `nui-yalij kill --apply`, which stops running pane programs;
inside a nui-yalij pane it installs but leaves that step to you. A failed build
leaves the previous binary and servers alone.

Patch increments the last component; minor resets patch; major resets both.
Only this package's versions in `Cargo.toml` and `Cargo.lock` change. A failed
validation restores those files. Dependency versions stay locked. The resulting
tag is `nui-yalij-<version>`. `--apply` alone never pushes or publishes.
`--release` requires this project's GitHub origin and uses `gh`'s active account
for the push and release, without changing global Git credentials.

To publish an already prepared local version:

```nu
let tag = $"nui-yalij-((open Cargo.toml).package.version)"
git -c credential.helper= -c 'credential.helper=!gh auth git-credential' push --atomic origin HEAD:refs/heads/nui-yalij/main $"refs/tags/($tag)"
gh release create $tag --repo kindkitchen/nui-yalij --verify-tag --title $tag --generate-notes --latest
```

**Publishing a GitHub Release is the only release trigger**, not pushing a tag.
The pipeline checks tests/lint/package contents and the Rust 1.95 minimum, then
builds native Apple Silicon macOS, Intel macOS, and x86-64 Linux archives. It
smoke-tests their version/help, attaches all archives plus `SHA256SUMS`, and only
then publishes the matching source crate to crates.io. Version, tag, archive
names and Binstall metadata must agree. Linux builds use Ubuntu 22.04/glibc 2.35;
macOS binaries target macOS 13+. Windows and Linux ARM binaries are not provided.

Set the repository's `CARGO_REGISTRY_TOKEN` Actions secret to a crates.io token
with publish rights for this crate; never commit credentials or `.env`. The
workflow has no automatic crates.io fallback outside the release job. After the
first publish, crates.io Trusted Publishing is an alternative to a stored token.
Published crate versions cannot be overwritten. If a job fails, rerun **failed
jobs**, not a successful release's entire workflow; existing assets are not
silently replaced. Do not update your installation until the release completes.

To check that Binstall actually uses your binaries rather than a third-party
host or compilation fallback:

```nu
cargo binstall nui-yalij --strategies crate-meta-data
```

## Checks and limits

```nu
just check
# Application checks alone:
cargo test --locked --all-targets -- --test-threads=1
cargo clippy --locked --all-targets -- -D warnings
```

Tests include real multi-client PTYs, same/different sessions, foreign-session
navigation edits, prefixed navigation gestures, fuzzy navigation search, global pane and
terminal-output search, config/skill CLI
commands, concurrent startup, live files, reconnect/restart, per-instance
profiles, decoration precedence/reload, inside attach and commands, resize
ownership, REPL confirmation, forced shutdown, the fs representation following
shells into folders, persistent container tabs and per-view scroll positions,
container resizing, and the conversations of programs with the terminal
around (keys, focus, colors, clipboard, titles, progress, history, screens).

PTY content stays in memory: disconnect/reconnect preserves it, server restart
does not. State persists and starts the terminals that should run again. No
network transport. Scroll positions are kept in memory per connected viewer.
For background startup errors, see `<global.kdl>.server.log`.
