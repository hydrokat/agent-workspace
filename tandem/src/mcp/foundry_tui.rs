//! Foundry MCP tools for inspecting and controlling live Foundry TUI state.

use serde::Deserialize;
use serde_json::{Value, json};

use super::protocol::{ERR_INTERNAL, ERR_INVALID_PARAMS};
use super::tools::{ok_json, parse_args};
use crate::factory::redact::RedactContext;
use crate::foundry::store::FoundryDb;
use crate::foundry::store::models::{Actor, FOUNDRY_TABS, FOUNDRY_THEMES};
use crate::foundry::store::repo::Repo;

pub fn tool_definitions() -> Vec<Value> {
    let ro = json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let wr = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false });
    vec![
        json!({
            "name": "foundry_tui_state_get",
            "description": "Read the live Foundry TUI state (active tab, repo scope, selection, theme, toggles, focus).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": ro
        }),
        json!({
            "name": "foundry_tui_state_update",
            "description": "Update live Foundry TUI state; synced immediately to the dashboard via SurrealDB LIVE SELECT.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "active_tab": { "type": "string", "enum": ["FORTRESS", "QUERIES", "SPRINTS", "SPECS", "TASKS", "PRS", "SETTINGS"] },
                    "repo_scope": { "type": "string" },
                    "selected_kind": { "type": "string" },
                    "selected_id": { "type": "string" },
                    "running": { "type": "boolean" },
                    "theme": { "type": "string", "enum": ["foundry", "phosphor", "ice", "crimson"] },
                    "show_bubbles": { "type": "boolean" },
                    "show_trails": { "type": "boolean" },
                    "show_packets": { "type": "boolean" },
                    "auto_assign": { "type": "boolean" },
                    "focus_sprint": { "type": "string" },
                    "focus_spec": { "type": "string" },
                    "focus_task": { "type": "string" },
                    "last_room_event": { "type": "string" }
                },
                "additionalProperties": false
            },
            "annotations": wr
        }),
    ]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    active_tab: Option<String>,
    repo_scope: Option<String>,
    selected_kind: Option<String>,
    selected_id: Option<String>,
    running: Option<bool>,
    theme: Option<String>,
    show_bubbles: Option<bool>,
    show_trails: Option<bool>,
    show_packets: Option<bool>,
    auto_assign: Option<bool>,
    focus_sprint: Option<String>,
    focus_spec: Option<String>,
    focus_task: Option<String>,
    last_room_event: Option<String>,
}

pub async fn call_tool<D: FoundryDb>(
    name: &str,
    raw_args: Value,
    repo: &Repo<D>,
    actor: Actor,
    redaction: &RedactContext,
) -> Result<Value, (i64, String)> {
    match name {
        "foundry_tui_state_get" => {
            let _: EmptyArgs = parse_args(raw_args)?;
            let state = repo
                .tui_state()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            Ok(ok_json(json!({ "state": state }), redaction))
        }
        "foundry_tui_state_update" => {
            let args: UpdateArgs = parse_args(raw_args)?;
            let mut state = repo
                .tui_state()
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            if let Some(tab) = args.active_tab {
                let up = tab.to_ascii_uppercase();
                if !FOUNDRY_TABS.contains(&up.as_str()) {
                    return Err((ERR_INVALID_PARAMS, format!("invalid active_tab {tab:?}")));
                }
                state.active_tab = up;
            }
            if let Some(scope) = args.repo_scope {
                state.repo_scope = scope;
            }
            if let Some(k) = args.selected_kind {
                state.selected_kind = Some(k);
            }
            if let Some(i) = args.selected_id {
                state.selected_id = Some(i);
            }
            if let Some(r) = args.running {
                state.running = r;
            }
            if let Some(theme) = args.theme {
                let low = theme.to_ascii_lowercase();
                if !FOUNDRY_THEMES.contains(&low.as_str()) {
                    return Err((ERR_INVALID_PARAMS, format!("invalid theme {theme:?}")));
                }
                state.theme = low;
            }
            if let Some(v) = args.show_bubbles {
                state.show_bubbles = v;
            }
            if let Some(v) = args.show_trails {
                state.show_trails = v;
            }
            if let Some(v) = args.show_packets {
                state.show_packets = v;
            }
            if let Some(v) = args.auto_assign {
                state.auto_assign = v;
            }
            if let Some(v) = args.focus_sprint {
                state.focus_sprint = Some(v);
            }
            if let Some(v) = args.focus_spec {
                state.focus_spec = Some(v);
            }
            if let Some(v) = args.focus_task {
                state.focus_task = Some(v);
            }
            if let Some(v) = args.last_room_event {
                state.last_room_event = Some(v);
            }
            repo.put_tui_state(state.clone())
                .await
                .map_err(|e| (ERR_INTERNAL, e.to_string()))?;
            let _ = repo
                .audit(
                    actor,
                    "foundry.tui_state.update",
                    "main",
                    json!({ "active_tab": state.active_tab, "repo_scope": state.repo_scope }),
                )
                .await;
            Ok(ok_json(json!({ "state": state }), redaction))
        }
        other => Err((ERR_INVALID_PARAMS, format!("unknown tui tool: {other}"))),
    }
}
