use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---- DAP Protocol Messages ----
//
// `DapMessage`/`DapRequest` were unused — the client sends requests by hand
// as raw `json!` objects and parses the `type` field via `msg.get("type")`
// rather than a tagged enum. Only `DapResponse` and `DapEvent` are
// deserialized into.

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DapResponse {
    pub seq: i64,
    pub request_seq: i64,
    pub success: bool,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DapEvent {
    pub seq: i64,
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

// ---- Breakpoint Types ----

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SourceBreakpoint {
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Breakpoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_reference: Option<u32>,
}

// ---- Stack & Variables ----

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct StackFrame {
    pub id: u32,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    pub line: u32,
    pub column: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_column: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Scope {
    pub name: String,
    pub variables_reference: u32,
    pub expensive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub named_variables: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indexed_variables: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(rename = "type")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub var_type: Option<String>,
    pub variables_reference: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub named_variables: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indexed_variables: Option<u32>,
}

// ---- Thread ----

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Thread {
    pub id: u32,
    pub name: String,
}

// ---- Capabilities ----

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_configuration_done_request: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_set_variable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_conditional_breakpoints: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_hit_conditional_breakpoints: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_evaluate_for_hovers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_step_back: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_restart_frame: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_terminate_request: Option<bool>,
    /// The exception kinds the adapter can break on (`raised`,
    /// `uncaught`, …), shown as checkboxes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exception_breakpoint_filters: Option<Vec<ExceptionBreakpointsFilter>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_log_points: Option<bool>,
}

/// One entry of `exceptionBreakpointFilters`.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExceptionBreakpointsFilter {
    pub filter: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
}

// ---- Debug Config (launch.json equivalent) ----

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DebugConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub adapter_type: String,
    pub request: String, // "launch" or "attach"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<std::collections::HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Additional adapter-specific properties
    #[serde(flatten)]
    pub extra: std::collections::HashMap<String, Value>,
}

// `StoppedReason` enum was unused — the `stopped` event's body is forwarded
// as raw `Value` and the reason is matched via `.as_str()`.

// ---- Known Debug Adapters ----

#[derive(Debug, Clone)]
pub struct DebugAdapterConfig {
    pub adapter_type: String,
    pub command: String,
    pub args: Vec<String>,
}

pub fn default_adapters() -> Vec<DebugAdapterConfig> {
    vec![
        // LLDB (for Rust, C, C++)
        DebugAdapterConfig {
            adapter_type: "lldb".to_string(),
            command: "lldb-dap".to_string(),
            args: vec![],
        },
        // CodeLLDB (alternative)
        DebugAdapterConfig {
            adapter_type: "codelldb".to_string(),
            command: "codelldb".to_string(),
            args: vec!["--port".to_string(), "0".to_string()],
        },
        // Node.js debugger
        DebugAdapterConfig {
            adapter_type: "node".to_string(),
            command: "node".to_string(),
            args: vec![],
        },
        // Python - debugpy
        DebugAdapterConfig {
            adapter_type: "debugpy".to_string(),
            command: "python".to_string(),
            args: vec!["-m".to_string(), "debugpy.adapter".to_string()],
        },
        // Go - dlv (Delve)
        DebugAdapterConfig {
            adapter_type: "go".to_string(),
            command: "dlv".to_string(),
            args: vec!["dap".to_string()],
        },
        // GDB
        DebugAdapterConfig {
            adapter_type: "cppdbg".to_string(),
            command: "gdb".to_string(),
            args: vec![],
        },
    ]
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    /// The protocol's field names are camelCase; a struct that forgets to
    /// say so fails to parse and the UI silently shows nothing.
    #[test]
    fn scopes_and_variables_parse_from_adapter_json() {
        let scope: Scope = serde_json::from_value(serde_json::json!({
            "name": "Locals", "variablesReference": 7, "expensive": false, "namedVariables": 2
        }))
        .expect("scope");
        assert_eq!((scope.variables_reference, scope.named_variables), (7, Some(2)));
        let var: Variable = serde_json::from_value(serde_json::json!({
            "name": "acc", "value": "6", "type": "int", "variablesReference": 0
        }))
        .expect("variable");
        assert_eq!((var.name.as_str(), var.var_type.as_deref(), var.variables_reference), ("acc", Some("int"), 0));
        let frame: StackFrame = serde_json::from_value(serde_json::json!({
            "id": 1, "name": "main", "line": 4, "column": 9, "endLine": 4,
            "source": { "name": "main.rs", "path": "/w/main.rs", "sourceReference": 0 }
        }))
        .expect("frame");
        assert_eq!(frame.end_line, Some(4));
        let bp = serde_json::to_value(SourceBreakpoint { line: 3, column: None, condition: None, hit_condition: Some("2".into()), log_message: None }).unwrap();
        assert_eq!(bp["hitCondition"], "2");
        let caps: Capabilities = serde_json::from_value(serde_json::json!({
            "supportsConditionalBreakpoints": true,
            "exceptionBreakpointFilters": [{"filter": "raised", "label": "Raised Exceptions", "default": false}, {"filter": "uncaught", "label": "Uncaught Exceptions", "default": true}]
        }))
        .expect("caps");
        let f = caps.exception_breakpoint_filters.unwrap();
        assert_eq!((f[1].filter.as_str(), f[1].default), ("uncaught", Some(true)));
    }
}
