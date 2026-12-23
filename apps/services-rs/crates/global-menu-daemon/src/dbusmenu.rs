//! Canonical DBusMenu (`com.canonical.dbusmenu`) リーダーとクリック起動。

use crate::gtk_menus::normalize_separators;
use crate::model::{
    claim_key, format_dbusmenu_shortcut, format_key_parts, val_bool, val_i32, val_str, MenuNode,
    CLIENT_TIMEOUT,
};
use crate::registrar::{RegistrarState, REGISTRAR_BUS, REGISTRAR_PATH};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::timeout;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

#[derive(Debug, Clone)]
struct RawDbusMenuItem {
    id: i32,
    props: HashMap<String, OwnedValue>,
    children: Vec<RawDbusMenuItem>,
}

#[derive(Debug, Clone)]
struct DbusMenuPropsSnapshot {
    label: String,
    enabled: bool,
    visible: bool,
    separator: bool,
    toggle_type: String,
    toggle_state: bool,
    accel: Option<String>,
}

#[derive(Debug, Default)]
pub struct DbusAppMenuState {
    pub xid: u32,
    pub service_name: String,
    pub object_path: String,
    pub top_level_menus: Vec<String>,
    pub nodes: Vec<MenuNode>,
    pub actions: HashMap<String, i32>,
    item_props: HashMap<i32, DbusMenuPropsSnapshot>,
    id_tree: Option<RawDbusMenuItem>,
}

impl DbusAppMenuState {
    pub fn new(xid: u32) -> Self {
        Self {
            xid,
            ..Default::default()
        }
    }

    pub fn clear(&mut self) {
        self.top_level_menus.clear();
        self.nodes.clear();
        self.actions.clear();
        self.item_props.clear();
        self.id_tree = None;
    }

    pub async fn resolve_and_fetch(
        &mut self,
        conn: &zbus::Connection,
        registrar: &Arc<Mutex<RegistrarState>>,
    ) {
        if self.xid == 0 {
            self.clear();
            return;
        }
        if let Some((svc, path)) = resolve_menu_owner(conn, registrar, self.xid).await {
            self.service_name = svc;
            self.object_path = path;
            self.fetch_layout(conn).await;
        } else {
            self.service_name.clear();
            self.object_path.clear();
            self.clear();
        }
    }

    pub async fn fetch_layout(&mut self, conn: &zbus::Connection) {
        self.clear();
        if self.service_name.is_empty() || self.object_path.is_empty() {
            return;
        }
        let Ok(obj_path) = ObjectPath::try_from(self.object_path.as_str()) else {
            return;
        };
        let Ok(proxy) = zbus::Proxy::new(
            conn,
            self.service_name.as_str(),
            obj_path,
            "com.canonical.dbusmenu",
        )
        .await
        else {
            return;
        };

        let Ok(Ok((_rev, root_val))) = timeout(
            CLIENT_TIMEOUT,
            proxy.call::<_, _, (u32, OwnedValue)>("GetLayout", &(0i32, -1i32, Vec::<String>::new())),
        )
        .await
        else {
            return;
        };

        let Some(mut root) = parse_layout_value(&root_val) else {
            return;
        };
        self.expand_lazy_submenus(&proxy, &mut root, 0).await;
        self.rebuild_from_raw(&root);
        self.id_tree = Some(root);
    }

    #[allow(clippy::only_used_in_recursion)]
    async fn expand_lazy_submenus(
        &self,
        proxy: &zbus::Proxy<'_>,
        item: &mut RawDbusMenuItem,
        depth: usize,
    ) {
        if depth > 6 {
            return;
        }
        let is_submenu = item
            .props
            .get("children-display")
            .and_then(|v| val_str(v))
            .is_some_and(|s| s == "submenu");

        if is_submenu && item.children.is_empty() {
            let item_id = item.id;
            let now_ts = unix_secs_u32();
            let _ = timeout(
                CLIENT_TIMEOUT,
                proxy.call::<_, _, bool>("AboutToShow", &(item_id,)),
            )
            .await;
            let _ = timeout(
                CLIENT_TIMEOUT,
                proxy.call::<_, _, ()>(
                    "Event",
                    &(item_id, "opened", Value::from("not used"), now_ts),
                ),
            )
            .await;
            if let Ok(Ok((_rev, sub_val))) = timeout(
                CLIENT_TIMEOUT,
                proxy.call::<_, _, (u32, OwnedValue)>(
                    "GetLayout",
                    &(item_id, -1i32, Vec::<String>::new()),
                ),
            )
            .await
            {
                if let Some(parsed) = parse_layout_value(&sub_val) {
                    item.props = parsed.props;
                    item.children = parsed.children;
                }
            }
            // Qt アプリがメニューを開きっぱなしと誤認してキー入力を止めないよう即座に closed を送る
            let _ = timeout(
                CLIENT_TIMEOUT,
                proxy.call::<_, _, ()>(
                    "Event",
                    &(item_id, "closed", Value::from("not used"), unix_secs_u32()),
                ),
            )
            .await;
        }

        for child in &mut item.children {
            Box::pin(self.expand_lazy_submenus(proxy, child, depth + 1)).await;
        }
    }

    fn rebuild_from_raw(&mut self, root: &RawDbusMenuItem) {
        self.nodes.clear();
        self.actions.clear();
        self.top_level_menus.clear();
        self.item_props.clear();
        let mut used_keys = HashSet::new();

        for child in &root.children {
            let snap = snapshot_from_props(&child.props);
            if snap.visible && !snap.separator && !snap.label.is_empty() {
                self.top_level_menus.push(snap.label.clone());
            }
            if let Some(node) = self.build_node(child, &[], &mut used_keys) {
                self.nodes.push(node);
            }
        }
        normalize_separators(&mut self.nodes);
    }

    fn build_node(
        &mut self,
        raw: &RawDbusMenuItem,
        labels: &[String],
        used_keys: &mut HashSet<String>,
    ) -> Option<MenuNode> {
        let snap = snapshot_from_props(&raw.props);
        self.item_props.insert(raw.id, snap.clone());
        if !snap.visible {
            return None;
        }
        if snap.separator {
            return Some(MenuNode::separator());
        }

        let mut next_labels = labels.to_vec();
        if !snap.label.is_empty() && snap.label != "Root" && snap.label != "DBusMenuRoot" {
            next_labels.push(snap.label.clone());
        }

        let mut children = Vec::new();
        for c in &raw.children {
            if let Some(child_node) = self.build_node(c, &next_labels, used_keys) {
                children.push(child_node);
            }
        }

        let key = if children.is_empty() && !snap.label.is_empty() {
            let base = format_key_parts(&next_labels);
            let k = claim_key(&base, used_keys);
            self.actions.insert(k.clone(), raw.id);
            k
        } else {
            format_key_parts(&next_labels)
        };

        if snap.label.is_empty() && children.is_empty() {
            return None;
        }

        Some(MenuNode::Item {
            label: snap.label,
            key,
            enabled: snap.enabled,
            toggle_type: snap.toggle_type,
            toggle_state: snap.toggle_state,
            accel: snap.accel,
            app_menu: false,
            children,
        })
    }

    pub fn apply_properties_updated(
        &mut self,
        updated: Vec<(i32, HashMap<String, OwnedValue>)>,
    ) -> (bool, bool) {
        let mut need_full_refresh = false;
        let mut changed_in_place = false;
        for (id, props) in &updated {
            if props.contains_key("children-display") {
                need_full_refresh = true;
            }
            if let Some(tree) = self.id_tree.as_mut() {
                if update_raw_props(tree, *id, props) {
                    changed_in_place = true;
                }
            }
        }
        if changed_in_place {
            if let Some(tree) = self.id_tree.clone() {
                self.rebuild_from_raw(&tree);
            }
        }
        (changed_in_place, need_full_refresh)
    }

    pub async fn activate(&mut self, conn: &zbus::Connection, key: &str) -> bool {
        let Some(&item_id) = self.actions.get(key) else {
            return false;
        };
        let service_name = self.service_name.clone();
        let object_path = self.object_path.clone();
        if service_name.is_empty() || object_path.is_empty() {
            return false;
        }
        let Ok(obj_path) = ObjectPath::try_from(object_path.as_str()) else {
            return false;
        };
        let Ok(proxy) = zbus::Proxy::new(
            conn,
            service_name.as_str(),
            obj_path,
            "com.canonical.dbusmenu",
        )
        .await
        else {
            return true;
        };

        let res = timeout(
            CLIENT_TIMEOUT,
            proxy.call::<_, _, ()>("Event", &(item_id, "clicked", Value::from(0i32), 0u32)),
        )
        .await;
        if !matches!(res, Ok(Ok(()))) {
            self.fetch_layout(conn).await;
            if let Some(&retry_id) = self.actions.get(key) {
                let _ = timeout(
                    CLIENT_TIMEOUT,
                    proxy.call::<_, _, ()>(
                        "Event",
                        &(retry_id, "clicked", Value::from(0i32), 0u32),
                    ),
                )
                .await;
            }
        }
        true
    }
}

fn update_raw_props(
    node: &mut RawDbusMenuItem,
    target_id: i32,
    updates: &HashMap<String, OwnedValue>,
) -> bool {
    if node.id == target_id {
        for (k, v) in updates {
            node.props.insert(k.clone(), v.clone());
        }
        return true;
    }
    let mut hit = false;
    for child in &mut node.children {
        if update_raw_props(child, target_id, updates) {
            hit = true;
        }
    }
    hit
}

fn snapshot_from_props(props: &HashMap<String, OwnedValue>) -> DbusMenuPropsSnapshot {
    let separator = props
        .get("type")
        .and_then(|v| val_str(v))
        .is_some_and(|t| t == "separator");
    let label = props
        .get("label")
        .and_then(|v| val_str(v))
        .unwrap_or_default();
    let enabled = props
        .get("enabled")
        .and_then(|v| val_bool(v))
        .unwrap_or(true);
    let visible = props
        .get("visible")
        .and_then(|v| val_bool(v))
        .unwrap_or(true);
    let toggle_type = props
        .get("toggle-type")
        .and_then(|v| val_str(v))
        .unwrap_or_default();
    let toggle_state = props
        .get("toggle-state")
        .and_then(|v| val_i32(v))
        .is_some_and(|n| n == 1);
    let accel = format_dbusmenu_shortcut(props);

    DbusMenuPropsSnapshot {
        label,
        enabled,
        visible,
        separator,
        toggle_type,
        toggle_state,
        accel,
    }
}

fn parse_layout_value(v: &Value<'_>) -> Option<RawDbusMenuItem> {
    let s = match v {
        Value::Structure(s) => s,
        Value::Value(inner) => return parse_layout_value(inner),
        _ => return None,
    };
    let fields = s.fields();
    if fields.len() < 3 {
        return None;
    }
    let id = val_i32(&fields[0])?;
    let props = parse_prop_dict(&fields[1]).unwrap_or_default();
    let children = match &fields[2] {
        Value::Array(arr) => arr.iter().filter_map(parse_layout_value).collect(),
        _ => Vec::new(),
    };
    Some(RawDbusMenuItem {
        id,
        props,
        children,
    })
}

fn parse_prop_dict(v: &Value<'_>) -> Option<HashMap<String, OwnedValue>> {
    match v {
        Value::Dict(d) => {
            let mut out = HashMap::new();
            for (k, val) in d.iter() {
                if let Some(ks) = val_str(k) {
                    if let Ok(ov) = OwnedValue::try_from(val.clone()) {
                        out.insert(ks, ov);
                    }
                }
            }
            Some(out)
        }
        Value::Value(inner) => parse_prop_dict(inner),
        _ => None,
    }
}

async fn resolve_menu_owner(
    conn: &zbus::Connection,
    registrar: &Arc<Mutex<RegistrarState>>,
    xid: u32,
) -> Option<(String, String)> {
    if let Some((svc, path)) = registrar.lock().unwrap().get(xid) {
        return Some((svc, path.as_str().to_string()));
    }
    let proxy = zbus::Proxy::new(conn, REGISTRAR_BUS, REGISTRAR_PATH, REGISTRAR_BUS)
        .await
        .ok()?;
    let (svc, path): (String, OwnedObjectPath) = timeout(
        CLIENT_TIMEOUT,
        proxy.call("GetMenuForWindow", &(xid,)),
    )
    .await
    .ok()?
    .ok()?;
    Some((svc, path.as_str().to_string()))
}

fn unix_secs_u32() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dbusmenu_tree_and_skips_hidden_items() {
        let mut file_props = HashMap::new();
        file_props.insert("label".into(), OwnedValue::from(zbus::zvariant::Str::from("_File")));
        file_props.insert("visible".into(), OwnedValue::from(true));

        let mut hidden_props = HashMap::new();
        hidden_props.insert("label".into(), OwnedValue::from(zbus::zvariant::Str::from("Hidden")));
        hidden_props.insert("visible".into(), OwnedValue::from(false));

        let mut quit_props = HashMap::new();
        quit_props.insert("label".into(), OwnedValue::from(zbus::zvariant::Str::from("_Quit")));
        quit_props.insert("enabled".into(), OwnedValue::from(true));

        let root = RawDbusMenuItem {
            id: 0,
            props: HashMap::new(),
            children: vec![RawDbusMenuItem {
                id: 1,
                props: file_props,
                children: vec![
                    RawDbusMenuItem {
                        id: 2,
                        props: hidden_props,
                        children: Vec::new(),
                    },
                    RawDbusMenuItem {
                        id: 3,
                        props: quit_props,
                        children: Vec::new(),
                    },
                ],
            }],
        };

        let mut state = DbusAppMenuState::new(12345);
        state.rebuild_from_raw(&root);
        assert_eq!(state.top_level_menus, vec!["_File"]);
        assert_eq!(state.nodes.len(), 1);
        assert_eq!(
            state.actions.get("_File  \u{00BB}  _Quit"),
            Some(&3)
        );
    }
}
