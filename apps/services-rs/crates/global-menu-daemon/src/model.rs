//! Orbit Global Menu 互換のメニューツリー JSON モデルと zvariant 補助関数。

use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use zbus::zvariant::{OwnedValue, Value};

pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(2);
pub const KEY_SEPARATOR: &str = "  \u{00BB}  ";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MenuNode {
    Separator {
        separator: bool,
    },
    Item {
        label: String,
        key: String,
        enabled: bool,
        #[serde(rename = "toggleType")]
        toggle_type: String,
        #[serde(rename = "toggleState")]
        toggle_state: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        accel: Option<String>,
        #[serde(rename = "appMenu", skip_serializing_if = "is_false")]
        app_menu: bool,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        children: Vec<MenuNode>,
    },
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl MenuNode {
    pub fn separator() -> Self {
        Self::Separator { separator: true }
    }
}

pub fn format_key_parts(parts: &[String]) -> String {
    parts.join(KEY_SEPARATOR)
}

pub fn claim_key(base: &str, used: &mut HashSet<String>) -> String {
    let mut candidate = base.to_string();
    let mut n = 2usize;
    while used.contains(&candidate) {
        candidate = format!("{base}  #{n}");
        n += 1;
    }
    used.insert(candidate.clone());
    candidate
}

pub fn val_str(v: &Value<'_>) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::ObjectPath(p) => Some(p.as_str().to_string()),
        Value::Value(inner) => val_str(inner),
        _ => None,
    }
}

pub fn val_bool(v: &Value<'_>) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::U8(n) => Some(*n != 0),
        Value::I32(n) => Some(*n != 0),
        Value::U32(n) => Some(*n != 0),
        Value::Value(inner) => val_bool(inner),
        _ => None,
    }
}

pub fn val_i32(v: &Value<'_>) -> Option<i32> {
    match v {
        Value::I32(n) => Some(*n),
        Value::U32(n) => i32::try_from(*n).ok(),
        Value::I64(n) => i32::try_from(*n).ok(),
        Value::I16(n) => Some(i32::from(*n)),
        Value::U16(n) => Some(i32::from(*n)),
        Value::Value(inner) => val_i32(inner),
        _ => None,
    }
}

pub fn val_u32(v: &Value<'_>) -> Option<u32> {
    match v {
        Value::U32(n) => Some(*n),
        Value::I32(n) => u32::try_from(*n).ok(),
        Value::U16(n) => Some(u32::from(*n)),
        Value::U64(n) => u32::try_from(*n).ok(),
        Value::Value(inner) => val_u32(inner),
        _ => None,
    }
}

pub fn val_u32_pair(v: &Value<'_>) -> Option<(u32, u32)> {
    match v {
        Value::Structure(s) => {
            let fields = s.fields();
            if fields.len() >= 2 {
                Some((val_u32(&fields[0])?, val_u32(&fields[1])?))
            } else {
                None
            }
        }
        Value::Array(arr) => {
            let elems: Vec<_> = arr.iter().collect();
            if elems.len() >= 2 {
                Some((val_u32(elems[0])?, val_u32(elems[1])?))
            } else {
                None
            }
        }
        Value::Value(inner) => val_u32_pair(inner),
        _ => None,
    }
}

pub fn val_str_list(v: &Value<'_>) -> Option<Vec<String>> {
    match v {
        Value::Array(arr) => Some(arr.iter().filter_map(val_str).collect()),
        Value::Value(inner) => val_str_list(inner),
        _ => None,
    }
}

pub fn format_dbusmenu_shortcut(props: &HashMap<String, OwnedValue>) -> Option<String> {
    let val = props.get("shortcut")?;
    let outer = match &**val {
        Value::Array(a) => a,
        Value::Value(inner) => match &**inner {
            Value::Array(a) => a,
            _ => return None,
        },
        _ => return None,
    };
    let first_seq = outer.iter().next()?;
    let seq = val_str_list(first_seq)?;
    if seq.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (idx, part) in seq.iter().enumerate() {
        if idx + 1 < seq.len() {
            out.push('<');
            out.push_str(part);
            out.push('>');
        } else {
            out.push_str(part);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn serialize_tree(nodes: &[MenuNode]) -> String {
    serde_json::to_string(nodes).unwrap_or_else(|_| "[]".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_key_disambiguates_duplicates() {
        let mut used = HashSet::new();
        assert_eq!(claim_key("File  \u{00BB}  Save", &mut used), "File  \u{00BB}  Save");
        assert_eq!(
            claim_key("File  \u{00BB}  Save", &mut used),
            "File  \u{00BB}  Save  #2"
        );
        assert_eq!(
            claim_key("File  \u{00BB}  Save", &mut used),
            "File  \u{00BB}  Save  #3"
        );
    }

    #[test]
    fn serializes_nodes_with_expected_camel_case_fields() {
        let nodes = vec![MenuNode::Item {
            label: "_File".into(),
            key: "_File".into(),
            enabled: true,
            toggle_type: String::new(),
            toggle_state: false,
            accel: None,
            app_menu: false,
            children: vec![
                MenuNode::Item {
                    label: "_Save".into(),
                    key: "_File  \u{00BB}  _Save".into(),
                    enabled: true,
                    toggle_type: "checkmark".into(),
                    toggle_state: true,
                    accel: Some("<Control>s".into()),
                    app_menu: false,
                    children: Vec::new(),
                },
                MenuNode::separator(),
            ],
        }];

        let json: serde_json::Value = serde_json::from_str(&serialize_tree(&nodes)).unwrap();
        let arr = json.as_array().unwrap();
        assert_eq!(arr[0]["label"], "_File");
        assert!(arr[0].get("appMenu").is_none());
        let child0 = &arr[0]["children"][0];
        assert_eq!(child0["toggleType"], "checkmark");
        assert_eq!(child0["toggleState"], true);
        assert_eq!(child0["accel"], "<Control>s");
        assert_eq!(arr[0]["children"][1]["separator"], true);
    }
}
