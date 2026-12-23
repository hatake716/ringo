//! GTK メニュー (`org.gtk.Menus` / `org.gtk.Actions`) リーダーとアクション実行。

use crate::model::{
    claim_key, format_key_parts, val_bool, val_str, val_u32_pair, MenuNode, CLIENT_TIMEOUT,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tokio::time::timeout;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

#[derive(Debug, Clone, Default)]
pub struct GtkWindowProps {
    pub bus_name: String,
    pub app_path: String,
    pub win_path: String,
    pub menubar_path: String,
    pub appmenu_path: String,
}

#[derive(Debug, Clone)]
pub struct GtkActionTarget {
    pub path: String,
    pub short_name: String,
    pub target: Option<OwnedValue>,
}

type GtkMenuRawItem = HashMap<String, OwnedValue>;
type GtkMenusGroupMap = BTreeMap<(u32, u32), Vec<GtkMenuRawItem>>;
type DescribedAction = (bool, Option<OwnedValue>);

#[derive(Debug, Default)]
pub struct GtkMenuState {
    pub props: GtkWindowProps,
    pub results: HashMap<String, GtkMenusGroupMap>,
    pub groups: HashMap<String, BTreeSet<u32>>,
    pub action_groups: HashMap<String, HashMap<String, DescribedAction>>,
    pub actions: HashMap<String, GtkActionTarget>,
    pub top_level_menus: Vec<String>,
    pub nodes: Vec<MenuNode>,
}

impl GtkMenuState {
    pub fn new(props: GtkWindowProps) -> Self {
        Self {
            props,
            ..Default::default()
        }
    }

    pub async fn close(&self, conn: &zbus::Connection) {
        if self.props.bus_name.is_empty() {
            return;
        }
        for (path, groups) in &self.groups {
            if groups.is_empty() {
                continue;
            }
            let Ok(obj_path) = ObjectPath::try_from(path.as_str()) else {
                continue;
            };
            if let Ok(proxy) = zbus::Proxy::new(
                conn,
                self.props.bus_name.as_str(),
                obj_path,
                "org.gtk.Menus",
            )
            .await
            {
                let ids: Vec<u32> = groups.iter().copied().collect();
                let _ = timeout(CLIENT_TIMEOUT, proxy.call_noreply("End", &(ids,))).await;
            }
        }
    }

    pub async fn fetch(&mut self, conn: &zbus::Connection) {
        self.results.clear();
        self.groups.clear();
        self.action_groups.clear();
        self.nodes.clear();
        self.top_level_menus.clear();
        self.actions.clear();

        if self.props.bus_name.is_empty() {
            return;
        }

        let paths: Vec<String> = [
            self.props.menubar_path.as_str(),
            self.props.appmenu_path.as_str(),
        ]
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| (*p).to_string())
        .collect();

        for path in paths {
            self.results.insert(path.clone(), BTreeMap::new());
            self.groups.insert(path.clone(), BTreeSet::new());
            if self.sync_groups(conn, &path).await.is_err() {
                self.results.remove(&path);
                self.groups.remove(&path);
            }
        }

        if !self.results.is_empty() {
            self.describe_actions(conn).await;
            self.rebuild_tree();
        }
    }

    pub async fn sync_groups(
        &mut self,
        conn: &zbus::Connection,
        path: &str,
    ) -> Result<(), zbus::Error> {
        let obj_path = ObjectPath::try_from(path)?;
        let proxy = zbus::Proxy::new(
            conn,
            self.props.bus_name.as_str(),
            obj_path,
            "org.gtk.Menus",
        )
        .await?;

        for _ in 0..16 {
            let linked = linked_groups(self.results.get(path).unwrap());
            let already = self.groups.get(path).unwrap();
            let to_start: Vec<u32> = linked.difference(already).copied().collect();
            if to_start.is_empty() {
                let dead: Vec<u32> = already.difference(&linked).copied().collect();
                if !dead.is_empty() {
                    if let Some(g) = self.groups.get_mut(path) {
                        for d in &dead {
                            g.remove(d);
                        }
                    }
                    if let Some(m) = self.results.get_mut(path) {
                        m.retain(|(g, _), _| !dead.contains(g));
                    }
                    let _ = timeout(CLIENT_TIMEOUT, proxy.call_noreply("End", &(dead,))).await;
                }
                break;
            }
            if let Some(g) = self.groups.get_mut(path) {
                for id in &to_start {
                    g.insert(*id);
                }
            }
            let reply: Vec<(u32, u32, Vec<GtkMenuRawItem>)> = timeout(
                CLIENT_TIMEOUT,
                proxy.call("Start", &(to_start,)),
            )
            .await
            .map_err(|_| zbus::Error::Failure("org.gtk.Menus.Start timed out".into()))??;

            let map = self.results.get_mut(path).unwrap();
            for (group, menu, items) in reply {
                map.insert((group, menu), items);
            }
        }
        Ok(())
    }

    fn action_path_for_prefix(&self, prefix: &str) -> Option<&str> {
        match prefix {
            "app." if !self.props.app_path.is_empty() => Some(&self.props.app_path),
            "win." if !self.props.win_path.is_empty() => Some(&self.props.win_path),
            "unity." if !self.props.menubar_path.is_empty() => Some(&self.props.menubar_path),
            _ => None,
        }
    }

    async fn describe_actions(&mut self, conn: &zbus::Connection) {
        for prefix in ["app.", "win.", "unity."] {
            let Some(path) = self.action_path_for_prefix(prefix).map(|s| s.to_string()) else {
                continue;
            };
            let Ok(obj_path) = ObjectPath::try_from(path.as_str()) else {
                continue;
            };
            let Ok(proxy) = zbus::Proxy::new(
                conn,
                self.props.bus_name.as_str(),
                obj_path,
                "org.gtk.Actions",
            )
            .await
            else {
                continue;
            };
            let Ok(Ok(described)) = timeout(
                CLIENT_TIMEOUT,
                proxy.call::<_, _, HashMap<String, (bool, String, Vec<OwnedValue>)>>(
                    "DescribeAll",
                    &(),
                ),
            )
            .await
            else {
                continue;
            };
            let mut map = HashMap::new();
            for (name, (enabled, _param_type, state)) in described {
                map.insert(name, (enabled, state.into_iter().next()));
            }
            self.action_groups.insert(prefix.to_string(), map);
        }
    }

    pub fn apply_menus_changed(
        &mut self,
        path: &str,
        changes: Vec<(u32, u32, u32, u32, Vec<GtkMenuRawItem>)>,
    ) -> bool {
        let Some(allowed_groups) = self.groups.get(path) else {
            return false;
        };
        let Some(menus) = self.results.get_mut(path) else {
            return false;
        };
        let mut changed = false;
        for (group, menu, position, removed, added) in changes {
            if !allowed_groups.contains(&group) {
                continue;
            }
            let items = menus.entry((group, menu)).or_default();
            let pos = (position as usize).min(items.len());
            let end = (pos + removed as usize).min(items.len());
            items.splice(pos..end, added);
            changed = true;
        }
        changed
    }

    pub fn apply_actions_changed(
        &mut self,
        prefix: &str,
        removed: Vec<String>,
        enabled_changed: HashMap<String, bool>,
        state_changed: HashMap<String, OwnedValue>,
        added: HashMap<String, (bool, String, Vec<OwnedValue>)>,
    ) -> bool {
        let Some(group) = self.action_groups.get_mut(prefix) else {
            return false;
        };
        let mut touched = false;
        for name in removed {
            if group.remove(&name).is_some() {
                touched = true;
            }
        }
        for (name, (enabled, _pt, state)) in added {
            group.insert(name, (enabled, state.into_iter().next()));
            touched = true;
        }
        for (name, enabled) in enabled_changed {
            let entry = group.entry(name).or_insert((enabled, None));
            entry.0 = enabled;
            touched = true;
        }
        for (name, state) in state_changed {
            let entry = group.entry(name).or_insert((true, None));
            entry.1 = Some(state);
            touched = true;
        }
        if touched {
            self.rebuild_tree();
        }
        touched
    }

    pub fn rebuild_tree(&mut self) {
        self.nodes.clear();
        self.actions.clear();
        self.top_level_menus.clear();
        let mut used_keys = HashSet::new();

        if let Some(menubar) = self.results.get(&self.props.menubar_path).cloned() {
            let mut visited = HashSet::new();
            let (children, _) = self.collect_entries(
                &menubar,
                &[],
                (0, 0),
                &mut used_keys,
                &mut visited,
                false,
                true,
            );
            self.nodes.extend(children);
        }

        if let Some(app_menu) = self.results.get(&self.props.appmenu_path).cloned() {
            let mut visited = HashSet::new();
            let prefix_labels = vec![String::new()];
            let (app_children, _) = self.collect_entries(
                &app_menu,
                &prefix_labels,
                (0, 0),
                &mut used_keys,
                &mut visited,
                false,
                false,
            );
            if !app_children.is_empty() {
                self.nodes.push(MenuNode::Item {
                    label: String::new(),
                    key: String::new(),
                    enabled: true,
                    toggle_type: String::new(),
                    toggle_state: false,
                    accel: None,
                    app_menu: true,
                    children: app_children,
                });
            }
        }

        // 先頭・末尾・連続するセパレーターを整形
        normalize_separators(&mut self.nodes);
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_entries(
        &mut self,
        menus: &GtkMenusGroupMap,
        labels: &[String],
        section: (u32, u32),
        used_keys: &mut HashSet<String>,
        visited: &mut HashSet<(u32, u32)>,
        need_section_sep_before: bool,
        collect_toplevel: bool,
    ) -> (Vec<MenuNode>, bool) {
        if !visited.insert(section) {
            return (Vec::new(), false);
        }
        let mut out = Vec::new();
        let mut has_emitted_content = false;
        let mut prev_section: Option<(u32, u32)> = None;

        let Some(items) = menus.get(&section).cloned() else {
            return (out, need_section_sep_before);
        };

        for item in items {
            if let Some(sub_sec) = item.get(":section").and_then(|v| val_u32_pair(v)) {
                let emit_sep = has_emitted_content
                    && prev_section.is_some_and(|p| p != sub_sec);
                let (mut sub_nodes, _) = self.collect_entries(
                    menus,
                    labels,
                    sub_sec,
                    used_keys,
                    visited,
                    emit_sep,
                    collect_toplevel,
                );
                if !sub_nodes.is_empty() {
                    if emit_sep && !matches!(out.last(), Some(MenuNode::Separator { .. })) {
                        out.push(MenuNode::separator());
                    }
                    out.append(&mut sub_nodes);
                    has_emitted_content = true;
                    prev_section = Some(sub_sec);
                }
                continue;
            }

            let Some(label) = item.get("label").and_then(|v| val_str(v)) else {
                continue;
            };

            if collect_toplevel && labels.is_empty() {
                self.top_level_menus.push(label.clone());
            }

            let action_full = item
                .get("action")
                .and_then(|v| val_str(v))
                .unwrap_or_default();
            let target = item.get("target").cloned();
            let accel = item
                .get("accel")
                .and_then(|v| val_str(v))
                .filter(|s| !s.is_empty());

            let (enabled, toggle_type, toggle_state) =
                self.resolve_action_state(&action_full, target.as_ref());

            let mut menu_path = labels.to_vec();
            menu_path.push(label.clone());
            let base_key = format_key_parts(&menu_path);

            let mut children = Vec::new();
            let key;
            if let Some(sub_menu) = item.get(":submenu").and_then(|v| val_u32_pair(v)) {
                let (c, _) = self.collect_entries(
                    menus,
                    &menu_path,
                    sub_menu,
                    used_keys,
                    visited,
                    false,
                    false,
                );
                children = c;
                key = base_key;
            } else if !action_full.is_empty() {
                key = claim_key(&base_key, used_keys);
                if let Some((prefix, short_name)) = split_action(&action_full) {
                    if let Some(action_path) = self.action_path_for_prefix(prefix) {
                        self.actions.insert(
                            key.clone(),
                            GtkActionTarget {
                                path: action_path.to_string(),
                                short_name: short_name.to_string(),
                                target,
                            },
                        );
                    }
                }
            } else {
                key = base_key;
            }

            if label.is_empty() && children.is_empty() {
                continue;
            }

            out.push(MenuNode::Item {
                label,
                key,
                enabled,
                toggle_type,
                toggle_state,
                accel,
                app_menu: false,
                children,
            });
            has_emitted_content = true;
            prev_section = Some(section);
        }

        (out, false)
    }

    fn resolve_action_state(
        &self,
        action_full: &str,
        target: Option<&OwnedValue>,
    ) -> (bool, String, bool) {
        let Some((prefix, short_name)) = split_action(action_full) else {
            return (true, String::new(), false);
        };
        let Some(group) = self.action_groups.get(prefix) else {
            return (true, String::new(), false);
        };
        let Some((enabled, state_opt)) = group.get(short_name) else {
            return (false, String::new(), false);
        };
        let mut toggle_type = String::new();
        let mut toggle_state = false;
        if let Some(state) = state_opt {
            if let Some(tgt) = target {
                toggle_type = "radio".to_string();
                toggle_state = values_equal(state, tgt);
            } else if let Some(b) = val_bool(state) {
                toggle_type = "checkmark".to_string();
                toggle_state = b;
            }
        }
        (*enabled, toggle_type, toggle_state)
    }

    pub async fn activate(&self, conn: &zbus::Connection, key: &str) -> bool {
        let Some(target) = self.actions.get(key).cloned() else {
            return false;
        };
        if self.props.bus_name.is_empty() || target.path.is_empty() {
            return false;
        }
        let Ok(obj_path) = ObjectPath::try_from(target.path.as_str()) else {
            return false;
        };
        let Ok(proxy) = zbus::Proxy::new(
            conn,
            self.props.bus_name.as_str(),
            obj_path,
            "org.gtk.Actions",
        )
        .await
        else {
            return true;
        };

        let param_vec: Vec<OwnedValue> = match &target.target {
            Some(ov) => vec![ov.clone()],
            None => Vec::new(),
        };
        let platform_data: HashMap<&str, OwnedValue> = HashMap::new();
        let _ = timeout(
            CLIENT_TIMEOUT,
            proxy.call::<_, _, ()>(
                "Activate",
                &(target.short_name.as_str(), param_vec, platform_data),
            ),
        )
        .await;
        true
    }
}

pub fn normalize_separators(nodes: &mut Vec<MenuNode>) {
    let mut cleaned = Vec::with_capacity(nodes.len());
    for node in nodes.drain(..) {
        match node {
            MenuNode::Separator { .. } => {
                if !cleaned.is_empty()
                    && !matches!(cleaned.last(), Some(MenuNode::Separator { .. }))
                {
                    cleaned.push(MenuNode::separator());
                }
            }
            MenuNode::Item {
                label,
                key,
                enabled,
                toggle_type,
                toggle_state,
                accel,
                app_menu,
                mut children,
            } => {
                normalize_separators(&mut children);
                cleaned.push(MenuNode::Item {
                    label,
                    key,
                    enabled,
                    toggle_type,
                    toggle_state,
                    accel,
                    app_menu,
                    children,
                });
            }
        }
    }
    while matches!(cleaned.last(), Some(MenuNode::Separator { .. })) {
        cleaned.pop();
    }
    *nodes = cleaned;
}

fn split_action(action: &str) -> Option<(&str, &str)> {
    for prefix in ["app.", "win.", "unity."] {
        if let Some(rest) = action.strip_prefix(prefix) {
            return Some((prefix, rest));
        }
    }
    None
}

fn values_equal(a: &Value<'_>, b: &Value<'_>) -> bool {
    match (a, b) {
        (Value::Value(ia), ib) => values_equal(ia, ib),
        (ia, Value::Value(ib)) => values_equal(ia, ib),
        (Value::Str(sa), Value::Str(sb)) => sa.as_str() == sb.as_str(),
        (Value::I32(x), Value::I32(y)) => x == y,
        (Value::U32(x), Value::U32(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        _ => a == b,
    }
}

fn linked_groups(menus: &GtkMenusGroupMap) -> BTreeSet<u32> {
    let mut groups = BTreeSet::new();
    let mut seen = HashSet::new();
    let mut todo = vec![(0u32, 0u32)];
    while let Some(key) = todo.pop() {
        if !seen.insert(key) {
            continue;
        }
        groups.insert(key.0);
        if let Some(items) = menus.get(&key) {
            for item in items {
                for link in [":section", ":submenu"] {
                    if let Some(next) = item.get(link).and_then(|v| val_u32_pair(v)) {
                        todo.push(next);
                    }
                }
            }
        }
    }
    groups
}
