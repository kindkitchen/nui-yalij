//! Drawing: shared session state and client presence, styled by decoration.

use std::{
    cmp::Ordering,
    collections::{HashMap, VecDeque},
    num::NonZeroU16,
    path::Path,
    time::Instant,
};

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, Widget},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::activity::Activities;
use crate::agent::PiSession;
use crate::container::{Row, Tabs};
use crate::decoration::{Decoration, Theme};
use crate::folders::{self, Item, Tree, View};
use crate::global_search::{COLUMNS, Popup, Results};
use crate::layout::{Draw, Scene};
use crate::line_input;
use crate::nav::ls_all::{Browser, Settings};
use crate::panels::{Edge, visits::Order as VisitOrder};
use crate::runtime::{Mark, Screens, Viewport, lock};
use crate::state::{
    Level, Location, Navigation, Nui, Operation, Place, Search, StateRepresentation, Status,
    Terminal,
};

/// The keys of a representation: the fs one is only moved in.
fn hints(d: &Decoration, representation: StateRepresentation) -> String {
    let operations = match representation {
        StateRepresentation::Native => format!(
            "  {} workspace  {} pane  {} add  {} rename  {} remove  {} stop  {} merge",
            d.hint("workspace"),
            d.hint("pane"),
            d.hint("add"),
            d.hint("rename"),
            d.hint("remove"),
            d.hint("stop"),
            d.hint("split-merge")
        ),
        StateRepresentation::Fs => String::new(),
        StateRepresentation::LsAll => return list_hints(d),
    };
    format!(
        "{}{}{}{} move  {} go  {}{} tabs{operations}  {} search  {} back  {} detach  {} shutdown",
        d.hint("left"),
        d.hint("next"),
        d.hint("previous"),
        d.hint("right"),
        d.hint("enter"),
        d.hint("previous-tab"),
        d.hint("next-tab"),
        d.hint("search"),
        d.hint("back"),
        d.hint("detach"),
        d.hint("quit")
    )
}

/// The view: the scene of the attached session, with the cursor of the
/// focused pane. Show how to restart it when there is no screen left.
pub fn view(
    frame: &mut Frame,
    nui: &Nui,
    runtime: &impl Screens,
    scene: &Scene,
    cursor_visible: bool,
    d: &Decoration,
    scrolls: &HashMap<Place, Mark>,
) -> HashMap<Place, Mark> {
    let here = nui.location();
    let mut tops = HashMap::new();
    for shown in &scene.panes {
        let area = scene.frame(shown).body;
        let focused = cursor_visible && Some(shown.at) == here;
        let buffer = frame.buffer_mut();
        let place = Place::at(nui, Level::Pane, shown.at);
        let scroll = place.and_then(|at| scrolls.get(&at).copied());
        let view = pane(buffer, nui, runtime, shown.at, area, scroll);
        if let (Some(place), Some(view)) = (place, view) {
            tops.insert(place, view.top);
        }
        if let Some(cursor) = view.and_then(|v| v.cursor).filter(|_| focused) {
            frame.set_cursor_position(cursor);
        } else if focused
            && !area.is_empty()
            && let Some(terminal) = nui.shown(shown.at).filter(|t| t.status != Status::Running)
            && runtime.screen_at(shown.at.session, terminal.id).is_none()
        {
            let (mut text, color) = status(terminal, &d.theme);
            let key = d.hint("restart");
            if key != "unbound" {
                text.push_str(&format!(" · {key}: restart"));
            }
            buffer.set_stringn(area.x, area.y, text, usize::from(area.width), color);
        }
    }
    let buffer = frame.buffer_mut();
    draws(buffer, &scene.draws);
    for grip in &scene.grips {
        let symbol = match grip.axis {
            crate::split::Axis::Horizontal => "─",
            crate::split::Axis::Vertical => "│",
        };
        for y in grip.line.y..grip.line.bottom() {
            for x in grip.line.x..grip.line.right() {
                let cell = &mut buffer[(x, y)];
                cell.reset();
                cell.set_symbol(symbol).set_fg(d.theme.muted);
            }
        }
    }
    tops
}

/// Visible badges in the current drawing, with the original identifiers for hit testing.
pub struct PaneBadges<'a> {
    activities: &'a Activities,
    git: &'a crate::git_status::Watcher,
    pub hits: Vec<(Rect, String)>,
}

impl<'a> PaneBadges<'a> {
    pub fn new(activities: &'a Activities, git: &'a crate::git_status::Watcher) -> Self {
        Self {
            activities,
            git,
            hits: Vec::new(),
        }
    }

    pub fn cover(&mut self, area: Rect) {
        self.hits.retain(|(rect, _)| !area.intersects(*rect));
    }

    /// Keep a visible action even when the terminal ignores pointer-shape requests.
    /// Draw last, using exactly the same exposed cells that accept a click.
    pub fn hover(&self, buffer: &mut Buffer, pointer: Option<Position>, theme: &Theme) {
        let Some(p) = pointer else { return };
        let Some((hit, _)) = self.hits.iter().rev().find(|(area, _)| area.contains(p)) else {
            return;
        };
        let style = Style::new().fg(theme.active).bold().reversed().underlined();
        let width = usize::from(hit.width);
        let hint = if width >= 13 { "Click to copy" } else { "Copy" };
        if width < hint.len() {
            buffer.set_style(*hit, style);
        } else {
            buffer.set_string(hit.x, hit.y, format!("{hint:^width$}"), style);
        }
    }

    pub fn bottom_in(&self, area: Rect) -> Option<u16> {
        self.hits
            .iter()
            .filter(|(rect, _)| area.intersects(*rect))
            .map(|(rect, _)| rect.bottom())
            .max()
    }

    /// Draw on the top right of a pane or preview. Return the reserved width.
    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        pane: Option<(&Nui, Location)>,
        theme: &Theme,
        blocked: &[Rect],
    ) -> u16 {
        let Some((nui, at)) = pane else { return 0 };
        let report = nui.pane(at).and_then(|p| p.pi_session.as_ref());
        let reserved = self.pi(buffer, area, report, theme, blocked);
        let room = Rect {
            width: area.width - reserved,
            ..area
        };
        let status = nui.shown(at).and_then(|t| self.git.get(t.cwd.as_deref()?));
        if let Some(status) = status {
            reserved + git_bar(buffer, room, *status, theme, blocked)
        } else {
            reserved
        }
    }

    fn pi(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        report: Option<&PiSession>,
        theme: &Theme,
        blocked: &[Rect],
    ) -> u16 {
        let Some(report) = report.filter(|r| self.activities.tracks_pi(&r.command)) else {
            return 0;
        };
        if area.is_empty() {
            return 0;
        }
        let n = report.id.len().saturating_sub(6);
        let suffix = &report.id[n..];
        let ellipsis = if n > 0 { "…" } else { "" };
        let command = if report.command.len() <= 12 {
            &report.command
        } else {
            "Pi"
        };
        let mut text = format!("[{command}:{ellipsis}{suffix}]");
        if text.width() > usize::from(area.width) {
            text = format!("[{ellipsis}{suffix}]");
        }
        if text.width() > usize::from(area.width) {
            text = if area.width >= 3 { "[…]" } else { "…" }.into();
        }
        let width = text.width() as u16;
        let hit = Rect::new(area.right() - width, area.y, width, 1);
        if blocked.iter().any(|rect| rect.intersects(hit)) {
            return 0;
        }
        Clear.render(hit, buffer);
        buffer.set_string(hit.x, hit.y, text, Style::new().fg(theme.accent).reversed());
        self.hits.push((hit, report.id.clone()));
        width
    }
}

/// One narrow line in the existing title. An unframed terminal only lends
/// blank cells, never a row of terminal output or space used by a Pi badge.
fn git_bar(
    buffer: &mut Buffer,
    area: Rect,
    status: crate::git_status::Status,
    theme: &Theme,
    blocked: &[Rect],
) -> u16 {
    let extra = u16::from(status.submodules);
    let width = area.width.saturating_sub(12 + extra).min(14);
    if area.is_empty() || width < 8 {
        return 0;
    }
    let bar = Rect::new(area.right() - width - extra, area.y, width + extra, 1);
    if blocked.iter().any(|r| r.intersects(bar))
        || (bar.x..bar.right()).any(|x| buffer[(x, bar.y)].symbol() != " ")
    {
        return 0;
    }
    let styles = [
        ("─", theme.muted),
        ("━", Color::Green),
        ("╍", Color::Green),
        ("━", Color::Blue),
        ("╍", Color::Blue),
        ("━", Color::Red),
        ("╍", Color::Red),
        ("╳", Color::Yellow),
    ];
    let mut x = bar.x;
    for ((symbol, color), count) in styles.into_iter().zip(status.widths(width.into())) {
        if count > 0 {
            buffer.set_string(x, bar.y, symbol.repeat(count), color);
            x += count as u16;
        }
    }
    if status.submodules {
        let (symbol, color) = if status.dirty_submodule {
            ("◆", theme.notice)
        } else {
            ("◇", theme.muted)
        };
        buffer.set_string(x, bar.y, symbol, color);
    }
    bar.width
}

pub fn pane_title(buffer: &mut Buffer, area: Rect, name: &str, active: bool, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    Clear.render(area, buffer);
    let look = rule(buffer, area, active.then_some(theme.active), theme);
    let mark = if active { "▸" } else { "·" };
    buffer.set_stringn(
        area.x,
        area.y,
        format!("{mark} {name} "),
        usize::from(area.width),
        look.title,
    );
}

/// The exact value stays visible briefly if the surrounding terminal ignores clipboard writes.
pub fn pi_session_tip(frame: &mut Frame, id: &str, theme: &Theme) -> Option<Rect> {
    let screen = frame.area();
    if screen.width < 3 || screen.height < 4 {
        return None;
    }
    let w = screen.width.min((id.len() as u16 + 2).max(23));
    let h = (id.len().div_ceil(usize::from(w - 2)) as u16 + 2).min(screen.height - 1);
    let area = Rect::new(screen.right() - w, screen.y + 1, w, h);
    let lines: Vec<_> = id
        .as_bytes()
        .chunks(usize::from(w - 2))
        .map(|part| Line::raw(std::str::from_utf8(part).expect("session identifiers are ASCII")))
        .collect();
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(popup_block(" Last Pi session ", theme)),
        area,
    );
    Some(area)
}

/// Paint the drawer and lay out the global, content and local rows.
pub fn container(
    frame: &mut Frame,
    area: Rect,
    panel: &crate::panels::Panel,
    active: bool,
    row: Row,
    insert: bool,
    d: &Decoration,
) -> [Rect; 3] {
    frame.render_widget(Clear, area);
    let mark = if active { "▸" } else { "·" };
    let hint = if insert {
        format!("{}: normal", display_key(d.hint("normal")))
    } else if row == Row::Content {
        format!("{}: rows", d.hint("next-row"))
    } else {
        format!(
            "{}: insert · {}: rows",
            display_key(d.hint("insert")),
            d.hint("next-row")
        )
    };
    let title = format!(" {mark} {} · {hint} ", panel.name);
    let style = if active {
        Style::new().fg(focus(&d.theme, insert)).bold()
    } else {
        Style::new().fg(d.theme.muted)
    };
    let chrome = panel.chrome(area);
    let buffer = frame.buffer_mut();
    if let Some(line) = chrome.line {
        let symbol = match (chrome.edge, active) {
            (Edge::Top | Edge::Bottom, true) => "━",
            (Edge::Top | Edge::Bottom, false) => "─",
            (Edge::Left | Edge::Right, true) => "┃",
            (Edge::Left | Edge::Right, false) => "│",
        };
        for position in line.positions() {
            buffer[position].set_symbol(symbol).set_style(style);
        }
    }
    if !chrome.title.is_empty() {
        // On its line, the title starts after one cell of it, as row names do.
        let indent = u16::from(chrome.line == Some(chrome.title)).min(chrome.title.width);
        buffer.set_stringn(
            chrome.title.x + indent,
            chrome.title.y,
            title,
            usize::from(chrome.title.width - indent),
            style,
        );
    }
    container_rows(area, panel, row)
}

/// Join the rules of the rows to the line facing the terminal, once the rows
/// are drawn, so a row reads as part of the drawer.
pub fn container_joints(buffer: &mut Buffer, area: Rect, panel: &crate::panels::Panel) {
    let chrome = panel.chrome(area);
    let Some(line) = chrome.line else {
        return;
    };
    for at in line.positions() {
        // The cell inside, next to the line, and the lines meeting there.
        let (inside, arms) = match chrome.edge {
            Edge::Top => (
                at.y.checked_sub(1).map(|y| Position::new(at.x, y)),
                ["│", "┃"],
            ),
            Edge::Bottom => (Some(Position::new(at.x, at.y + 1)), ["│", "┃"]),
            Edge::Left => (
                at.x.checked_sub(1).map(|x| Position::new(x, at.y)),
                ["─", "━"],
            ),
            Edge::Right => (Some(Position::new(at.x + 1, at.y)), ["─", "━"]),
        };
        let Some(inside) = inside.filter(|p| chrome.inner.contains(*p)) else {
            continue;
        };
        let Some(heavy) = arms.iter().position(|arm| buffer[inside].symbol() == *arm) else {
            continue;
        };
        // The glyph for the line, light or heavy, met by a light or heavy arm.
        let joints: [[&str; 2]; 2] = match chrome.edge {
            Edge::Top => [["┴", "┸"], ["┷", "┻"]],
            Edge::Bottom => [["┬", "┰"], ["┯", "┳"]],
            Edge::Left => [["┤", "┥"], ["┨", "┫"]],
            Edge::Right => [["├", "┝"], ["┠", "┣"]],
        };
        let line = match buffer[at].symbol() {
            "─" | "│" => 0,
            "━" | "┃" => 1,
            _ => continue,
        };
        buffer[at].set_symbol(joints[line][heavy]);
    }
}

/// Reserve a line for each row, then give most of the space to the focused
/// one. In taller containers the other rows can show some content too.
pub fn container_rows(area: Rect, panel: &crate::panels::Panel, row: Row) -> [Rect; 3] {
    let inner = panel.chrome(area).inner;
    let mut heights = [0; 3];
    if inner.height < 3 {
        heights[row as usize] = u16::from(inner.height > 0);
        heights[row.step(-1) as usize] = u16::from(inner.height == 2);
    } else {
        heights.fill(1);
        heights[row as usize] = inner.height - 2;
    }
    let mut y = inner.y;
    heights.map(|height| {
        let rect = Rect { y, height, ..inner };
        y += height;
        rect
    })
}

pub fn terminal_body(row: Rect) -> Rect {
    below(row)
}

/// Where keys go: the accent, or the active color while they go into a terminal.
fn focus(theme: &Theme, insert: bool) -> Color {
    if insert { theme.active } else { theme.accent }
}

/// How the names on the rule of a row look.
struct Look {
    title: Style,
    chosen: Style,
    other: Style,
}

/// The first line of a container row: a rule under its names. The focused
/// row has a heavy one in the focus color, and only it reverses its choice.
fn rule(buffer: &mut Buffer, area: Rect, focus: Option<Color>, theme: &Theme) -> Look {
    let (symbol, color) = focus.map_or(("─", theme.muted), |color| ("━", color));
    if !area.is_empty() {
        let width = usize::from(area.width);
        buffer.set_stringn(area.x, area.y, symbol.repeat(width), width, color);
    }
    let other = Style::new().fg(theme.muted);
    match focus {
        Some(color) => Look {
            title: Style::new().fg(color).bold(),
            chosen: Style::new().fg(color).reversed().bold(),
            other,
        },
        None => Look {
            title: other,
            chosen: Style::new().fg(Color::Reset).bold(),
            other,
        },
    }
}

/// The width of ` INSERT `.
const BADGE: u16 = 8;

/// The rule of a terminal row: its name, its tabs and, when keys go into
/// its terminal, ` INSERT ` at the end.
pub fn container_tabs(
    frame: &mut Frame,
    area: Rect,
    row: Row,
    tabs: Option<&Tabs>,
    active: bool,
    cut: Option<u64>,
    d: &Decoration,
) {
    if area.is_empty() {
        return;
    }
    let theme = &d.theme;
    let insert = tabs.and_then(Tabs::selected).is_some_and(|tab| tab.insert);
    let bar = frame.buffer_mut();
    let look = rule(bar, area, active.then(|| focus(theme, insert)), theme);
    let title = match row {
        Row::Global => " Global ",
        Row::Local => " Pane ",
        Row::Content => "",
    };
    let x = bar
        .set_stringn(
            area.x + 1,
            area.y,
            title,
            area.width.saturating_sub(1) as usize,
            look.title,
        )
        .0
        .saturating_add(1);
    let mut end = area.right();
    if active && insert && end.saturating_sub(x) >= 2 * BADGE {
        end -= BADGE + 1;
        bar.set_string(end, area.y, " INSERT ", look.chosen);
        end -= 1;
    }
    let room = usize::from(end.saturating_sub(x));
    let Some(tabs) = tabs.filter(|t| !t.tabs.is_empty()) else {
        let hint = format!(" {}: add ", d.hint("add"));
        bar.set_stringn(x, area.y, hint, room, look.other);
        return;
    };
    let mut first = tabs.active;
    let mut width = tabs.tabs[first].name.width() + 2;
    while first > 0 {
        let more = tabs.tabs[first - 1].name.width() + 2;
        if width + more > room {
            break;
        }
        width += more;
        first -= 1;
    }
    let mut x = x;
    for (i, tab) in tabs.tabs.iter().enumerate().skip(first) {
        if x >= end {
            break;
        }
        let style = if i == tabs.active {
            look.chosen
        } else {
            look.other
        };
        let style = if Some(tab.terminal) == cut {
            style.fg(theme.error)
        } else {
            style
        };
        x = bar
            .set_stringn(
                x,
                area.y,
                format!(" {} ", tab.name),
                (end - x) as usize,
                style,
            )
            .0;
    }
}

pub fn container_terminal(
    frame: &mut Frame,
    area: Rect,
    terminal: &Terminal,
    screen: Option<&crate::runtime::Screen>,
    cursor: bool,
    mark: Option<Mark>,
    d: &Decoration,
) -> Option<Mark> {
    if area.is_empty() {
        return None;
    }
    let running = terminal.status == Status::Running;
    let buffer = frame.buffer_mut();
    let view = screen.and_then(|screen| terminal_view(buffer, area, screen, mark, running));
    if cursor && let Some(position) = view.and_then(|v| v.cursor) {
        frame.set_cursor_position(position);
    }
    if !running {
        let (message, color) = status(terminal, &d.theme);
        frame.buffer_mut().set_stringn(
            area.x,
            area.bottom() - 1,
            format!(" {message} · {}: restart ", d.hint("enter")),
            area.width as usize,
            color,
        );
    }
    view.map(|v| v.top)
}

pub fn mode(frame: &mut Frame, d: &Decoration, pane_prefix: bool) {
    let screen = frame.area();
    if screen.width == 0 || screen.height < 2 {
        return;
    }
    let text = if pane_prefix {
        " Pane: s/v split · hjkl move · r rename · x close · y copy session · Esc cancels "
            .to_owned()
    } else {
        format!(
            " NORMAL · {}: insert · {}: help ",
            display_key(d.hint("insert")),
            d.hint("help")
        )
    };
    let width = (Line::raw(&text).width() as u16).min(screen.width);
    let at = Rect::new(screen.right() - width, screen.bottom() - 1, width, 1);
    frame.render_widget(Clear, at);
    frame.buffer_mut().set_stringn(
        at.x,
        at.y,
        text,
        usize::from(width),
        Style::new().fg(d.theme.accent).reversed(),
    );
}

pub fn highlight_grip(buffer: &mut Buffer, line: Rect, theme: &Theme) {
    for y in line.y..line.bottom() {
        for x in line.x..line.right() {
            buffer[(x, y)].set_fg(theme.active).set_bg(theme.muted);
        }
    }
}

pub fn container_content_label(
    frame: &mut Frame,
    area: Rect,
    surface: crate::panels::Surface,
    active: bool,
    theme: &Theme,
) {
    if area.is_empty() {
        return;
    }
    let text = match surface {
        crate::panels::Surface::Navigation => " Navigation ",
        crate::panels::Surface::LsAll => " LsAll ",
        crate::panels::Surface::Visits => " Visits ",
        crate::panels::Surface::Notifications => " Notifications ",
        crate::panels::Surface::Empty => " Empty ",
    };
    let buffer = frame.buffer_mut();
    let look = rule(buffer, area, active.then_some(theme.accent), theme);
    let room = area.width.saturating_sub(1) as usize;
    buffer.set_stringn(area.x + 1, area.y, text, room, look.title);
}

pub fn container_prompt(
    frame: &mut Frame,
    area: Rect,
    p: &crate::container::Prompt,
    name: &str,
    theme: &Theme,
) {
    let (title, input) = match &p.operation {
        Operation::Create { input } => ("New terminal:", Some(input.as_str())),
        Operation::Rename { input } => ("Rename terminal:", Some(input.as_str())),
        Operation::Remove => ("Remove terminal?", None),
        Operation::Stop => ("Stop terminal?", None),
    };
    if area.height < 3 || area.width < 3 {
        return;
    }
    let width = area.width.min(42);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - 3) / 2,
        width,
        3,
    );
    frame.render_widget(Clear, popup);
    if let Some(text) = input {
        let (shown, cell) = line_input::view(text, p.caret, width - 2);
        frame.render_widget(
            Paragraph::new(shown).block(popup_block(title, theme)),
            popup,
        );
        frame.set_cursor_position((popup.x + 1 + cell, popup.y + 1));
    } else {
        frame.render_widget(
            Paragraph::new(format!("{name} · enter: confirm  esc: cancel"))
                .block(popup_block(title, theme)),
            popup,
        );
    }
}

pub fn pane_prompt(
    frame: &mut Frame,
    name: &str,
    input: Option<(&str, Option<usize>)>,
    theme: &Theme,
) {
    let screen = frame.area();
    if screen.width < 4 || screen.height < 3 {
        return;
    }
    let w = screen.width.min(56);
    let h = if input.is_some() {
        3
    } else {
        4.min(screen.height)
    };
    let area = Rect::new(
        screen.x + (screen.width - w) / 2,
        screen.y + (screen.height - h) / 2,
        w,
        h,
    );
    frame.render_widget(Clear, area);
    if let Some((text, caret)) = input {
        let (shown, cell) = line_input::view(text, caret, w - 2);
        frame.render_widget(
            Paragraph::new(shown).block(popup_block(" Rename pane ", theme)),
            area,
        );
        frame.set_cursor_position((area.x + 1 + cell, area.y + 1));
    } else {
        let lines = vec![
            Line::raw(format!("Close {name}?")),
            Line::styled("Enter: confirm · Esc: cancel", theme.muted),
        ];
        frame.render_widget(
            Paragraph::new(lines).block(popup_block(" Close pane ", theme)),
            area,
        );
    }
}

pub fn panel_terminal(
    frame: &mut Frame,
    area: Rect,
    screen: &crate::runtime::Screen,
    active: bool,
    mark: Option<Mark>,
) {
    let view = terminal_view(frame.buffer_mut(), area, screen, mark, true);
    if active && let Some(cursor) = view.and_then(|v| v.cursor) {
        frame.set_cursor_position(cursor);
    }
}

/// Creation help is an overlay. It never writes help text to a shared terminal.
pub fn welcome(frame: &mut Frame, area: Rect, name: &str, event: &str, d: &Decoration) {
    if area.width < 5 || area.height < 4 {
        return;
    }
    let heading = Style::new().fg(d.theme.accent).bold();
    let muted = Style::new().fg(d.theme.muted);
    let glossary = [
        ("Session", "owns running terminals"),
        ("Workspace", "groups windows"),
        ("Window", "lays out panes"),
        ("Pane", "shows a terminal"),
        ("Frame", "one pane or its whole split group"),
        ("Terminal", "runs a program"),
        ("Container", "holds content and terminal tabs"),
    ];
    let width = area.width.saturating_sub(4);
    let columns = width >= 70;
    let key_width = if columns { width * 3 / 5 } else { width };
    let mut keys = vec![Line::styled("Keybindings", heading)];
    let open = &[
        ("edit-config", "Settings"),
        ("global-search", "Pane search"),
        ("help", "Shortcut help"),
        ("direct-nav", "Navigate"),
        ("direct-files", "Files"),
        ("direct-ls-all", "LsAll"),
        ("direct-visits", "Visits"),
        ("panel", "Panel"),
    ];
    keys.extend(key_lines(d, open, key_width));
    if !columns {
        keys.extend([
            Line::styled("Glossary", heading),
            Line::raw("Session › Workspace › Window › Pane"),
            Line::styled("A pane shows a running terminal.", muted),
        ]);
    }
    for (name, group) in [
        (
            "Browse",
            &[
                ("previous", "Up"),
                ("next", "Down"),
                ("left", "Left"),
                ("right", "Right"),
                ("previous-tab", "Previous tab"),
                ("next-tab", "Next tab"),
                ("enter", "Open"),
                ("search", "Find"),
                ("back", "Back"),
            ][..],
        ),
        (
            "Panes",
            &[
                ("add", "Add"),
                ("rename", "Rename"),
                ("stop", "Stop"),
                ("remove", "Remove"),
                ("select", "Mark"),
                ("cut", "Cut"),
                ("copy", "Copy"),
                ("paste", "Paste"),
            ],
        ),
        (
            "History and text",
            &[
                ("scroll-up", "Page up"),
                ("scroll-down", "Page down"),
                ("vimcp", "Screen copy"),
                ("vimcp-block", "Screen block copy"),
                ("vimcp-terminal", "Terminal copy"),
                ("select-block", "Select block"),
                ("copy-text", "Copy text"),
            ],
        ),
        (
            "Containers",
            &[
                ("container:left", "Left"),
                ("container:bottom", "Bottom"),
                ("container:top", "Top"),
                ("container:right", "Right"),
                ("next-row", "Next row"),
                ("previous-row", "Previous row"),
                ("insert", "Type in tab"),
            ],
        ),
        ("Leave", &[("detach", "Detach"), ("quit", "Shut down")]),
    ] {
        let lines = key_lines(d, group, key_width);
        if !lines.is_empty() {
            keys.push(Line::styled(name, heading));
            keys.extend(lines);
        }
    }

    let height = (keys.len() as u16 + 2).min(area.height.saturating_sub(1));
    let area = Rect::new(area.x, area.bottom() - height, area.width, height);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Line::styled(" Welcome ", heading))
        .title_top(Line::styled(" type to dismiss ", muted).right_aligned())
        .title_bottom(Line::styled(format!(" Activity: {name} · {event} "), muted))
        .padding(ratatui::widgets::Padding::horizontal(1))
        .border_style(Style::new().fg(d.theme.accent));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    if columns {
        let [left, right] =
            Layout::horizontal([Constraint::Length(key_width), Constraint::Fill(1)])
                .spacing(2)
                .areas(inner);
        let mut definitions = vec![Line::styled("Glossary", heading)];
        definitions.extend(glossary.map(|(term, meaning)| {
            Line::from(vec![
                Span::raw(term).bold(),
                Span::styled(format!(" — {meaning}"), muted),
            ])
        }));
        frame.render_widget(Paragraph::new(keys), left);
        frame.render_widget(Paragraph::new(definitions), right);
    } else {
        frame.render_widget(Paragraph::new(keys), inner);
    }
}

fn key_lines(d: &Decoration, actions: &[(&str, &str)], width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut spans = Vec::new();
    let mut used = 0;
    for (action, label) in actions {
        let key = d.hint(action);
        if key == "unbound" {
            continue;
        }
        let key = Span::raw(display_key(key)).fg(d.theme.active).bold();
        let label = Span::raw(format!(" {label}"));
        let size = key.width() + label.width();
        if used > 0 && used + 3 + size > usize::from(width) {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        if used > 0 {
            spans.push(Span::raw("   "));
            used += 3;
        }
        used += size;
        spans.extend([key, label]);
    }
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

pub(crate) fn display_key(mut key: &str) -> String {
    let mut text = String::new();
    for (prefix, name) in [
        ("ctrl-", "Ctrl+"),
        ("alt-", "Alt+"),
        (
            "super-",
            if cfg!(target_os = "macos") {
                "Cmd+"
            } else {
                "Super+"
            },
        ),
        ("shift-", "Shift+"),
    ] {
        if let Some(rest) = key.strip_prefix(prefix) {
            text.push_str(name);
            key = rest;
        }
    }
    match key {
        "pageup" => text.push_str("Page Up"),
        "pagedown" => text.push_str("Page Down"),
        "space" => text.push_str("Space"),
        "esc" => text.push_str("Esc"),
        "enter" => text.push_str("Enter"),
        "backspace" => text.push_str("Backspace"),
        _ if !text.is_empty() => text.push_str(&key.to_ascii_uppercase()),
        _ => text.push_str(key),
    }
    text
}

/// The navigation panel: the tabs of the representations of the state, the
/// sections of the shown one, and under them the terminal the person is in.
#[cfg(test)]
fn navigation(frame: &mut Frame, nui: &Nui, runtime: &impl Screens, decoration: &Decoration) {
    let a = frame.area();
    navigation_in(
        frame,
        nui,
        runtime,
        (
            decoration,
            &mut PaneBadges::new(&Activities::default(), &Default::default()),
        ),
        Rect::new(a.x, a.y, a.width, a.height.div_ceil(2)),
        (&Default::default(), (0, 1)),
        true,
    );
}
pub fn navigation_in(
    frame: &mut Frame,
    nui: &Nui,
    runtime: &impl Screens,
    (decoration, badges): (&Decoration, &mut PaneBadges<'_>),
    top: Rect,
    (shelf, nav_tabs): (&crate::editing::Shelf, (usize, usize)),
    active: bool,
) {
    if top.is_empty() {
        return;
    }
    let Some(navigation) = &nui.navigation else {
        return;
    };
    frame.render_widget(Clear, top);
    let top = if nav_tabs.1 > 1 && top.height >= 4 {
        navigation_tabs(frame.buffer_mut(), top, nav_tabs, active, decoration);
        below(top)
    } else {
        top
    };
    if let Some(search) = &navigation.search {
        search_panel(
            frame,
            nui,
            runtime,
            (search, navigation.caret),
            top,
            (decoration, badges),
            active,
        );
        return;
    }
    let [bar, sections, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(top);
    let columns = native_columns(nui, navigation, sections, decoration.columns);
    let buffer = frame.buffer_mut();
    let theme = &decoration.theme;
    tabs(buffer, bar, nui, active, theme);
    match nui.representation {
        StateRepresentation::Native => native(
            buffer,
            nui,
            runtime,
            navigation,
            &columns,
            (decoration, badges),
            shelf,
        ),
        StateRepresentation::LsAll => list_body(
            buffer,
            sections,
            nui,
            runtime,
            nui.nav_list,
            navigation.cursor,
            (decoration, badges),
        ),
        StateRepresentation::Fs => fs(
            buffer,
            nui,
            runtime,
            navigation,
            sections,
            (decoration, badges),
        ),
    }
    // the first line of a message: the rest, such as a traceback, stays in the state
    let (text, color) = match nui
        .message
        .as_deref()
        .and_then(|message| message.lines().next())
    {
        Some(message) => (message.to_string(), theme.notice),
        None => (hints(decoration, nui.representation), theme.muted),
    };
    if !status.is_empty() {
        buffer.set_stringn(
            status.x + 1,
            status.y,
            text,
            status.width.saturating_sub(1) as usize,
            color,
        );
    }
    if navigation.operation.is_some() {
        badges.cover(top);
    }
    let column = columns[navigation.focus as usize];
    let cursor = match &navigation.operation {
        Some(Operation::Rename { input }) => prompt(
            frame,
            navigation,
            "Rename:",
            input,
            column,
            top,
            &decoration.theme,
        ),
        Some(Operation::Create { input }) => {
            let title = format!("New {}:", navigation.focus.name());
            prompt(
                frame,
                navigation,
                &title,
                input,
                column,
                top,
                &decoration.theme,
            )
        }
        Some(operation) => {
            confirm(frame, nui, navigation, operation, top, &decoration.theme);
            None
        }
        None => None,
    };
    if active && let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// Search takes the upper panel, keeping the original terminal below it.
/// The list is live only while typing; its captured targets supply the preview.
fn search_panel(
    frame: &mut Frame,
    nui: &Nui,
    runtime: &impl Screens,
    (search, caret): (&Search, Option<usize>),
    area: Rect,
    (decoration, badges): (&Decoration, &mut PaneBadges<'_>),
    active: bool,
) {
    let theme = &decoration.theme;
    let [bar, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let columns: [Rect; 2] = Layout::horizontal([Constraint::Percentage(65), Constraint::Fill(1)])
        .spacing(1)
        .areas(body);
    let buffer = frame.buffer_mut();
    let selected = search.selected.min(search.results.len().saturating_sub(1));
    let mark = if search.editing {
        Style::new().underlined()
    } else {
        Style::new().reversed().bold()
    };
    listing(
        buffer,
        columns[0],
        Span::raw(" panes").fg(theme.accent),
        search.results.len(),
        Some((selected, mark)),
        |index| {
            let hit = &search.results[index];
            let mut spans = vec![Span::raw(format!(
                " {} {}",
                decoration.icons.terminal(),
                hit.label
            ))];
            let at = hit.resolve(nui);
            if let Some(at) = at {
                spans.extend(marks(
                    nui,
                    runtime,
                    &[(at.session, hit.terminal)],
                    true,
                    theme,
                ));
            }
            Entry::pane(Line::from(spans), nui, at, theme)
        },
    );
    if search.results.is_empty() && columns[0].height > 1 {
        buffer.set_stringn(
            columns[0].x,
            columns[0].y + 1,
            " No matching panes",
            columns[0].width as usize,
            theme.muted,
        );
    }
    if let Some(at) = search
        .results
        .get(selected)
        .and_then(|hit| hit.resolve(nui))
    {
        screen(buffer, nui, runtime, at, columns[1], (decoration, badges));
    }
    rules(buffer, &columns, theme);
    let hints = if search.editing {
        "type to filter  enter: browse  esc: cancel  ctrl-u: clear".to_string()
    } else {
        format!(
            "{}/{} move  {} open  {} edit search  {} back",
            decoration.hint("next"),
            decoration.hint("previous"),
            decoration.hint("enter"),
            decoration.hint("search"),
            decoration.hint("back")
        )
    };
    if !status.is_empty() {
        let text = nui
            .message
            .as_deref()
            .and_then(|message| message.lines().next())
            .unwrap_or(&hints);
        buffer.set_stringn(status.x, status.y, text, status.width as usize, theme.muted);
    }
    if !bar.is_empty() {
        let counter = format!(
            " {}/{} panes ",
            if search.results.is_empty() {
                0
            } else {
                selected + 1
            },
            search.results.len()
        );
        let [input, count] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(Line::raw(&counter).width() as u16),
        ])
        .areas(bar);
        buffer.set_stringn(count.x, count.y, counter, count.width as usize, theme.muted);
        if !input.is_empty() {
            let prefix = if search.editing { "/ " } else { "Search / " };
            let room = input.width.saturating_sub(prefix.len() as u16);
            let (shown, cell) = line_input::view(&search.query, caret, room);
            let text = if search.editing {
                format!("{prefix}{shown}")
            } else {
                format!("{prefix}{}", tail(&search.query, room))
            };
            buffer.set_stringn(input.x, input.y, &text, input.width as usize, theme.accent);
            if active && search.editing {
                frame.set_cursor_position((
                    input.x + (prefix.len() as u16 + cell).min(input.width - 1),
                    input.y,
                ));
            }
        }
    }
}

/// A framed popup centered over the current surface, with one result column
/// per way to match and a single preview that follows the focused result.
pub fn pane_search(
    frame: &mut Frame,
    nui: &Nui,
    runtime: &impl Screens,
    popup: &Popup,
    results: &Results,
    (d, badges): (&Decoration, &mut PaneBadges<'_>),
) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    let margin_x = area.width / 16;
    let margin_y = area.height / 10;
    let area = Rect::new(
        area.x + margin_x,
        area.y + margin_y,
        area.width - 2 * margin_x,
        area.height - 2 * margin_y,
    );
    let theme = &d.theme;
    let block = popup_block(" Pane search ", theme);
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let [query, body, preview, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let columns: [Rect; 3] = Layout::horizontal([Constraint::Fill(1); 3])
        .spacing(1)
        .areas(body);
    let buffer = frame.buffer_mut();
    for (i, (column, hits)) in columns.into_iter().zip(results).enumerate() {
        let focused = i == popup.column;
        let heading = format!(" {} · {}", COLUMNS[i], hits.len());
        let title = if focused {
            Span::raw(heading).fg(theme.accent).bold()
        } else {
            Span::raw(heading).fg(theme.muted)
        };
        let highlight = if focused {
            Style::new().bold().reversed()
        } else {
            Style::new().underlined()
        };
        listing(
            buffer,
            column,
            title,
            hits.len(),
            Some((popup.selected[i], highlight)),
            |index| {
                let hit = &hits[index];
                let tint = Style::new().fg(theme.accent).bold().underlined();
                let mut label = highlighted(
                    &hit.name,
                    if i == 0 { &hit.marked } else { &[] },
                    Style::new(),
                    tint,
                );
                let icon = match &hit.target {
                    crate::global_search::Target::Pane(_)
                    | crate::global_search::Target::Tab(_) => d.icons.terminal(),
                    _ => d.icons.folder(),
                };
                label.spans.insert(0, Span::raw(format!(" {icon} ")));
                let base = Style::new().fg(theme.muted);
                let path = if i == 0 {
                    let kind = hit.target.kind();
                    let detail = if hit.context.is_empty() {
                        kind.to_owned()
                    } else {
                        format!("{kind} · {}", hit.context)
                    };
                    Line::styled(detail, base)
                } else {
                    let detail = hit
                        .excerpt
                        .as_deref()
                        .or(hit.cwd.as_deref())
                        .unwrap_or_default();
                    highlighted(detail, &hit.marked, base, tint)
                };
                Entry {
                    label,
                    path: Some(path),
                }
            },
        );
        if hits.is_empty() && column.height > 1 && column.width > 0 {
            let message = if i == 2 && popup.query.trim().is_empty() {
                " Type to search output"
            } else {
                " No matches"
            };
            buffer.set_stringn(
                column.x,
                column.y + 1,
                message,
                column.width as usize,
                theme.muted,
            );
        }
    }
    rules(buffer, &columns, theme);
    if !preview.is_empty()
        && let Some(hit) = popup.hit(results)
    {
        let title = if hit.context.is_empty() {
            format!(" Preview · {} ", hit.name)
        } else {
            format!(" Preview · {} › {} ", hit.context, hit.name)
        };
        let target = hit.target.pane(nui).map(|at| (nui, at));
        let badge = badges.draw(buffer, preview, target, theme, &[]);
        buffer.set_stringn(
            preview.x,
            preview.y,
            &title,
            usize::from(preview.width - badge),
            theme.accent,
        );
        let mut view = below(preview);
        if !view.is_empty()
            && let Some(detail) = hit.excerpt.as_deref().or(hit.cwd.as_deref())
        {
            buffer.set_stringn(
                view.x,
                view.y,
                format!(" {detail}"),
                view.width as usize,
                theme.muted,
            );
            view = below(view);
        }
        if let Some((session, terminal)) = hit.target.terminal(nui) {
            if let Some(screen) = runtime.screen_at(session, terminal) {
                terminal_view(buffer, view, screen, None, true);
            } else if let Some(t) = nui.sessions[session].terminal(terminal)
                && !view.is_empty()
            {
                let (message, color) = self::status(t, theme);
                buffer.set_stringn(view.x, view.y, message, view.width as usize, color);
            }
        }
    }
    if !status.is_empty() {
        let hint = if popup.editing {
            "Type to filter · Tab: browse · Enter: open · Esc: close".into()
        } else {
            format!(
                "{}{}{}{}: move · Tab: filter · Enter: open · Esc: close",
                d.hint("left"),
                d.hint("next"),
                d.hint("previous"),
                d.hint("right")
            )
        };
        buffer.set_stringn(status.x, status.y, hint, status.width as usize, theme.muted);
    }
    if !query.is_empty() {
        let width = query.width.saturating_sub(2);
        let caret = if popup.editing { popup.caret } else { None };
        let (shown, cell) = line_input::view(&popup.query, caret, width);
        buffer.set_stringn(
            query.x,
            query.y,
            format!("/ {shown}"),
            query.width as usize,
            theme.accent,
        );
        if popup.editing {
            frame.set_cursor_position((query.x + (2 + cell).min(query.width - 1), query.y));
        }
    }
}

fn navigation_tabs(
    buffer: &mut Buffer,
    area: Rect,
    (current, count): (usize, usize),
    focused: bool,
    d: &Decoration,
) {
    let look = rule(
        buffer,
        Rect { height: 1, ..area },
        focused.then_some(d.theme.accent),
        &d.theme,
    );
    let slot = 6 + count.to_string().len();
    let visible = usize::from(area.width) / slot;
    if visible == 0 {
        buffer.set_stringn(
            area.x,
            area.y,
            format!(" {}/{} ", current + 1, count),
            area.width as usize,
            look.chosen,
        );
        return;
    }
    let from = current
        .saturating_sub(visible / 2)
        .min(count.saturating_sub(visible));
    let mut x = area.x;
    for i in from..(from + visible).min(count) {
        let style = if i == current {
            look.chosen
        } else {
            look.other
        };
        x = buffer
            .set_stringn(x, area.y, format!(" Tab {} ", i + 1), slot, style)
            .0;
    }
    let hint = format!(
        " {} new  {}{} switch  {} close ",
        d.hint("nav-new-tab"),
        d.hint("nav-previous-tab"),
        d.hint("nav-next-tab"),
        d.hint("nav-close-tab")
    );
    buffer.set_stringn(
        x,
        area.y,
        hint,
        area.right().saturating_sub(x) as usize,
        look.other,
    );
}

/// A tab for each representation, on the rule of the row showing them.
fn tabs(buffer: &mut Buffer, area: Rect, nui: &Nui, active: bool, theme: &Theme) {
    let shown = nui.representation;
    if area.is_empty() {
        return;
    }
    let look = rule(buffer, area, active.then_some(theme.accent), theme);
    let mut x = area.x + 1;
    for representation in StateRepresentation::ALL {
        let style = if representation == shown {
            look.chosen
        } else {
            look.other
        };
        let label = if representation == StateRepresentation::LsAll {
            "LsAll"
        } else {
            representation.name()
        };
        let name = format!(" {label} ");
        let room = area.right().saturating_sub(x) as usize;
        x = buffer
            .set_stringn(x, area.y, name, room, style)
            .0
            .saturating_add(1);
    }
    if shown == StateRepresentation::LsAll && x < area.right() {
        buffer.set_line(x, area.y, &list_tabs(nui.nav_list, &look), area.right() - x);
    }
}

/// The rules between sections.
fn rules(buffer: &mut Buffer, columns: &[Rect], theme: &Theme) {
    for column in columns.iter().skip(1).filter(|column| column.x > 0) {
        for y in column.top()..column.bottom() {
            let position = Position::new(column.x - 1, y);
            if buffer.area.contains(position) {
                buffer[position].set_symbol("│").set_fg(theme.muted);
            }
        }
    }
}

/// A section: the title of its level and its items, the hovered one marked
/// as yazi does: reversed in the focused section and the ones left of it,
/// underlined in the ones right of it.
fn section(
    buffer: &mut Buffer,
    nui: &Nui,
    runtime: &impl Screens,
    navigation: &Navigation,
    level: Level,
    area: Rect,
    mark: (&Theme, &crate::editing::Shelf),
) {
    let (theme, shelf) = mark;
    let title = match level {
        Level::Session => " sessions",
        Level::Workspace => " workspaces",
        Level::Window => " windows",
        Level::Pane => " panes",
    };
    let title = if level == navigation.focus {
        Span::raw(title).fg(theme.accent).bold()
    } else {
        Span::raw(title).fg(theme.muted)
    };
    let hovered = navigation.cursor.get(level);
    let style = match level.cmp(&navigation.focus) {
        Ordering::Equal => Style::new().reversed().bold(),
        Ordering::Less => Style::new().reversed(),
        Ordering::Greater => Style::new().underlined(),
    };
    let (count, marked) = (nui.count(level, navigation.cursor), Some((hovered, style)));
    listing(buffer, area, title, count, marked, |index| {
        let at = if index == hovered {
            navigation.cursor
        } else {
            nui.descend(level, navigation.cursor.with(level, index))
        };
        let mut line = item(nui, runtime, level, at, index, theme);
        if shelf.level == Some(level)
            && crate::state::Place::at(nui, level, at).is_some_and(|p| shelf.list.contains(&p))
        {
            line = line.fg(match shelf.mode {
                crate::editing::Mode::Select => theme.accent,
                crate::editing::Mode::Cut => theme.error,
                crate::editing::Mode::Copy => theme.active,
            });
        }
        if level == Level::Pane {
            Entry::pane(line, nui, Some(at), theme)
        } else {
            line.into()
        }
    });
}

/// The widest a folded section gets.
const FOLDED: u16 = 16;

/// Where the native sections are: one per level, then the preview of the
/// terminal of the hovered pane. Sessions stay folded to the hovered one but
/// while focused, and the preview folds then, so neither widens the rest.
fn native_columns(nui: &Nui, navigation: &Navigation, area: Rect, weights: [u16; 5]) -> [Rect; 5] {
    let folded = |level| {
        let name = nui.label(level, navigation.cursor);
        Constraint::Length((Line::raw(name).width() as u16 + 1).min(FOLDED))
    };
    let mut constraints = weights.map(Constraint::Fill);
    for level in [Level::Session, Level::Workspace] {
        if navigation.focus != level {
            constraints[level as usize] = folded(level);
        }
    }
    if navigation.focus == Level::Session {
        constraints[4] = folded(Level::Pane);
    }
    Layout::horizontal(constraints).spacing(1).areas(area)
}

/// The sections of the native representation: one per level, a folded one
/// by its hovered item alone, and the preview of the terminal of the
/// hovered pane.
fn native(
    buffer: &mut Buffer,
    nui: &Nui,
    runtime: &impl Screens,
    navigation: &Navigation,
    columns: &[Rect; 5],
    (decoration, badges): (&Decoration, &mut PaneBadges<'_>),
    shelf: &crate::editing::Shelf,
) {
    let theme = &decoration.theme;
    for (level, column) in Level::ALL.into_iter().zip(columns) {
        if level <= Level::Workspace && navigation.focus != level {
            folded(buffer, *column, &nui.label(level, navigation.cursor), theme);
        } else {
            section(
                buffer,
                nui,
                runtime,
                navigation,
                level,
                *column,
                (theme, shelf),
            );
        }
    }
    let at = navigation.cursor;
    if navigation.focus == Level::Session {
        folded(buffer, columns[4], &nui.label(Level::Pane, at), theme);
        path_line(buffer, below(columns[4]), &pane_path(nui, Some(at), theme));
    } else {
        screen(buffer, nui, runtime, at, columns[4], (decoration, badges));
    }
    rules(buffer, columns, theme);
}

/// A folded section: the name of its hovered item alone.
fn folded(buffer: &mut Buffer, area: Rect, name: &str, theme: &Theme) {
    if !area.is_empty() {
        let name = Span::raw(format!(" {name}")).fg(theme.muted);
        buffer.set_span(area.x, area.y, &name, area.width);
    }
}

/// The preview of the terminal shown at `at`: its screen, under where its
/// pane is, in line with the items of the other sections.
fn screen(
    buffer: &mut Buffer,
    nui: &Nui,
    runtime: &impl Screens,
    at: Location,
    area: Rect,
    (decoration, badges): (&Decoration, &mut PaneBadges<'_>),
) {
    if area.is_empty() {
        return;
    }
    let theme = &decoration.theme;
    let width = area.width - badges.draw(buffer, area, Some((nui, at)), theme, &[]);
    let title = tail(&whereabouts(nui, at), width.saturating_sub(1));
    let title = Span::raw(format!(" {title}")).fg(theme.muted);
    buffer.set_span(area.x, area.y, &title, width);
    let area = below(area);
    path_line(buffer, area, &pane_path(nui, Some(at), theme));
    let area = below(area);
    if !area.is_empty() {
        pane(buffer, nui, runtime, at, area, None);
    }
}

fn list_tabs(settings: Settings, look: &Look) -> Line<'static> {
    Line::from(
        [(false, " fs "), (true, " workspace + window ")]
            .map(|(workspace, label)| {
                Span::styled(
                    label,
                    if settings.workspace == workspace {
                        look.chosen
                    } else {
                        look.other
                    },
                )
            })
            .to_vec(),
    )
}

fn list_hints(d: &Decoration) -> String {
    format!(
        "{}{} sort  {} order  {} mode  {}{} move  {} go  {} back",
        d.hint("previous-tab"),
        d.hint("next-tab"),
        d.hint("left"),
        d.hint("right"),
        d.hint("next"),
        d.hint("previous"),
        d.hint("enter"),
        d.hint("back")
    )
}

pub fn ls_all(
    frame: &mut Frame,
    area: Rect,
    nui: &Nui,
    runtime: &impl Screens,
    list: &Browser,
    (d, badges): (&Decoration, &mut PaneBadges<'_>),
    active: bool,
) {
    let Some(cursor) = list.location(nui) else {
        return;
    };
    frame.render_widget(Clear, area);
    let [bar, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let buffer = frame.buffer_mut();
    let look = rule(buffer, bar, active.then_some(d.theme.accent), &d.theme);
    if !bar.is_empty() {
        let mut tabs = list_tabs(list.settings, &look);
        tabs.spans.insert(0, Span::styled(" LsAll ", look.title));
        buffer.set_line(bar.x, bar.y, &tabs, bar.width);
    }
    list_body(
        buffer,
        body,
        nui,
        runtime,
        list.settings,
        cursor,
        (d, badges),
    );
    if !status.is_empty() {
        buffer.set_stringn(
            status.x,
            status.y,
            list_hints(d),
            status.width.into(),
            d.theme.muted,
        );
    }
}

fn list_body(
    buffer: &mut Buffer,
    area: Rect,
    nui: &Nui,
    runtime: &impl Screens,
    settings: Settings,
    cursor: Location,
    (d, badges): (&Decoration, &mut PaneBadges<'_>),
) {
    if area.is_empty() {
        return;
    }
    let [list, preview] = if area.width >= 96 {
        Layout::horizontal([Constraint::Percentage(60), Constraint::Fill(1)])
            .spacing(1)
            .areas(area)
    } else {
        [area, Rect::default()]
    };
    let table = settings.table(nui, cursor);
    let mode = settings.mode();
    let strategy = if settings.workspace {
        "workspace + window"
    } else {
        "fs"
    };
    let order = if mode.descending { "desc" } else { "asc" };
    let unit = if mode.frames { "frames" } else { "panes" };
    let count = table.rows.len();
    let number = (table.selected + 1).min(count);
    let title = Span::raw(format!(" {strategy} · {order} · {number}/{count} {unit}"))
        .fg(d.theme.accent)
        .bold();
    let hovered = Some((table.selected, Style::new().reversed().bold()));
    listing(buffer, list, title, count, hovered, |i| {
        let at = table.rows[i].at;
        let name = nui.label(Level::Pane, at);
        let room = list.width.saturating_sub(14).max(list.width / 2);
        let mut key = table.title(i);
        if key.width() > usize::from(room) {
            key = tail(key.trim_end(), room);
        }
        let mut spans = vec![Span::raw(format!(" {key}  "))];
        spans.extend(split_mark(nui, at, &d.theme));
        spans.push(Span::raw(name));
        let context = if settings.workspace {
            nui.label(Level::Session, at)
        } else {
            [Level::Session, Level::Workspace, Level::Window]
                .map(|level| nui.label(level, at))
                .join("/")
        };
        spans.push(Span::raw(format!(" · {context} · {}", at.pane + 1)).fg(d.theme.muted));
        Line::from(spans).into()
    });
    if !preview.is_empty() {
        if let Some(row) = table.rows.get(table.selected) {
            screen(buffer, nui, runtime, row.at, preview, (d, badges));
        }
        rules(buffer, &[list, preview], &d.theme);
    }
}

/// A second surface over the same base scene, decorated as navigation: a
/// tab with the count, the visits on the left half, the terminal of the
/// selected one previewed on the right half as navigation previews the
/// hovered pane, and the keys. Reordering the visits never edits a window.
pub fn visits(
    frame: &mut Frame,
    area: Rect,
    nui: &Nui,
    runtime: &impl Screens,
    visits: &crate::panels::Visits,
    (decoration, badges): (&Decoration, &mut PaneBadges<'_>),
    active: bool,
) {
    if area.is_empty() {
        return;
    }
    let theme = &decoration.theme;
    let [bar, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let columns: [Rect; 2] = Layout::horizontal([Constraint::Percentage(50), Constraint::Fill(1)])
        .spacing(1)
        .areas(body);
    let (ranked, selected) = visits.view(Instant::now());
    let places: Vec<_> = ranked
        .iter()
        .map(|row| visits.target(row.place).resolve(nui, Level::Pane))
        .collect();
    let count = places.len();
    let buffer = frame.buffer_mut();
    let hovered = (count > 0).then_some((selected, Style::new().reversed().bold()));
    let title = Span::raw(" frames").fg(theme.accent).bold();
    listing(buffer, columns[0], title, count, hovered, |index| {
        let Some(at) = places[index] else {
            return Line::raw(" gone").fg(theme.muted).into();
        };
        let row = &ranked[index];
        let badge = match visits.order {
            VisitOrder::Last => String::new(),
            VisitOrder::Most => format!("{}× ", row.count),
            VisitOrder::Long => {
                let seconds = row.millis / 1000;
                format!("{seconds}.{}s ", row.millis % 1000 / 100)
            }
        };
        let mut spans = vec![
            Span::raw(format!(" {} ", decoration.icons.terminal())),
            Span::raw(badge).fg(theme.muted),
        ];
        spans.extend(split_mark(nui, at, theme));
        spans.push(Span::raw(whereabouts(nui, at)));
        if let Some(pane) = nui.pane(at) {
            let shown = [(at.session, pane.terminal)];
            spans.extend(marks(nui, runtime, &shown, true, theme));
        }
        Entry::pane(Line::from(spans), nui, Some(at), theme)
    });
    if count == 0 && columns[0].height > 1 {
        buffer.set_stringn(
            columns[0].x,
            columns[0].y + 1,
            " No visited frames yet",
            columns[0].width as usize,
            theme.muted,
        );
    }
    if let Some(at) = places.get(selected).copied().flatten() {
        screen(buffer, nui, runtime, at, columns[1], (decoration, badges));
    }
    rules(buffer, &columns, theme);
    if !bar.is_empty() {
        let counter = format!(
            " {}/{count} frames ",
            if count == 0 { 0 } else { selected + 1 }
        );
        let [tab, number] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(Line::raw(&counter).width() as u16),
        ])
        .areas(bar);
        let look = rule(buffer, bar, active.then_some(theme.accent), theme);
        if tab.width > 1 {
            let room = tab.width as usize - 1;
            buffer.set_stringn(
                tab.x + 1,
                tab.y,
                format!(" visits · {} ", visits.order.name()),
                room,
                look.chosen,
            );
        }
        buffer.set_stringn(
            number.x,
            number.y,
            counter,
            number.width as usize,
            theme.muted,
        );
    }
    if !status.is_empty() {
        let reorder = if visits.order == VisitOrder::Last {
            format!(
                "  {}{} reorder",
                decoration.hint("lower"),
                decoration.hint("raise")
            )
        } else {
            String::new()
        };
        let hints = format!(
            "{}{} move  {}{} order{reorder}  {} visit  {} back",
            decoration.hint("next"),
            decoration.hint("previous"),
            decoration.hint("previous-tab"),
            decoration.hint("next-tab"),
            decoration.hint("enter"),
            decoration.hint("back")
        );
        let room = status.width.saturating_sub(1) as usize;
        buffer.set_stringn(status.x + 1, status.y, hints, room, theme.muted);
    }
}

/// Where a pane is: the names of its levels.
fn whereabouts(nui: &Nui, at: Location) -> String {
    Level::ALL.map(|level| nui.label(level, at)).join(" › ")
}

/// The sections of the fs representation: the list the person came from,
/// the folder they are in, and where its hovered item leads, as in yazi: the
/// items of a folder, or the screen of a terminal. The items on the way to
/// the terminal pointed at are marked as in the native one.
fn fs(
    buffer: &mut Buffer,
    nui: &Nui,
    runtime: &impl Screens,
    navigation: &Navigation,
    area: Rect,
    (decoration, badges): (&Decoration, &mut PaneBadges<'_>),
) {
    let theme = &decoration.theme;
    let (narrow, wide) = (Constraint::Fill(1), Constraint::Fill(2));
    let columns = Layout::horizontal([narrow, wide, wide])
        .spacing(1)
        .split(area);
    rules(buffer, &columns, theme);
    let Some(view) = View::new(nui, navigation) else {
        return;
    };
    let (tree, home) = (&view.tree, folders::home());
    let home = home.as_deref();
    // the path of a folder; its end, in a narrow section
    let heading = |node: usize, area: Rect| {
        let path = tree.title(node, home);
        Span::raw(format!(" {}", tail(&path, area.width.saturating_sub(1))))
    };
    let line = |node: usize| fs_item(nui, runtime, tree, node, home, decoration);
    let marked = |list: &[usize], node: Option<usize>, style: Style| {
        let index = list.iter().position(|child| Some(*child) == node);
        index.map(|index| (index, style))
    };
    let center = view.center();
    if let Some(parent) = tree.parent(center) {
        let list = tree.children(parent);
        let title = heading(parent, columns[0]).fg(theme.muted);
        let hovered = marked(list, Some(center), Style::new().reversed());
        listing(buffer, columns[0], title, list.len(), hovered, |index| {
            line(list[index])
        });
    }
    let list = tree.children(center);
    let title = heading(center, columns[1]).fg(theme.accent).bold();
    let hovered = marked(list, Some(view.node()), Style::new().reversed().bold());
    listing(buffer, columns[1], title, list.len(), hovered, |index| {
        line(list[index])
    });
    match tree.item(view.node()) {
        Item::Folder(_) => {
            let list = tree.children(view.node());
            let title = heading(view.node(), columns[2]).fg(theme.muted);
            let hovered = marked(list, view.next(), Style::new().underlined());
            listing(buffer, columns[2], title, list.len(), hovered, |index| {
                line(list[index])
            });
        }
        Item::Terminal(at) => screen(buffer, nui, runtime, *at, columns[2], (decoration, badges)),
    }
}

fn highlighted(text: &str, indices: &[u32], base: Style, tint: Style) -> Line<'static> {
    if indices.is_empty() {
        return Line::styled(text.to_owned(), base);
    }
    let mut marks = indices.iter().copied().peekable();
    let mut runs = Vec::new();
    let mut from = 0;
    let mut marked = marks.next_if_eq(&0).is_some();
    for (index, (pos, _)) in text.grapheme_indices(true).enumerate().skip(1) {
        let next = marks.next_if_eq(&(index as u32)).is_some();
        if next != marked {
            let style = if marked { tint } else { Style::new() };
            runs.push(Span::styled(text[from..pos].to_owned(), style));
            from = pos;
            marked = next;
        }
    }
    let style = if marked { tint } else { Style::new() };
    runs.push(Span::styled(text[from..].to_owned(), style));
    Line::from(runs).style(base)
}

struct Entry {
    label: Line<'static>,
    path: Option<Line<'static>>,
}

impl From<Line<'static>> for Entry {
    fn from(label: Line<'static>) -> Self {
        Self { label, path: None }
    }
}

impl Entry {
    fn pane(label: Line<'static>, nui: &Nui, at: Option<Location>, theme: &Theme) -> Self {
        Self {
            label,
            path: Some(pane_path(nui, at, theme)),
        }
    }

    fn height(&self) -> u16 {
        1 + u16::from(self.path.is_some())
    }
}

fn pane_path(nui: &Nui, at: Option<Location>, theme: &Theme) -> Line<'static> {
    let path = at
        .and_then(|at| nui.shown(at))
        .and_then(|terminal| terminal.cwd.as_deref())
        .filter(|cwd| !cwd.is_empty())
        .map_or_else(
            || "path unknown".to_owned(),
            |cwd| {
                folders::home()
                    .and_then(|home| {
                        Path::new(cwd).strip_prefix(home).ok().map(|relative| {
                            if relative.as_os_str().is_empty() {
                                "~".to_owned()
                            } else {
                                format!("~/{}", relative.display())
                            }
                        })
                    })
                    .unwrap_or_else(|| cwd.to_owned())
            },
        );
    let text = path
        .chars()
        .map(|c| if c.is_control() { '�' } else { c })
        .collect::<String>();
    Line::styled(text, Style::new().fg(theme.muted).dim())
}

/// An entire row of location, with the distinguishing end kept in sight.
fn path_line(buffer: &mut Buffer, area: Rect, path: &Line) {
    if !area.is_empty() {
        let inset = area.width.saturating_sub(1).min(2);
        let width = area.width - inset;
        let x = area.x + inset;
        if path.width() <= usize::from(width) {
            buffer.set_line(x, area.y, path, width);
        } else {
            buffer.set_stringn(x, area.y, "…", 1, path.style);
            path.clone()
                .right_aligned()
                .render(Rect::new(x + 1, area.y, width - 1, 1), buffer);
        }
    }
}

fn below(area: Rect) -> Rect {
    if area.height == 0 {
        return area;
    }
    Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    }
}

/// A list under its title. Keep the hovered entry and its second line visible.
fn listing(
    buffer: &mut Buffer,
    area: Rect,
    title: Span,
    count: usize,
    hovered: Option<(usize, Style)>,
    item: impl Fn(usize) -> Entry,
) {
    if area.is_empty() {
        return;
    }
    buffer.set_span(area.x, area.y, &title, area.width);
    let list = below(area);
    if list.is_empty() || count == 0 {
        return;
    }
    let focus = hovered.map_or(0, |(idx, _)| idx.min(count - 1));
    let mut entries = VecDeque::new();
    let mut room = list.height;
    for index in (0..=focus).rev().chain(focus + 1..count) {
        if room == 0 {
            break;
        }
        let entry = item(index);
        let height = entry.height().min(list.height);
        if height > room {
            if index < focus {
                break;
            }
            continue;
        }
        room -= height;
        if index <= focus {
            entries.push_front((index, entry));
        } else {
            entries.push_back((index, entry));
        }
    }
    let mut y = list.y;
    for (index, entry) in entries {
        let compact = entry.path.is_some() && list.height == 1;
        let width = if compact {
            list.width.div_ceil(2)
        } else {
            list.width
        };
        if let Some((_, style)) = hovered.filter(|(hovered, _)| *hovered == index) {
            buffer.set_style(Rect::new(list.x, y, width, 1), style);
        }
        buffer.set_line(list.x, y, &entry.label, width);
        if let Some(path) = entry.path {
            if compact {
                path_line(
                    buffer,
                    Rect::new(list.x + width, y, list.width - width, 1),
                    &path,
                );
            } else {
                y += 1;
                path_line(buffer, Rect::new(list.x, y, list.width, 1), &path);
            }
        }
        y += 1;
    }
}

/// The end of `text` in `width` cells, its start given to an ellipsis: the
/// end tells paths apart.
fn tail(text: &str, width: u16) -> String {
    let width = width as usize;
    if Line::raw(text).width() <= width {
        return text.into();
    }
    let mut start = text.len();
    for (index, _) in text.char_indices().rev() {
        if Line::raw(&text[index..]).width() >= width {
            break;
        }
        start = index;
    }
    format!("…{}", &text[start..])
}

/// An item: a dot when its parent shows it, its label, whether its terminals
/// run, and what their programs call attention to.
fn item(
    nui: &Nui,
    runtime: &impl Screens,
    level: Level,
    at: Location,
    index: usize,
    theme: &Theme,
) -> Line<'static> {
    let dot = if nui.is_active(level, at) {
        Span::raw("●").fg(theme.active)
    } else {
        Span::raw(" ")
    };
    let label = match level {
        Level::Session => nui.label(level, at),
        _ => format!("{} {}", index + 1, nui.label(level, at)),
    };
    let mut spans = vec![" ".into(), dot, " ".into()];
    if level == Level::Pane {
        spans.extend(split_mark(nui, at, theme));
    }
    spans.push(label.into());
    if level == Level::Pane
        && let Some(agent) = nui.shown(at).and_then(|t| t.agent.as_deref())
    {
        spans.push(Span::styled(format!(" [{agent}]"), theme.accent));
    }
    let inside: Vec<(usize, u64)> = nui
        .terminals_in(level, at)
        .into_iter()
        .map(|id| (at.session, id))
        .collect();
    spans.extend(marks(nui, runtime, &inside, level == Level::Pane, theme));
    Line::from(spans)
}

/// An item of the fs representation, by an icon of its kind: a folder, with
/// what its terminals tell; or a terminal by its pane, with a dot when its
/// session shows it, and the session when there are more.
fn fs_item(
    nui: &Nui,
    runtime: &impl Screens,
    tree: &Tree,
    node: usize,
    home: Option<&Path>,
    decoration: &Decoration,
) -> Entry {
    let (theme, icons) = (&decoration.theme, decoration.icons);
    let Item::Terminal(at) = tree.item(node) else {
        let icon = Span::raw(icons.folder()).fg(theme.accent);
        let name = format!("{}/", tree.name(node, home).trim_end_matches('/'));
        let inside = tree.terminals(nui, node);
        let mut spans = vec!["   ".into(), icon, " ".into(), name.into()];
        spans.extend(marks(nui, runtime, &inside, false, theme));
        return Line::from(spans).into();
    };
    let session = &nui.sessions[at.session];
    let id = nui.pane(*at).map_or(0, |pane| pane.terminal);
    let dot = if session.active_terminal() == Some(id) {
        Span::raw("●").fg(theme.active)
    } else {
        Span::raw(" ")
    };
    let label = format!("{} {}", icons.terminal(), nui.label(Level::Pane, *at));
    let mut spans = vec![" ".into(), dot, " ".into()];
    spans.extend(split_mark(nui, *at, theme));
    spans.push(label.into());
    if nui.sessions.len() > 1 {
        spans.push(Span::styled(format!(" · {}", session.name), theme.muted));
    }
    spans.extend(marks(nui, runtime, &[(at.session, id)], true, theme));
    Entry::pane(Line::from(spans), nui, Some(*at), theme)
}

fn split_mark(nui: &Nui, at: Location, theme: &Theme) -> Option<Span<'static>> {
    let group = nui.window(at)?.split_group(nui.pane(at)?.uid)?;
    Some(Span::styled(format!("╎{} ", group + 1), theme.accent))
}

/// What the terminals inside an item tell, by session and id: how the one of
/// a pane ended, when it doesn't run; that all are stopped, when none runs;
/// and what the programs running call attention to.
fn marks(
    nui: &Nui,
    runtime: &impl Screens,
    inside: &[(usize, u64)],
    pane: bool,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let terminal = |(session, id): (usize, u64)| nui.sessions.get(session)?.terminal(id);
    if pane
        && let [one] = inside
        && let Some(terminal) = terminal(*one).filter(|terminal| terminal.status != Status::Running)
    {
        let (text, color) = status(terminal, theme);
        return vec![Span::styled(format!(" {text}"), color)];
    }
    let running: Vec<(usize, u64)> = inside
        .iter()
        .copied()
        .filter(|inside| {
            terminal(*inside).is_some_and(|terminal| terminal.status == Status::Running)
        })
        .collect();
    let mut spans = Vec::new();
    if !inside.is_empty() && running.is_empty() {
        spans.push(Span::styled(" stopped", theme.notice));
    }
    let (progress, bell) = attention(runtime, &running);
    if let Some(progress) = progress {
        spans.push(Span::styled(format!(" {progress}"), theme.accent));
    }
    if bell {
        spans.push(Span::styled(" bell", theme.notice));
    }
    spans
}

/// What the programs of terminals, by session and id, call attention to:
/// their progress in a word, and whether a bell rang that nobody saw.
fn attention(runtime: &impl Screens, terminals: &[(usize, u64)]) -> (Option<String>, bool) {
    let mut progress: Option<String> = None;
    let mut bell = false;
    for (session, id) in terminals {
        let Some(screen) = runtime.screen_at(*session, *id) else {
            continue;
        };
        let parser = lock(screen);
        let replies = parser.callbacks();
        bell |= replies.bell;
        let word = match replies.progress() {
            None => continue,
            Some((1, percent)) if terminals.len() == 1 => format!("{percent}%"),
            Some((2, _)) => "error".into(),
            Some((4, _)) if terminals.len() == 1 => "paused".into(),
            Some(_) => "working".into(),
        };
        // among many, an error tells the most
        if progress.as_deref() != Some("error") {
            progress = Some(word);
        }
    }
    (progress, bell)
}

/// The input of a name, under the hovered item as in yazi.
fn prompt(
    frame: &mut Frame,
    navigation: &Navigation,
    title: &str,
    input: &str,
    column: Rect,
    top: Rect,
    theme: &Theme,
) -> Option<Position> {
    if top.height < 3 || top.width < 3 {
        return None;
    }
    let hovered = navigation.cursor.get(navigation.focus);
    let height = column.height.saturating_sub(1).max(1);
    let entry = if navigation.focus == Level::Pane {
        height.min(2)
    } else {
        1
    };
    let first = (hovered + 1).saturating_sub(usize::from(height / entry));
    let row = column.y + 1 + (hovered - first) as u16 * entry;
    let width = column.width.max(32).min(top.width);
    let y = (row + entry).min(top.bottom() - 3);
    let popup = Rect::new(column.x.min(top.right() - width), y, width, 3);
    let (shown, cell) = line_input::view(input, navigation.caret, width - 2);
    let cursor = Position::new(popup.x + 1 + cell, popup.y + 1);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(shown).block(popup_block(title, theme)),
        popup,
    );
    Some(cursor)
}

/// The question of a removal or a stop, centered.
fn confirm(
    frame: &mut Frame,
    nui: &Nui,
    navigation: &Navigation,
    operation: &Operation,
    top: Rect,
    theme: &Theme,
) {
    let (focus, cursor) = (navigation.focus, navigation.cursor);
    let what = format!("{} {}", focus.name(), nui.label(focus, cursor));
    let (title, question) = match operation {
        Operation::Remove if focus == Level::Pane => ("Remove?", format!("Remove {what}?")),
        Operation::Remove => ("Remove?", format!("Remove {what} and all inside it?")),
        _ => {
            let session = &nui.sessions[cursor.session];
            let inside = nui.terminals_in(focus, cursor);
            let running = inside
                .iter()
                .filter_map(|id| session.terminal(*id))
                .filter(|t| t.status == Status::Running);
            (
                "Stop?",
                format!("Stop {what}: {} running terminal(s)?", running.count()),
            )
        }
    };
    let width = (Line::raw(question.as_str()).width() as u16 + 4)
        .max(34)
        .min(top.width);
    let height = 5.min(top.height);
    let popup = Rect::new(
        top.x + (top.width - width) / 2,
        top.y + (top.height - height) / 2,
        width,
        height,
    );
    if popup.height < 3 {
        return;
    }
    let lines = vec![
        Line::raw(question),
        Line::raw(""),
        Line::raw("enter: confirm   esc: cancel").fg(theme.muted),
    ];
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines)
            .centered()
            .block(popup_block(title, theme)),
        popup,
    );
}

fn popup_block<'a>(title: &'a str, theme: &Theme) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme.accent))
        .title(title)
}

/// A pane: the screen of its terminal, dimmed when it doesn't run.
/// Returns the cursor of a running terminal, when in sight.
fn pane(
    buffer: &mut Buffer,
    nui: &Nui,
    runtime: &impl Screens,
    at: Location,
    area: Rect,
    scroll: Option<Mark>,
) -> Option<TerminalView> {
    let terminal = nui.shown(at)?;
    terminal_view(
        buffer,
        area,
        runtime.screen_at(at.session, terminal.id)?,
        scroll,
        terminal.status == Status::Running,
    )
}

#[derive(Clone, Copy)]
struct TerminalView {
    cursor: Option<Position>,
    top: Mark,
}

fn terminal_view(
    buffer: &mut Buffer,
    area: Rect,
    screen: &crate::runtime::Screen,
    mark: Option<Mark>,
    running: bool,
) -> Option<TerminalView> {
    if area.is_empty() {
        return None;
    }
    let parser = lock(screen);
    let screen = parser.screen();
    let history = &parser.callbacks().history;
    let view = history.viewport(screen, area.height, mark);
    let offset = view.history_offset();
    let height = offset.min(usize::from(area.height)) as u16;
    if height > 0 {
        draw_rows(
            buffer,
            Rect { height, ..area },
            history.rows_from(offset),
            !running,
        );
    }
    let rest = Rect::new(area.x, area.y + height, area.width, area.height - height);
    let cursor = draw_screen_at(buffer, rest, screen, !running, view.screen_top());
    if view.pinned {
        scroll_mark(buffer, area, view);
    }
    Some(TerminalView {
        cursor: cursor.filter(|_| !view.pinned && running && !screen.hide_cursor()),
        top: history.mark(view.top()),
    })
}

/// Decode just the visible history rows, with their colors.
pub(crate) fn draw_rows<'a>(
    buffer: &mut Buffer,
    area: Rect,
    rows: impl Iterator<Item = &'a str>,
    dim: bool,
) {
    if area.is_empty() {
        return;
    }
    let mut older = vt100::Parser::new(
        NonZeroU16::new(area.height).unwrap(),
        NonZeroU16::new(area.width).unwrap(),
        0,
    );
    for (index, row) in rows.take(usize::from(area.height)).enumerate() {
        if index != 0 {
            older.process(b"\x1b[m\r\n");
        }
        if let Some(row) = vt100::capture::basic_formatted_rows(row, area.width).next() {
            older.process(row.as_bytes());
        }
    }
    draw_screen_at(buffer, area, older.screen(), dim, 0);
}

/// Mark the position at the right edge, without overwriting selectable text.
fn scroll_mark(buffer: &mut Buffer, area: Rect, view: Viewport) {
    let (position, total) = view.position();
    let y = area.y + (position * u64::from(area.height - 1) / total.max(1)) as u16;
    let mut x = area.right() - 1;
    if x > area.x && buffer[(x - 1, y)].symbol().width() > 1 {
        x -= 1;
    }
    buffer[(x, y)].modifier.toggle(Modifier::REVERSED);
}

/// How a terminal is, in words and color: an exit is an error only with a
/// code telling so.
fn status(terminal: &Terminal, theme: &Theme) -> (String, Color) {
    match (terminal.status, terminal.exit) {
        (Status::Running, _) => ("running".into(), theme.active),
        (Status::Stopped, _) => ("stopped".into(), theme.notice),
        (Status::Exited, Some(0)) => ("exited".into(), Color::Gray),
        (Status::Exited, Some(code)) => (format!("exited with {code}"), theme.error),
        (Status::Exited, None) => ("failed to start".into(), theme.error),
    }
}

/// Draw at the given row of the screen and return its cursor when visible.
pub(crate) fn draw_screen_at(
    buffer: &mut Buffer,
    area: Rect,
    screen: &vt100::Screen,
    dim: bool,
    top: u16,
) -> Option<Position> {
    let (rows, cols) = (screen.size().0.get(), screen.size().1.get());
    let (cursor_row, cursor_col) = screen.cursor_position();
    for y in 0..area.height.min(rows - top) {
        let mut x = 0;
        while x < area.width.min(cols) {
            let Some(cell) = screen.cell(top + y, x) else {
                break;
            };
            let position = (area.x + x, area.y + y);
            if cell.is_wide() && x + 1 >= area.width {
                // no room for the second half of a wide character
                buffer[position].reset();
                break;
            }
            let symbol = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            buffer[position]
                .set_symbol(symbol)
                .set_style(cell_style(cell, dim));
            if cell.is_wide() {
                buffer[(position.0 + 1, position.1)].reset();
                x += 2;
            } else {
                x += 1;
            }
        }
    }
    let inside = cursor_row >= top && cursor_row - top < area.height && cursor_col < area.width;
    inside.then(|| Position::new(area.x + cursor_col, area.y + cursor_row - top))
}

fn cell_style(cell: &vt100::Cell, dim: bool) -> Style {
    let mut modifier = Modifier::empty();
    for (on, flag) in [
        (cell.bold(), Modifier::BOLD),
        (cell.dim() || dim, Modifier::DIM),
        (cell.italic(), Modifier::ITALIC),
        (cell.underline(), Modifier::UNDERLINED),
        (cell.inverse(), Modifier::REVERSED),
    ] {
        if on {
            modifier |= flag;
        }
    }
    Style::new()
        .fg(color(cell.fgcolor()))
        .bg(color(cell.bgcolor()))
        .add_modifier(modifier)
}

fn color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(index) => Color::Indexed(index),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// What layouts drew, over the panes.
fn draws(buffer: &mut Buffer, draws: &[Draw]) {
    for draw in draws {
        if buffer.area.contains(Position::new(draw.x, draw.y)) {
            buffer.set_stringn(draw.x, draw.y, &draw.text, draw.width as usize, draw.style);
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::decoration::Icons;
    use crate::folders::tests::foldered;
    use crate::layout;
    use crate::runtime::Runtime;
    use crate::state::tests::sample;

    /// The panel drawn, and its rows as text.
    fn draw(nui: &Nui, decoration: &Decoration, width: u16, height: u16) -> (Buffer, Vec<String>) {
        let (events, _) = std::sync::mpsc::channel();
        let runtime = Runtime::new(events, (24, 80));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                if area.height > 1 {
                    frame.buffer_mut().set_stringn(
                        0,
                        area.height / 2,
                        "untouched base row",
                        area.width as usize,
                        Style::new(),
                    );
                }
                navigation(frame, nui, &runtime, decoration)
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rows = (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        (buffer, rows)
    }

    /// How `text` in row `y` is marked.
    fn marked(buffer: &Buffer, rows: &[String], y: usize, text: &str) -> Modifier {
        let after = rows[y].split_once(text).unwrap().1.chars().count();
        let x = rows[y].chars().count() - after - text.chars().count();
        buffer[(x as u16, y as u16)].modifier
    }

    #[test]
    fn draws_at_any_size() {
        let (events, _) = std::sync::mpsc::channel();
        let runtime = Runtime::new(events, (24, 80));
        let operations = [
            None,
            Some(Operation::Rename {
                input: "x".repeat(50),
            }),
            Some(Operation::Create {
                input: String::new(),
            }),
            Some(Operation::Remove),
            Some(Operation::Stop),
        ];
        let shown = [
            (StateRepresentation::Native, None),
            (StateRepresentation::LsAll, None),
            (StateRepresentation::Fs, None),
            (StateRepresentation::Fs, Some("/home/me/nui")),
        ];
        for (width, height) in [(1, 1), (20, 1), (10, 3), (40, 2), (30, 8), (200, 60)] {
            for operation in operations.clone() {
                for focus in Level::ALL {
                    for (representation, folder) in shown {
                        let mut nui = foldered();
                        nui.representation = representation;
                        nui.navigation = Some(Navigation {
                            focus,
                            cursor: Location::default(),
                            folder: folder.map(Into::into),
                            operation: operation.clone(),
                            caret: None,
                            search: None,
                        });
                        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                        terminal
                            .draw(|frame| navigation(frame, &nui, &runtime, &Decoration::default()))
                            .unwrap();
                    }
                }
            }
        }
    }

    #[test]
    fn global_search_marks_matching_text_on_every_visible_result() {
        let d = Decoration::default();
        let mut nui = sample();
        let panes = &mut nui.sessions[0].workspaces[0].windows[0].panes;
        panes[0].name = Some("mark-one".into());
        panes[0].pi_session = Some(PiSession {
            command: "pi".into(),
            id: "mark-111111".into(),
        });
        panes.push(crate::state::Pane {
            name: Some("mark-two".into()),
            terminal: panes[0].terminal,
            ..Default::default()
        });
        nui.normalize().unwrap();
        let origin = Place::at(&nui, Level::Pane, Location::default()).unwrap();
        let runtime = Runtime::new(std::sync::mpsc::channel().0, (24, 80));
        let panels = crate::panels::Panels::default();
        let mut popup = Popup::new(origin);
        popup.query = "mark".into();
        let results = crate::global_search::matches(&nui, &panels, &runtime, &popup.query);
        let mut terminal = Terminal::new(TestBackend::new(120, 25)).unwrap();
        let activities = Activities::default();
        let git = crate::git_status::Watcher::default();
        let mut badges = PaneBadges::new(&activities, &git);
        terminal
            .draw(|frame| pane_search(frame, &nui, &runtime, &popup, &results, (&d, &mut badges)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let [(badge, id)] = badges.hits.as_slice() else {
            panic!("expected one preview badge");
        };
        assert_eq!(id, "mark-111111");
        let text: String = badge.positions().map(|pos| buffer[pos].symbol()).collect();
        assert_eq!(text, "[pi:…111111]");
        for (i, label) in ["mark-one", "mark-two"].into_iter().enumerate() {
            let (x, y) = buffer
                .area
                .rows()
                .flat_map(|row| row.positions())
                .find_map(|p| {
                    let shown: String = (p.x..(p.x + 8).min(buffer.area.width))
                        .map(|x| buffer[(x, p.y)].symbol())
                        .collect();
                    (shown == label).then_some((p.x, p.y))
                })
                .unwrap();
            let cell = &buffer[(x, y)];
            assert_eq!(cell.fg, d.theme.accent);
            assert!(cell.modifier.contains(Modifier::UNDERLINED));
            assert_eq!(cell.modifier.contains(Modifier::REVERSED), i == 0);
            assert!(!buffer[(x + 4, y)].modifier.contains(Modifier::UNDERLINED));
        }
    }

    #[test]
    fn search_popup_and_container_rows_fit_small_screens() {
        let d = Decoration::default();
        let mut nui = sample();
        nui.normalize().unwrap();
        let origin = Place::at(&nui, Level::Pane, Location::default()).unwrap();
        let (events, _) = std::sync::mpsc::channel();
        let runtime = Runtime::new(events, (24, 80));
        let panels = crate::panels::Panels::default();
        let popup = Popup::new(origin);
        let results = crate::global_search::matches(&nui, &panels, &runtime, "");
        for (w, h) in [(1, 1), (10, 2), (20, 3), (30, 8), (110, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| {
                    for panel in &panels.0 {
                        let area = panel.area(frame.area());
                        for row in Row::ALL {
                            let rows = container(frame, area, panel, true, row, false, &d);
                            assert!(
                                rows.windows(2)
                                    .all(|pair| pair[0].bottom() == pair[1].top())
                            );
                            for at in rows {
                                assert!(at.right() <= area.right() && at.bottom() <= area.bottom());
                            }
                        }
                    }
                    pane_search(
                        frame,
                        &nui,
                        &runtime,
                        &popup,
                        &results,
                        (
                            &d,
                            &mut PaneBadges::new(&Activities::default(), &Default::default()),
                        ),
                    );
                })
                .unwrap();
        }
    }

    #[test]
    fn containers_are_drawers_with_one_line_facing_the_terminal() {
        let d = Decoration::default();
        let unframed = "containers { container top edge=top height=50 border=#false; container bottom edge=bottom height=35 border=#false; container left edge=left width=35 border=#false; container right edge=right width=35 border=#false }";
        let unframed = crate::panels::Panels::decode(
            &unframed.parse::<::kdl::KdlDocument>().unwrap().nodes()[0],
        )
        .unwrap();
        let rect = |(x, y, w, h)| Rect::new(x, y, w, h);
        // title, line, inner; 80x30: top/bottom 15/10 rows, sides 28 columns
        for (panels, cases) in [
            (
                crate::panels::Panels::default(),
                [
                    ("top", (0, 0, 80, 1), Some((0, 14, 80, 1)), (0, 1, 80, 13)),
                    (
                        "bottom",
                        (0, 20, 80, 1),
                        Some((0, 20, 80, 1)),
                        (0, 21, 80, 9),
                    ),
                    ("left", (0, 0, 27, 1), Some((27, 0, 1, 30)), (0, 1, 27, 29)),
                    (
                        "right",
                        (53, 0, 27, 1),
                        Some((52, 0, 1, 30)),
                        (53, 1, 27, 29),
                    ),
                ],
            ),
            (
                unframed,
                [
                    ("top", (0, 0, 80, 1), None, (0, 1, 80, 14)),
                    ("bottom", (0, 20, 80, 1), None, (0, 21, 80, 9)),
                    ("left", (0, 0, 28, 1), None, (0, 1, 28, 29)),
                    ("right", (52, 0, 28, 1), None, (52, 1, 28, 29)),
                ],
            ),
        ] {
            for (name, title, line, inner) in cases {
                let panel = panels.named(name).unwrap();
                let area = panel.area(Rect::new(0, 0, 80, 30));
                let chrome = panel.chrome(area);
                assert_eq!(
                    (chrome.title, chrome.line, chrome.inner),
                    (rect(title), line.map(rect), rect(inner)),
                    "{name}"
                );
                let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
                terminal
                    .draw(|frame| {
                        let [first, _, last] =
                            container(frame, area, panel, true, Row::Content, false, &d);
                        assert_eq!((first.x, first.width), (inner.0, inner.2), "{name}");
                        assert_eq!((first.y, last.bottom()), (inner.1, inner.1 + inner.3));
                    })
                    .unwrap();
                let buffer = terminal.backend().buffer();
                // Lines only face the terminal: none along the screen edges.
                for p in area.positions() {
                    let on_line = chrome.line.is_some_and(|line| line.contains(p));
                    let symbol = buffer[p].symbol();
                    if !on_line {
                        assert!(!symbol.chars().any(|c| "━─┃│".contains(c)), "{name} {p:?}");
                    }
                    if panel.border() {
                        assert_eq!(panel.grip(area, p), on_line, "{name} {p:?}");
                    }
                }
                let row: String = (chrome.title.left()..chrome.title.right())
                    .map(|x| buffer[(x, chrome.title.y)].symbol())
                    .collect();
                let heading = format!("▸ {name} · ");
                let at = if chrome.line == Some(chrome.title) {
                    2
                } else {
                    1
                };
                let found = row.find(&heading).map(|i| row[..i].chars().count());
                assert_eq!(found, Some(at), "{name}: {row}");
            }
        }
    }

    #[test]
    fn rules_inside_join_the_line_facing_the_terminal() {
        let d = Decoration::default();
        let panels = crate::panels::Panels::default();
        // the cell inside, its glyph, the cell of the line, active and not
        for (name, inside, arm, at, joints) in [
            ("top", (40, 13), "│", (40, 14), ["┷", "┴"]),
            ("top", (41, 13), "┃", (41, 14), ["┻", "┸"]),
            ("bottom", (40, 21), "│", (40, 20), ["┯", "┬"]),
            ("left", (26, 5), "─", (27, 5), ["┨", "┤"]),
            ("left", (26, 9), "━", (27, 9), ["┫", "┥"]),
            ("right", (53, 5), "─", (52, 5), ["┠", "├"]),
            // the title row of a side container joins nothing
            ("left", (26, 0), "─", (27, 0), ["┃", "│"]),
        ] {
            for (active, joint) in [true, false].into_iter().zip(joints) {
                let panel = panels.named(name).unwrap();
                let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
                terminal
                    .draw(|frame| {
                        let area = panel.area(frame.area());
                        container(frame, area, panel, active, Row::Content, false, &d);
                        frame.buffer_mut()[inside].set_symbol(arm);
                        container_joints(frame.buffer_mut(), area, panel);
                    })
                    .unwrap();
                let buffer = terminal.backend().buffer();
                assert_eq!(buffer[at].symbol(), joint, "{name} {inside:?}");
            }
        }
    }

    #[test]
    fn only_the_focused_container_row_fills_the_drawer() {
        let panels = crate::panels::Panels::default();
        for panel in &panels.0 {
            for height in [1, 2, 3, 10, 48, 100] {
                let area = panel.area(Rect::new(0, 0, 120, height));
                let inner = panel.chrome(area).inner;
                for focus in Row::ALL {
                    let rows = container_rows(area, panel, focus);
                    assert_eq!(rows.iter().map(|r| r.height).sum::<u16>(), inner.height);
                    for row in Row::ALL {
                        let height = rows[row as usize].height;
                        if row == focus {
                            assert_eq!(
                                height,
                                inner
                                    .height
                                    .saturating_sub(2)
                                    .max(u16::from(inner.height > 0))
                            );
                        } else {
                            assert!(height <= 1);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn only_the_focused_row_is_heavy_reversed_and_tells_insert_mode() {
        let d = Decoration::default();
        let panels = crate::panels::Panels::default();
        let panel = panels.named("top").unwrap();
        let tabs = |insert| Tabs {
            active: 1,
            tabs: ["one", "two"]
                .into_iter()
                .zip(1..)
                .map(|(name, terminal)| crate::container::Tab {
                    name: name.into(),
                    terminal,
                    insert,
                })
                .collect(),
        };
        for insert in [false, true] {
            let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
            terminal
                .draw(|frame| {
                    let area = panel.area(frame.area());
                    let rows = container(frame, area, panel, true, Row::Global, insert, &d);
                    for row in [Row::Global, Row::Local] {
                        let at = rows[row as usize];
                        let focused = row == Row::Global;
                        container_tabs(frame, at, row, Some(&tabs(insert)), focused, None, &d);
                    }
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..20)
                .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let global = rows.iter().position(|r| r.contains(" Global ")).unwrap();
            let local = rows.iter().position(|r| r.contains(" Pane ")).unwrap();
            assert!(rows[global].contains('━'), "{}", rows[global]);
            assert_eq!(
                rows[global].contains(" INSERT "),
                insert,
                "{}",
                rows[global]
            );
            assert!(rows[local].contains('─') && !rows[local].contains('━'));
            assert!(!rows[local].contains(" INSERT "), "{}", rows[local]);
            assert!(marked(buffer, &rows, global, " two ").contains(Modifier::REVERSED));
            assert!(!marked(buffer, &rows, local, " two ").contains(Modifier::REVERSED));
            // the frame takes the color of where keys go
            let color = if insert {
                d.theme.active
            } else {
                d.theme.accent
            };
            assert_eq!(buffer[(0, 0)].fg, color);
        }
    }

    #[test]
    fn named_panes_have_a_dim_path_on_the_next_line() {
        let mut nui = sample();
        let first = Location::default();
        let id = nui.pane(first).unwrap().terminal;
        nui.sessions[0]
            .terminals
            .iter_mut()
            .find(|t| t.id == id)
            .unwrap()
            .cwd = Some("/tmp/pane-location".into());
        let pane = &mut nui.sessions[0].workspaces[0].windows[0].panes[0];
        pane.name = Some("named".into());
        pane.pi_session = Some(PiSession {
            command: "pi".into(),
            id: "named-654321".into(),
        });
        crate::nav::open(&mut nui);
        for view in [StateRepresentation::Native, StateRepresentation::Fs] {
            nui.representation = view;
            let (buffer, rows) = draw(&nui, &Decoration::default(), 180, 30);
            let name = rows.iter().position(|row| row.contains("named")).unwrap();
            assert!(rows[name + 1].contains("pane-location"), "{rows:?}");
            assert!(marked(&buffer, &rows, name + 1, "pane-location").contains(Modifier::DIM));
            assert!(rows[1].ends_with("[pi:…654321]"), "{rows:?}");
        }
        crate::search::start(&mut nui);
        let rows = draw(&nui, &Decoration::default(), 180, 30).1;
        assert!(
            rows[1].ends_with("[pi:…654321]")
                && rows[2].contains("named")
                && rows[3].contains("/tmp/pane-location"),
            "{rows:?}"
        );
    }

    #[test]
    fn welcome_groups_the_keys_and_glossary() {
        for (width, height) in [(110, 30), (55, 20), (12, 4)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    welcome(
                        frame,
                        frame.area(),
                        "Welcome",
                        "pane-created",
                        &Decoration::default(),
                    )
                })
                .unwrap();
            if width > 20 {
                let b = terminal.backend().buffer();
                let text: String = b.content.iter().map(|cell| cell.symbol()).collect();
                for label in [
                    "Keybindings",
                    "Glossary",
                    "Ctrl+Alt+,",
                    "Ctrl+Alt+T",
                    "Activity: Welcome",
                ] {
                    assert!(text.contains(label), "{label}: {text}");
                }
            }
        }
    }

    #[test]
    fn search_shows_results_and_origin_and_handles_any_size() {
        let mut nui = sample();
        crate::nav::open(&mut nui);
        crate::search::start(&mut nui);
        let rows = draw(&nui, &Decoration::default(), 120, 20).1;
        assert!(rows[0].contains("1/4 panes"), "{}", rows[0]);
        assert!(rows[2].contains("main ›"), "{}", rows[2]);
        assert!(rows[10].starts_with("untouched base row"));
        for query in ["", "no match", "very long résumé 東京 ".repeat(20).as_str()] {
            for editing in [true, false] {
                let search = nui.navigation.as_mut().unwrap().search.as_mut().unwrap();
                search.query = query.into();
                search.editing = editing;
                for (width, height) in [(1, 1), (20, 1), (10, 3), (40, 2), (30, 8), (200, 60)] {
                    draw(&nui, &Decoration::default(), width, height);
                }
            }
        }
    }

    #[test]
    fn native_folds_sessions_unless_focused_and_previews_the_pane() {
        let mut nui = foldered();
        let top = Location {
            window: 1,
            ..Location::default()
        };
        let mut draw_at = |focus| {
            nui.navigation = Some(Navigation {
                focus,
                cursor: top,
                folder: None,
                operation: None,
                caret: None,
                search: None,
            });
            draw(&nui, &Decoration::default(), 120, 20).1
        };
        // sessions folded to the hovered one, then the levels and the preview
        // of the terminal of the hovered pane, under where it is
        let rows = draw_at(Level::Pane);
        let titles = &rows[1];
        assert!(titles.starts_with(" main│ sh│ windows"), "{titles}");
        assert!(
            titles.contains(" panes") && titles.contains(" main › sh › top › top"),
            "{titles}"
        );
        // focused, sessions unfold and the preview folds to the pane
        let rows = draw_at(Level::Session);
        let titles = &rows[1];
        assert!(
            titles.starts_with(" sessions") && titles.ends_with("│ top"),
            "{titles}"
        );
        assert!(!titles.contains("main › "), "{titles}");
        assert!(rows[10].starts_with("untouched base row"));
        let rows = draw_at(Level::Workspace);
        assert!(rows[1].starts_with(" main│ workspaces"), "{}", rows[1]);
    }

    #[test]
    fn visits_list_on_the_left_and_preview_the_selected_pane() {
        let (events, _) = std::sync::mpsc::channel();
        let runtime = Runtime::new(events, (24, 80));
        let mut nui = sample();
        nui.normalize().unwrap();
        let top = Location {
            window: 1,
            ..Location::default()
        };
        let vim = Location {
            workspace: 1,
            ..Location::default()
        };
        let mut visits = crate::panels::Visits::default();
        let now = Instant::now();
        for at in [vim, top] {
            visits.visit(Place::at(&nui, Level::Pane, at), &HashMap::new(), now);
        }
        visits.open = true;
        visits.step(1, false, now);
        let rows = |visits: &crate::panels::Visits, width: u16, height: u16| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let d = Decoration::default();
                    super::visits(
                        frame,
                        area,
                        &nui,
                        &runtime,
                        visits,
                        (
                            &d,
                            &mut PaneBadges::new(&Activities::default(), &Default::default()),
                        ),
                        true,
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            (0..height)
                .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
                .collect::<Vec<String>>()
        };
        for (width, height) in [(1, 1), (20, 1), (10, 3), (40, 2), (30, 8), (200, 60)] {
            rows(&visits, width, height);
        }
        let shown = rows(&visits, 120, 10);
        assert!(
            shown[0].contains(" visits ") && shown[0].contains(" 2/2 frames "),
            "{}",
            shown[0]
        );
        // the list on the left half; on the right, the selected pane as navigation previews it
        let left: String = shown[1].chars().take(60).collect();
        let right: String = shown[1].chars().skip(60).collect();
        assert!(left.starts_with(" frames"), "{left}");
        assert!(right.starts_with("│ main › vim"), "{right}");
        assert!(
            shown[4].contains("main › vim")
                && !shown[4].chars().skip(60).any(|c| c != ' ' && c != '│'),
            "{}",
            shown[4]
        );
        assert!(
            shown[9].contains("jk move") && shown[9].contains("JK reorder"),
            "{}",
            shown[9]
        );
        visits.reset_selection();
        let right: String = rows(&visits, 120, 10)[1].chars().skip(60).collect();
        assert!(right.starts_with("│ main › sh › top › top"), "{right}");
        visits.cycle(true);
        assert!(rows(&visits, 120, 10).join("\n").contains("most-visited"));
        assert!(rows(&visits, 120, 10).join("\n").contains("1×"));
        visits.cycle(true);
        assert!(rows(&visits, 120, 10).join("\n").contains("long-visited"));
        let shown = rows(&crate::panels::Visits::default(), 120, 10);
        assert!(shown[0].contains(" 0/0 frames "), "{}", shown[0]);
        assert!(shown[2].contains("No visited frames"), "{}", shown[2]);
    }

    #[test]
    fn fs_shows_where_the_person_came_from_is_and_goes() {
        let mut nui = foldered();
        nui.representation = StateRepresentation::Fs;
        let at = |nui: &mut Nui, folder: Option<&str>| {
            let cursor = Location {
                window: 1,
                ..Location::default()
            };
            nui.navigation = Some(Navigation {
                focus: Level::Pane,
                cursor,
                folder: folder.map(Into::into),
                operation: None,
                caret: None,
                search: None,
            });
        };
        at(&mut nui, None);
        let (buffer, rows) = draw(&nui, &Decoration::default(), 120, 20);
        assert!(
            rows[0].contains(" native ") && rows[0].contains(" fs "),
            "{}",
            rows[0]
        );
        // from the folder above, in the folder of the terminal hovered, to its
        // screen under where its pane is
        let titles = &rows[1];
        for title in [
            " /home/me/nui ",
            " /home/me/nui/web/src ",
            " main › sh › top › top",
        ] {
            assert!(titles.contains(title), "{title}: {titles}");
        }
        // folders and terminals by their icons, of a Nerd Font or plain
        for icons in [Icons::Nerd, Icons::Plain] {
            let mut decoration = Decoration::default();
            decoration.icons = icons;
            let (_, rows) = draw(&nui, &decoration, 120, 20);
            let (folder, terminal) = (icons.folder(), icons.terminal());
            let expected = [
                (2, format!("{folder} web/src/")),
                (2, format!("{terminal} top · main")),
                (3, format!("{folder} yalij/")),
            ];
            for (row, text) in expected {
                assert!(rows[row].contains(&text), "{text}: {}", rows[row]);
            }
        }
        // marked: the terminal hovered, and the folder it is in
        assert!(
            marked(&buffer, &rows, 2, "top · main").contains(Modifier::REVERSED | Modifier::BOLD)
        );
        assert!(marked(&buffer, &rows, 2, "web/src/").contains(Modifier::REVERSED));
        assert!(!marked(&buffer, &rows, 3, "yalij/").contains(Modifier::REVERSED));
        // only to move in: no operations among the keys
        assert!(
            rows[9].contains("[] tabs") && !rows[9].contains("rename"),
            "{}",
            rows[9]
        );
        assert!(rows[10].starts_with("untouched base row"));
        // a folder hovered leads to its items, the way to the terminal underlined
        at(&mut nui, Some("/home/me/nui/web/src"));
        let (buffer, rows) = draw(&nui, &Decoration::default(), 120, 20);
        let titles = &rows[1];
        assert!(
            titles.trim_end().ends_with(" /home/me/nui/web/src"),
            "{titles}"
        );
        assert!(marked(&buffer, &rows, 2, "top · main").contains(Modifier::UNDERLINED));
        assert!(rows[10].starts_with("untouched base row"));
        // a long path keeps its end
        assert_eq!(tail("/home/me/nui/yalij", 8), "…i/yalij");
        assert_eq!(tail("/home", 8), "/home");
    }

    #[test]
    fn stopped_and_exited_panes_show_a_restart_hint_when_no_screen_remains() {
        let (events, _) = std::sync::mpsc::channel();
        let runtime = Runtime::new(events, (24, 80));
        let mut nui = sample();
        let area = Rect::new(0, 0, 80, 3);
        for (status, exit, text) in [
            (Status::Stopped, None, "stopped"),
            (Status::Exited, Some(0), "exited"),
            (Status::Exited, Some(2), "exited with 2"),
            (Status::Exited, None, "failed to start"),
        ] {
            let shown = &mut nui.sessions[0].terminals[0];
            (shown.status, shown.exit) = (status, exit);
            let scene = layout::scene(
                &nui,
                Level::Session,
                Location::default(),
                area,
                layout::View::default(),
                &mut |_, c| layout::tabs(c),
            );
            let d = Decoration::default();
            let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
            terminal
                .draw(|frame| {
                    view(frame, &nui, &runtime, &scene, true, &d, &Default::default());
                })
                .unwrap();
            let top: String = terminal.backend().buffer().content()[..area.width as usize]
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert_eq!(top.trim_end(), format!("{text} · enter: restart"));
            crate::nav::open(&mut nui);
            let (_, rows) = draw(&nui, &d, 200, 12);
            assert!(rows.iter().any(|row| row.contains(text)), "{rows:?}");
        }
    }
}
