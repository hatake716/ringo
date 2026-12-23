//! Native Rust replacement for `apps/spotlight/codex_catalog.py`.

use std::io::{self, Read};

use serde_json::{json, Value};

pub fn question_catalog(catalog: &Value) -> Result<Value, String> {
    let models = catalog
        .as_object()
        .and_then(|o| o.get("models"))
        .and_then(|m| m.as_array())
        .ok_or_else(|| "Codex のモデル一覧に models 配列がありません".to_string())?;
    if models.is_empty() {
        return Err("Codex のモデル一覧が空です".to_string());
    }
    let mut result = catalog.clone();
    let out_models = result
        .get_mut("models")
        .and_then(|m| m.as_array_mut())
        .unwrap();
    for model in out_models {
        let obj = model
            .as_object_mut()
            .ok_or_else(|| "Codex のモデル一覧に有効な slug がありません".to_string())?;
        let valid_slug = obj
            .get("slug")
            .and_then(|s| s.as_str())
            .is_some_and(|s| !s.is_empty());
        if !valid_slug {
            return Err("Codex のモデル一覧に有効な slug がありません".to_string());
        }
        obj.insert("tool_mode".to_string(), json!("direct"));
        obj.insert("multi_agent_version".to_string(), Value::Null);
        obj.insert("apply_patch_tool_type".to_string(), Value::Null);
        obj.insert("experimental_supported_tools".to_string(), json!([]));
    }
    Ok(result)
}

pub fn run_codex_catalog_stdin() -> Result<(), String> {
    let mut raw = String::new();
    io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| format!("Codex の質問用モデル一覧を作れませんでした: {e}"))?;
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("Codex の質問用モデル一覧を作れませんでした: {e}"))?;
    let out = question_catalog(&val)
        .map_err(|e| format!("Codex の質問用モデル一覧を作れませんでした: {e}"))?;
    let mut text = serde_json::to_string_pretty(&out)
        .map_err(|e| format!("Codex の質問用モデル一覧を作れませんでした: {e}"))?;
    text.push('\n');
    print!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_tool_metadata_and_validates() {
        let input = json!({
            "models": [{
                "slug": "gpt-test",
                "tool_mode": "agent",
                "multi_agent_version": "v2",
                "apply_patch_tool_type": "freeform",
                "experimental_supported_tools": ["x"],
                "context_window": 128000
            }]
        });
        let out = question_catalog(&input).unwrap();
        let m = &out["models"][0];
        assert_eq!(m["slug"], "gpt-test");
        assert_eq!(m["tool_mode"], "direct");
        assert!(m["multi_agent_version"].is_null());
        assert!(m["apply_patch_tool_type"].is_null());
        assert_eq!(m["experimental_supported_tools"], json!([]));
        assert_eq!(m["context_window"], 128000);

        assert!(question_catalog(&json!({"models": []})).is_err());
        assert!(question_catalog(&json!({"models": [{"slug": ""}]})).is_err());
    }
}
