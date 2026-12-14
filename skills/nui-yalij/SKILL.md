---
name: nui-yalij
description: Explain and configure nui-yalij, a Unix terminal multiplexer with shared sessions, layered KDL configuration, and fuzzy pane navigation. Use when editing its config, key bindings, navigation gestures, themes, profiles, or plugins.
---

# nui-yalij

nui-yalij (yazi + zellij) is a Unix terminal multiplexer, not a library.
One background coordinator owns independent session servers and their PTYs.
Clients can share a session; disconnecting a client leaves programs running.
The hierarchy is **Session -> Workspace -> Window -> Pane**. A pane shows a
terminal; several panes may show the same terminal. Active selections and
structure are shared, but navigation/search and the profile are per instance.

## Inspect first

Use the installed executable, or `cargo run --` from its source checkout:

```nu
nui-yalij --version
nui-yalij help
nui-yalij config path
nui-yalij config show
nui-yalij config check
nui-yalij list
```

These commands do not start a server. `config show` prints a pending draft,
the newest revision, or a default template. `config check` checks the global
and profile syntax, settings, key conflicts, and plugin loading without saving.
The running server also checks session overrides and active plugin behavior.
`nui-yalij skill` prints this complete skill without installing or writing it.

Ask which catalog/config directory and profile the user uses. Do not assume
that a default path is their actual one. `--config DIR` chooses the config
root, `--state FILE` chooses a session catalog, and `--profile NAME` chooses
this client's profile. Shells inside panes inherit `NUI_YALIJ_CONFIG` and
`NUI_YALIJ_STATE`, so these commands default to that pane's configuration/catalog.
There is no inherited profile: a shared terminal can have viewers with different
profiles. Supply `--profile NAME` explicitly when configuring one.

## Configuration, not session state

Configuration is called **decoration**. The layers have the same KDL schema
apart from the global-only `editor` and `edit-config` shortcut:

1. Global: `$XDG_CONFIG_HOME/nui-yalij/decoration.kdl`, falling back to
   `~/.config/nui-yalij/decoration.kdl` (or `DIR/decoration.kdl` with `--config`).
2. Profile: `DIR/profiles/NAME.kdl`, selected with `--profile NAME`.
3. Session: `<global-state-file>.sessions/<stable-session-id>/decoration.kdl`.

Later layers override individual key/command actions, gesture settings, theme
fields, and icons. Plugin lists accumulate; later plugins take precedence.
Missing files/settings use defaults. A session override wins over profiles.

Control+Alt+, opens the global config in a private fullscreen editor. The
first line of the starter is `editor "vi"`; use a program and optional
arguments there. A commented example follows it: `editor "lazyvim" shell=#true`
opens an alias through a new interactive `$SHELL`, only when settings open.
`config check` does not run that shell. Save and exit to validate and apply.
Invalid edits leave the live config intact. The failed editor draft remains
under `DIR/.edits/`.

For manual edits, use the draft paths above. Global/profile drafts are imported
once, or applied with `nui-yalij reload`. Session drafts are checked live.
Editing Lua source also needs `reload`. Each accepted draft gets a numbered
file in a sibling `.kdl.history/` directory, for example
`DIR/decoration.kdl.history/00000001.kdl`. Delete newer revisions to roll back.
Deleting the editable draft does not remove its accepted versions. If global
history is empty, the app creates a starter. Profiles and sessions inherit
settings when their history is empty.

Before any edit, inspect the existing file and preserve unrelated settings.
Get approval before creating/changing files, attaching, reloading, or executing
lifecycle commands. To create a starter without overwriting an existing file:

```nu
nui-yalij config init                         # Preview only
nui-yalij config init --apply                 # After approval
nui-yalij --profile work config path
nui-yalij --profile work config init --apply  # Only when requested
```

Prefer small override files rather than copying every default. Example:

```kdl
keys {
    panel f1
    search "/"
    next j down
    previous k up
    back esc
}
gestures double-escape-ms=300 hold-escape-ms=600
commands {
    panel t
}
theme accent=blue active=green muted=darkgray notice=yellow error=red
icons plain
// plugin "~/path/to/plugin.lua"
```

KDL nodes need newlines or semicolons between them. Quote punctuation such as
`"/"`, `"["`, `"]"`, and paths. Unknown nodes, actions, properties, keys, and
colors are errors; do not invent settings.

### Keys and gestures

`keys` actions and defaults:

```kdl
keys {
    edit-config "ctrl-alt-,"
    global-search "ctrl-alt-/"
    direct-nav ctrl-alt-t
    direct-files ctrl-alt-f
    direct-ls-all "ctrl-alt-\\"
    direct-visits ctrl-alt-b
    scroll-up ctrl-alt-pageup
    scroll-down ctrl-alt-pagedown
    panel ctrl-alt-super-space
    "container:left" ctrl-alt-h
    "container:bottom" ctrl-alt-j
    "container:top" ctrl-alt-k
    "container:right" ctrl-alt-l
    search "/"
    left h left
    right l right
    next j down
    previous k up
    previous-tab "["
    next-tab "]"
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
    enter enter
    back esc
    detach q
    quit Q
    restart enter
    workspace Home ctrl-a ctrl-alt-left
    pane End ctrl-e ctrl-alt-right
    visits
    raise K
    lower J
    select space
    cut d
    copy y
    paste p
    paste-before P
    vimcp ctrl-alt-v
    vimcp-block ctrl-alt-shift-v
    select-text v ctrl-alt-d
    select-block V ctrl-alt-v
    copy-text y
}
```

Each action replaces its inherited list. An action with no arguments disables
it, e.g. `keys { search; }`. Supported modifiers: `ctrl-`, `alt-`, `super-`,
`shift-`; named keys include `esc`, `enter`, arrows, and `f1` through `f12`.
Text prompts use literal input rather than navigation remappings. Old `insert i`
and `normal esc` entries are read as the new prefixed keys.

Ctrl+Alt+Space toggles keyboard pass-through for this client. When on, other
keys and pasted text go to the settings editor, focused terminal tab, or
active pane, even in Normal mode or over a menu. The toggle is reserved.

`gestures` keeps two old property names, each **0..60000 milliseconds**:

- `double-escape-ms=300`: two fast Ctrl+Alt+Backspace presses open navigation.
- `hold-escape-ms=600`: holding Ctrl+Alt+Backspace in the main view opens navigation.
- **0 disables that gesture independently.** For example,
  `gestures double-escape-ms=0 hold-escape-ms=800` keeps only the hold.

Gestures open or raise navigation. They do not toggle it. The first
Ctrl+Alt+Backspace press switches to Normal mode. Use Ctrl+Alt+I to return to
Insert. Plain `i` and Escape go to the program in Insert mode. Alt+Escape can
also send Escape to the main pane without changing mode. `?` opens shortcut
help outside Insert mode; `/` filters it. Kitty keyboard event reports allow
precise holds. Other terminals need auto-repeat. Use `t` inside a pane or
rebind `panel` if the terminal does not forward Ctrl+Alt+Command+Space.

### Other settings

- `native-columns 2 3 4 5 10`: relative widths for sessions, workspaces, windows, panes and preview.
- `mouse selection` handles wheel scrolling and drag-to-copy. Old `mouse native` settings do the same. Use `mouse outer` to leave the mouse to the outer terminal in the plain view.
- `commands { panel t; }`: shell command names, available only inside panes.
  A command with no names disables it. Names are plain file names, not paths.
- `theme`: only `accent`, `active`, `muted`, `notice`, `error`, with valid
  ratatui colors such as `blue`, `darkgray`, or `"#88aaff"`.
- `icons nerd` (default) or `icons plain` for fonts without Nerd Font glyphs.
- `plugin PATH`: trusted Lua 5.4 code, not sandboxed. Paths resolve relative to
  the decoration file; `~/` expands to HOME. Never add an untrusted plugin.

Validate with the same `--config`/`--profile` arguments, then reload only after
approval. If a setting appears ignored, inspect later profile/session overrides.
Do not change `global-state.kdl` or session `state.kdl` to configure appearance,
keys, or gestures: those files are authoritative shared session state.

## Navigation and search

Ctrl+Alt+Command+Space or `t` inside a pane opens navigation. Press
Ctrl+Alt+Backspace twice to open or raise it from a pane or container.
Holding that chord opens it from the main view.
`[`/`]` cycle native hierarchy, the filesystem tree, and the two LsAll
sort tabs. `Ctrl+Alt+\` opens LsAll fullscreen. In LsAll, brackets change
the sort (path or workspace + window), h reverses it, l toggles panes/frames,
and j/k browse. A frame is a single pane or one entire split group.
In native navigation, `h/j/k/l` or arrows move; Enter on a window or
workspace follows its active pane. Escape
returns to the original attachment.
`r`, `a`, `x`, `s` rename/add/remove/stop in native navigation.
`q` disconnects only this instance; **`Q` stops the entire catalog**.
If the active terminal has stopped or exited before attach, navigation opens
at that pane. Enter restarts it; move to another pane to leave it stopped.
A client from another release cannot attach to a running server. Use the same
release or stop that catalog's server before reopening it. Stopping a server
ends its running pane programs.

`/` in either representation starts a live pane search across every session.
It is literal text during rename/create prompts. Search matches names at every
level, cwd paths, terminal programs/titles, commands, and arguments. No external
`fzf` executable is required. Matching is Unicode-aware, fuzzy-ranked, and smart
case (uppercase makes a term case-sensitive). Space-separated terms are ANDed
and may match different fields; `|` joins alternative terms. `'text` is exact
substring, `^text` prefix, `text$` suffix, and `!text` excludes matching fields.

Rename, create, and search share an editor. Left/Right and Home/End move the
caret. Backspace/Delete removes the previous/next grapheme. Ctrl+U clears and
paste inserts at the caret. Escape cancels search and **Enter freezes the
result list**, not opens a pane.
Then j/k or arrows browse and another Enter opens the selected pane. `/`
re-edits the query; Escape leaves results for normal navigation. The original
terminal stays visible below the search panel. New panes do not join a frozen
list; deleted targets are removed rather than replaced by unrelated panes.

Ctrl+Alt+/ opens the global popup from any view. It searches pane and terminal
tab names, working directories, and visible or retained terminal output in
three separate columns. Name and location are fuzzy; content is literal.
Tab switches between typing and browsing. h/l switch columns, j/k browse,
Enter opens the selection, and Esc returns. Shared tabs open over the origin
pane in their session; local tabs go to the pane that owns them.

## Prototype activities, panels and Pi

An activity is a built-in action or script in the catalog. Each `on` event
lists its ordered `run` entries. Welcome runs on pane creation. Script paths
resolve from the catalog. Treat catalogs with scripts as trusted code, not just data. Missing
scripts warn without removing their definitions. Do not install scripts for a user.

The default `GitStatus` activity (`builtin=git-status` on `pane-created`)
checks worktrees in the background. The compact line shows unchanged gray,
added green, modified blue, deleted red and conflicts yellow. Solid changes
are staged, broken ones unstaged. ◇/◆ mark clean/changed submodules.
Remove `run GitStatus` from the route to disable it.

Navigation overlays the terminal. Home/End, Ctrl+A/E, or Ctrl+Alt+Left/Right
jump to the workspace or active pane. Space marks panes or windows; d/y
cut/copy them; p/P paste after/before, or append/prepend
at the parent. Escape clears marks. Cut preserves a process inside its session;
copy starts fresh terminals. Ctrl+Alt+P then `s` makes a top/bottom split;
`v` makes a left/right split. Drag the divider to set its saved size.
A frame names each visible split pane and highlights focus. A single visible
pane has no frame title. Click a pane or its frame to focus it. After
Ctrl+Alt+P, `hjkl` or arrows move focus, `r` renames, and `x` closes.
Enter confirms a rename or close; Esc cancels. These edits go through saved
session state. Ctrl+Alt+Enter toggles viewer-only fullscreen. Ctrl+Alt+M
detaches the focused pane after its group. Native navigation shows split
markers. Use `m` on a pane and Enter on another pane in the same session to
merge; Escape cancels. Both moves preserve the running terminal.
Ctrl+Alt+H/J/K/L toggles the left/bottom/top/right
container. The bottom shows frame visits; J/K reorder the recent list only.
Switches within one split group do not affect visits. The right shows LsAll.
The left shows recent notifications, including dismissed toasts. Browse with
j/k or arrows and press Enter to focus the source. Excerpts are not saved.
The front has a `▸` marker. Toggle another to raise it; toggle the front one to
close it. Side containers use `width`; top/bottom use `height`. Rebind
navigation and named placements separately with
`keys { panel f1; "container:extra" f2 }`.

Tab and Shift+Tab focus the terminal rows above and below the middle content.
The top row is shared across the session and starts with a tab at `/`. The
bottom row belongs to the current pane and starts with a tab in its directory.
Use `[`/`]` to switch tabs and `a`/`r`/`x`/`s` to add, rename, delete, or stop.
Use K/J to move a tab or d and p/P to cut and paste within its row. Press
Ctrl+Alt+I to type. Ctrl+Alt+Backspace returns to Normal mode without hiding
the tab. Only the focused row
has a heavy colored rule and a reversed tab. In insert mode its rule ends
with `INSERT`, and the container's line takes the `active` color. The session
saves the focused row, selected tabs, and their modes. Tabs keep running when
hidden or when a client disconnects. The wheel and Ctrl+Alt+Page Up/Down scroll
tab output for that viewer. Page keys use the height of the visible tab.
A container is a drawer: flush with the screen edges, with one line facing
the terminal. Hovering the line highlights it and requests a resize cursor.
Dragging it resizes the container in the session file; the catalog size stays
the default.

Ctrl+Alt+V enters Vimcp with no selection. Move with hjkl/arrows. Select
linear text with `v` or Ctrl+Alt+D, or a rectangle with Shift+V or Ctrl+Alt+V.
Repeating the command keeps the anchor. Press `y` to copy. Dragging freezes
the displayed text and copies it on release, even in a scrolled pane or tab.
Escape clears the selection first, then leaves Vimcp.

Normal `pi` and `noopi` launches inside panes load the bundled notice adapter.
`nui-yalij pi-extension` prints its source. Each settled run shows a clickable
notice for eight seconds. Everyone attached to that catalog can see the user
and answer excerpts. No global Pi settings are changed. `--no-extensions`
opts out.

`pi-last-session-by-pane` saves the last resumable Pi session identifier in
each pane, even after its terminal or the server restarts. The top-right
badge also appears in pane previews. Click it, or press Ctrl+Alt+P then `y`
for the focused pane, to copy and briefly show the full identifier. The
outer terminal must allow clipboard writes. Use `pi --session <copied-id>`.
This does not use or change the directory's most recent session.
Use `--resume` alone for the picker. Pi treats a following identifier as a
message. Yalij's `pi` and `noopi` pane launchers guard against this mistake
only for a leading `--resume <full-uuid>` or `-r <full-uuid>`.
Add `command noopi` to the `PiLastSession` activity in
the live catalog to track it as well; keep `on pi-session { run PiLastSession }`.
Use `noopi --session <copied-id>` for that label. For another Pi-compatible
executable, add `command work-pi adapter=pi` and run `work-pi` by name in a
pane. It must accept Pi's `-e` option. In Nushell panes, Yalij keeps its launchers
first on `PATH` after shell startup, without editing shell config. Aliases,
functions and absolute paths can bypass them.

## Safety

Do not install/update/uninstall, publish, stop servers, or rewrite session state
unless explicitly requested. Lifecycle commands observe without `--apply`, but
`uninstall --apply` is destructive. `update [version] --apply --relaunch` can
run inside a connected pane. It installs and verifies the new binary first.
It then restarts only that catalog and reopens the initiating viewer in place.
Running programs in that catalog stop, and its other viewers disconnect.
`reload` changes every connected viewer's
static config snapshot; confirm that effect before running it.
