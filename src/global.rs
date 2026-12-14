//! Catalog state: session identities, activities, container placements and live presence.
//! Session contents live in independent files, each held by its session server.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use ::kdl::{KdlDocument, KdlNode, KdlValue};

use crate::{
    container::{Prompt, TabPlace},
    global_search::Popup,
    kdl::{self, node},
    panels::{Open, Panel, Panels, Surface},
    state::{Navigation, Nui, StateRepresentation},
    store::suffixed,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub sessions: Vec<u64>,
    pub clients: Vec<Client>,
    pub activities: crate::activity::Activities,
    pub panels: Panels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub id: u64,
    pub session: u64,
    pub profile: Option<String>,
    pub visits: crate::panels::Visits,
    pub list: crate::nav::ls_all::Browser,
    pub nav_list: crate::nav::ls_all::Settings,
    pub overlays: Open,
    pub tab_prompt: Option<Prompt>,
    pub tab_cut: Option<TabPlace>,
    pub pane_search: Option<Popup>,
    /// A live, fullscreen surface that does not need a container.
    pub direct: Option<Surface>,
    pub shelf: crate::editing::Shelf,
    pub visual: Option<crate::visual::Visual>,
    pub navigation: Option<Navigation>,
    pub nav_tabs: crate::nav::tabs::Tabs,
    /// The representation navigation shows, kept while it is closed.
    pub representation: StateRepresentation,
    pub message: Option<String>,
}

pub fn session_dir(global: &Path, id: u64) -> PathBuf {
    suffixed(global, ".sessions").join(id.to_string())
}

pub fn session_path(global: &Path, id: u64) -> PathBuf {
    session_dir(global, id).join("state.kdl")
}

impl Catalog {
    pub fn client(&self, id: u64) -> Option<&Client> {
        self.clients.iter().find(|client| client.id == id)
    }
    pub fn client_mut(&mut self, id: u64) -> Option<&mut Client> {
        self.clients.iter_mut().find(|client| client.id == id)
    }

    pub fn front(&self, id: u64) -> Option<&Panel> {
        let client = self.client(id).filter(|c| c.direct.is_none())?;
        self.panels.named(client.overlays.front()?)
    }

    pub fn surface(&self, id: u64, surface: Surface) -> Option<&Panel> {
        self.client(id)?
            .overlays
            .showing(&self.panels, surface)
            .or_else(|| self.panels.first(surface))
    }

    pub fn settle_panels(&mut self) {
        for c in &mut self.clients {
            if c.direct == Some(Surface::Navigation) && c.navigation.is_none() {
                c.direct = None;
            }
            if self.panels.first(Surface::Navigation).is_none()
                && c.direct != Some(Surface::Navigation)
            {
                c.navigation = None;
            }
            if self.panels.first(Surface::Visits).is_none() {
                c.visits.open = false;
            }
            c.overlays.settle(
                &self.panels,
                c.navigation.is_some() && c.direct != Some(Surface::Navigation),
                c.visits.open,
            );
        }
    }

    /// Toggle a placement, not all containers that happen to show that surface.
    pub fn toggle_panel(&mut self, id: u64, panel: &Panel, next: &mut Nui) {
        let c = self
            .clients
            .iter_mut()
            .find(|c| c.id == id)
            .expect("attached");
        let direct_navigation = c.direct.take() == Some(Surface::Navigation);
        if panel.surface == Surface::LsAll
            && c.overlays.showing(&self.panels, Surface::LsAll).is_none()
        {
            c.list.cursor = None;
        }
        c.overlays.toggle(&panel.name);
        if direct_navigation
            && c.overlays
                .showing(&self.panels, Surface::Navigation)
                .is_none()
        {
            crate::nav::close(next);
        }
        let shown = c.overlays.showing(&self.panels, panel.surface).is_some();
        match panel.surface {
            Surface::Navigation if !shown => crate::nav::close(next),
            Surface::Navigation if next.navigation.is_none() => {
                if c.navigation.is_some() {
                    next.navigation = c.navigation.clone();
                } else {
                    c.nav_tabs.open(next);
                }
            }
            Surface::Navigation => {}
            Surface::Visits => {
                if !c.visits.open && shown {
                    c.visits.reset_selection();
                }
                c.visits.open = shown;
            }
            Surface::LsAll | Surface::Notifications | Surface::Empty => {}
        }
    }

    pub fn encode(&self) -> String {
        let mut root = node("catalog")
            .prop("version", 1)
            .child(self.activities.encode())
            .child(self.panels.encode());
        for id in &self.sessions {
            root = root.child(node("session").arg(*id as i128).0);
        }
        for client in &self.clients {
            let mut child = node("client")
                .arg(client.id as i128)
                .prop("session", client.session as i128);
            if let Some(profile) = &client.profile {
                child = child.prop("profile", profile.as_str());
            }
            if client.representation != StateRepresentation::Native {
                child = child.prop("representation", client.representation.name());
            }
            if client.nav_list != Default::default() {
                child = child.child(client.nav_list.encode("nav-list").0);
            }
            if client.list != Default::default() {
                child = child.child(client.list.encode());
            }
            if let Some(nav) = &client.navigation {
                let mut nav = nav.clone();
                // A navigation location uses indices in memory, stable ids on disk.
                nav.cursor.session = self
                    .sessions
                    .get(nav.cursor.session)
                    .copied()
                    .unwrap_or(client.session) as usize
                    - 1;
                child = child.child(kdl::navigation(&nav));
            }
            if let Some(tabs) = client.nav_tabs.encode() {
                child = child.child(tabs);
            }
            if let Some(order) = client.overlays.encode() {
                child = child.child(order);
            }
            if let Some(prompt) = &client.tab_prompt {
                child = child.child(prompt.encode());
            }
            if let Some(cut) = &client.tab_cut {
                child = child.child(cut.encode());
            }
            if let Some(search) = &client.pane_search {
                child = child.child(search.encode());
            }
            if let Some(v) = &client.visual {
                child = child.child(v.encode());
            }
            if let Some(n) = client.shelf.encode() {
                child = child.child(n);
            }
            if client.visits != Default::default() {
                child = child.child(client.visits.encode());
            }
            if let Some(message) = &client.message {
                child = child.child(node("message").arg(message.as_str()).0);
            }
            root = root.child(child.0);
        }
        let mut doc = KdlDocument::new();
        doc.nodes_mut().push(root.0);
        doc.autoformat();
        format!("// nui-yalij global state: session catalog and live client presence.\n{doc}")
    }

    pub fn decode(text: &str) -> Result<Self, String> {
        let doc: KdlDocument = text
            .parse()
            .map_err(|error| format!("global state: {error}"))?;
        let [root] = doc.nodes() else {
            return Err("expected one catalog node".into());
        };
        check(
            root,
            "catalog",
            &["version"],
            &["session", "client", "activities", "containers"],
            0,
        )?;
        if root.get("version").and_then(KdlValue::as_integer) != Some(1) {
            return Err("unsupported catalog version (expected 1)".into());
        }
        let mut catalog = Catalog::default();
        let mut blocks = HashSet::new();
        let mut ids = HashSet::new();
        let mut clients = HashSet::new();
        for child in children(root) {
            match child.name().value() {
                "activities" if blocks.insert("activities") => {
                    catalog.activities = crate::activity::Activities::decode(child)?
                }
                "containers" if blocks.insert("containers") => {
                    catalog.panels = crate::panels::Panels::decode(child)?
                }
                "activities" | "containers" => return Err("duplicate catalog block".into()),
                "session" => {
                    check(child, "session", &[], &[], 1)?;
                    let id = positive(child.get(0), "session id")?;
                    if !ids.insert(id) {
                        return Err(format!("session {id} is listed twice"));
                    }
                    catalog.sessions.push(id);
                }
                "client" => {
                    check(
                        child,
                        "client",
                        &["session", "profile", "representation"],
                        &[
                            "navigation",
                            "nav-tabs",
                            "nav-list",
                            "ls-all",
                            "message",
                            "visits",
                            "shelf",
                            "vimcp",
                            "overlays",
                            "tab-prompt",
                            "tab-cut",
                            "pane-search",
                        ],
                        1,
                    )?;
                    let id = positive(child.get(0), "client id")?;
                    if !clients.insert(id) {
                        return Err(format!("client {id} is listed twice"));
                    }
                    let session = positive(child.get("session"), "client session")?;
                    let profile = optional_string(child.get("profile"), "profile")?;
                    let representation =
                        match optional_string(child.get("representation"), "representation")? {
                            None => StateRepresentation::Native,
                            Some(name) => StateRepresentation::parse(&name).ok_or_else(|| {
                                format!("client {id}: unknown representation {name}")
                            })?,
                        };
                    let mut visual = None;
                    for n in children(child)
                        .iter()
                        .filter(|n| n.name().value() == "vimcp")
                    {
                        if visual.replace(crate::visual::Visual::decode(n)?).is_some() {
                            return Err("duplicate vimcp".into());
                        }
                    }
                    let mut shelf = None;
                    for n in children(child)
                        .iter()
                        .filter(|n| n.name().value() == "shelf")
                    {
                        if shelf.replace(crate::editing::Shelf::decode(n)?).is_some() {
                            return Err("duplicate shelf".into());
                        }
                    }
                    let mut overlays = None;
                    for n in children(child)
                        .iter()
                        .filter(|n| n.name().value() == "overlays")
                    {
                        if overlays.replace(Open::decode(n)?).is_some() {
                            return Err("duplicate overlays".into());
                        }
                    }
                    let mut visits = None;
                    for n in children(child)
                        .iter()
                        .filter(|n| n.name().value() == "visits")
                    {
                        if visits.replace(crate::panels::Visits::decode(n)?).is_some() {
                            return Err("duplicate visits".into());
                        }
                    }
                    let single = |name: &str| {
                        let mut nodes = children(child).iter().filter(|n| n.name().value() == name);
                        let first = nodes.next();
                        if nodes.next().is_some() {
                            Err(format!("duplicate {name}"))
                        } else {
                            Ok(first)
                        }
                    };
                    let mut projection = Nui::default();
                    if !children(child).is_empty() {
                        let inner = children(child)
                            .iter()
                            .filter(|n| matches!(n.name().value(), "navigation" | "message"))
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("\n");
                        projection = kdl::decode(&inner)?;
                    }
                    catalog.clients.push(Client {
                        id,
                        session,
                        profile,
                        visual,
                        shelf: shelf.unwrap_or_default(),
                        visits: visits.unwrap_or_default(),
                        list: single("ls-all")?
                            .map(crate::nav::ls_all::Browser::decode)
                            .transpose()?
                            .unwrap_or_default(),
                        nav_list: single("nav-list")?
                            .map(crate::nav::ls_all::Settings::decode)
                            .transpose()?
                            .unwrap_or_default(),
                        overlays: overlays.unwrap_or_default(),
                        tab_prompt: single("tab-prompt")?.map(Prompt::decode).transpose()?,
                        tab_cut: single("tab-cut")?.map(TabPlace::decode).transpose()?,
                        pane_search: single("pane-search")?.map(Popup::decode).transpose()?,
                        direct: None,
                        navigation: projection.navigation,
                        nav_tabs: single("nav-tabs")?
                            .map(crate::nav::tabs::Tabs::decode)
                            .transpose()?
                            .unwrap_or_default(),
                        representation,
                        message: projection.message,
                    });
                }
                _ => unreachable!(),
            }
        }
        for client in &mut catalog.clients {
            if !ids.contains(&client.session) {
                return Err(format!(
                    "client {}: unknown session {}",
                    client.id, client.session
                ));
            }
            if let Some(nav) = &mut client.navigation {
                let id = nav.cursor.session as u64 + 1;
                nav.cursor.session = catalog
                    .sessions
                    .iter()
                    .position(|known| *known == id)
                    .ok_or_else(|| {
                        format!(
                            "client {}: navigation names unknown session {id}",
                            client.id
                        )
                    })?;
            }
        }
        catalog.settle_panels();
        Ok(catalog)
    }
}

pub(crate) fn children(node: &KdlNode) -> &[KdlNode] {
    node.children().map(|doc| doc.nodes()).unwrap_or_default()
}

pub(crate) fn optional_string(
    value: Option<&KdlValue>,
    what: &str,
) -> Result<Option<String>, String> {
    value
        .map(|value| {
            value
                .as_string()
                .map(str::to_owned)
                .ok_or_else(|| format!("{what} must be a string"))
        })
        .transpose()
}

pub(crate) fn positive(value: Option<&KdlValue>, what: &str) -> Result<u64, String> {
    value
        .and_then(KdlValue::as_integer)
        .and_then(|n| u64::try_from(n).ok())
        .filter(|n| *n > 0 && *n < usize::MAX as u64)
        .ok_or_else(|| format!("{what} must be a positive integer"))
}

pub(crate) fn check(
    node: &KdlNode,
    name: &str,
    props: &[&str],
    allowed: &[&str],
    args: usize,
) -> Result<(), String> {
    let mut seen = HashSet::new();
    if node.name().value() != name {
        return Err(format!("expected {name}"));
    }
    let mut count = 0;
    for entry in node.entries() {
        match entry.name() {
            None => count += 1,
            Some(key) if props.contains(&key.value()) && seen.insert(key.value()) => {}
            Some(key) => {
                return Err(format!(
                    "{name}: unknown or duplicate property {}",
                    key.value()
                ));
            }
        }
    }
    if count != args {
        return Err(format!("{name}: expected {args} argument(s)"));
    }
    if let Some(child) = children(node)
        .iter()
        .find(|child| !allowed.contains(&child.name().value()))
    {
        return Err(format!("{name}: unknown child {}", child.name().value()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Level, Location, StateRepresentation};

    #[test]
    fn catalog_is_thin_and_navigation_uses_stable_ids() {
        let catalog = Catalog {
            panels: Default::default(),
            activities: Default::default(),
            sessions: vec![8, 3],
            clients: vec![Client {
                id: 5,
                session: 8,
                profile: Some("work".into()),
                visual: None,
                shelf: Default::default(),
                visits: Default::default(),
                list: Default::default(),
                nav_list: Default::default(),
                overlays: Open::decode(&"overlays top".parse().unwrap()).unwrap(),
                tab_prompt: None,
                tab_cut: None,
                pane_search: None,
                direct: None,
                nav_tabs: Default::default(),
                message: Some("hello".into()),
                navigation: Some(Navigation {
                    focus: Level::Pane,
                    cursor: Location {
                        session: 1,
                        ..Location::default()
                    },
                    folder: Some("/home/me".into()),
                    operation: None,
                    caret: None,
                    search: None,
                }),
                representation: StateRepresentation::Fs,
            }],
        };
        let text = catalog.encode();
        assert!(
            text.contains("session=3") && text.contains("representation=fs"),
            "{text}"
        );
        assert!(
            !text
                .lines()
                .any(|line| line.trim_start().starts_with("terminal "))
        );
        assert_eq!(Catalog::decode(&text).unwrap(), catalog);
    }

    #[test]
    fn saved_navigation_tabs_keep_their_own_views_and_prompts_on_disk() {
        let catalog = Catalog::decode(
            r#"catalog version=1 {
                session 3
                client 1 session=3 {
                    navigation focus=pane session=3 workspace=1 window=1 pane=1
                    ls-all fs-desc=#true { place 7 session=3 }
                    nav-tabs active=2 {
                        tab representation=fs window-id=6 pane-id=7 {
                            navigation focus=pane session=3 workspace=1 window=2 pane=1
                            nav-list workspace=#true workspace-frames=#true
                            message "parked"
                        }
                        tab
                    }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(catalog.clients[0].nav_tabs.summary(), (1, 2));
        let text = catalog.encode();
        assert!(text.contains("representation=fs") && text.contains("window-id=6"));
        assert_eq!(Catalog::decode(&text).unwrap(), catalog);
    }

    #[test]
    fn unset_borders_frame_every_container_and_restore_content_order() {
        let c = Catalog::decode("catalog version=1 { containers { container lower edge=bottom height=80 shows=visits; container upper edge=top height=80 shows=navigation }; session 1; client 2 session=1 { navigation focus=pane session=1 workspace=1 window=1 pane=1; visits open=#true } }").unwrap();
        assert!(c.panels.0.iter().all(Panel::border));
        let mut open = c.clients[0].overlays.clone();
        let area = ratatui::layout::Rect::new(0, 0, 80, 20);
        let areas = c.panels.areas(area, &open);
        assert_eq!(
            (
                areas[0].1.y,
                areas[0].1.height,
                areas[1].1.y,
                areas[1].1.height
            ),
            (0, 16, 4, 16)
        );
        assert_eq!(open.front(), Some("lower"));
        open.toggle("upper");
        let swapped = c.panels.areas(area, &open);
        assert_eq!(swapped, [areas[1], areas[0]]);
        open.toggle("upper");
        assert_eq!(c.panels.areas(area, &open), [areas[1]]);
        assert_eq!(Catalog::decode(&c.encode()).unwrap(), c);
    }

    #[test]
    fn untouched_051_containers_follow_the_current_defaults() {
        let written = "catalog version=1 { containers { container top edge=top height=50 border=#true shows=navigation; container bottom edge=bottom height=35 border=#false shows=visits } }";
        let c = Catalog::decode(written).unwrap();
        assert_eq!(c.panels, Panels::default());
        assert!(c.panels.0.iter().all(Panel::border));
        assert!(!c.encode().contains("border="));
        // an edited block keeps every setting it states
        let c = Catalog::decode(&written.replace("height=35", "height=40")).unwrap();
        assert!(c.panels.named("top").unwrap().border());
        assert!(!c.panels.named("bottom").unwrap().border());
        let text = c.encode();
        assert!(
            text.contains("border=#false") && text.contains("border=#true"),
            "{text}"
        );
        assert_eq!(Catalog::decode(&text).unwrap(), c);
    }

    #[test]
    fn invalid_catalogs_are_rejected() {
        for text in [
            "catalog version=2",
            "catalog version=1 { session 0 }",
            "catalog version=1 { session 1; session 1 }",
            "catalog version=1 { client 1 session=2 }",
            "catalog version=1 { session 1; client 1 session=1 representation=tree }",
            "catalog version=1 oops=1",
            "catalog version=1 { containers { container top edge=top height=25 border=on shows=visits } }",
            "catalog version=1 { session 1; client 1 session=1 { overlays top top } }",
        ] {
            assert!(Catalog::decode(text).is_err(), "{text}");
        }
    }
}
