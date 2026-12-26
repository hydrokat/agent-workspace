//! Bounded newline-delimited JSON-RPC 2.0 framing and version negotiation for MCP stdio.

use std::io::BufRead;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SUPPORTED_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
pub const LATEST_VERSION: &str = SUPPORTED_VERSIONS[0];
pub const MAX_MCP_LINE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;

pub const ERR_PARSE: i64 = -32700;
pub const ERR_INVALID_REQUEST: i64 = -32600;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL: i64 = -32603;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

pub fn negotiate_version(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested {
        for supported in SUPPORTED_VERSIONS {
            if supported == req {
                return supported;
            }
        }
    }
    LATEST_VERSION
}

pub fn check_depth(value: &Value, max_depth: usize) -> Result<(), &'static str> {
    if max_depth == 0 {
        return Err("JSON nesting exceeds maximum depth");
    }
    match value {
        Value::Array(items) => {
            for item in items {
                check_depth(item, max_depth - 1)?;
            }
        }
        Value::Object(map) => {
            for val in map.values() {
                check_depth(val, max_depth - 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn parse_request_line(line: &str) -> Result<JsonRpcRequest, JsonRpcResponse> {
    let value: Value = serde_json::from_str(line)
        .map_err(|_| JsonRpcResponse::err(Value::Null, ERR_PARSE, "invalid JSON"))?;
    if check_depth(&value, MAX_JSON_DEPTH).is_err() {
        let id = value.get("id").cloned().unwrap_or(Value::Null);
        return Err(JsonRpcResponse::err(
            id,
            ERR_INVALID_REQUEST,
            "JSON nesting exceeds maximum depth",
        ));
    }
    let id_hint = value.get("id").cloned().unwrap_or(Value::Null);
    let req: JsonRpcRequest = serde_json::from_value(value).map_err(|err| {
        JsonRpcResponse::err(
            id_hint.clone(),
            ERR_INVALID_REQUEST,
            format!("invalid request: {err}"),
        )
    })?;
    if req.jsonrpc != "2.0" {
        return Err(JsonRpcResponse::err(
            req.id.unwrap_or(Value::Null),
            ERR_INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
        ));
    }
    Ok(req)
}

pub enum LineRead {
    Eof,
    Line(String),
    TooLarge,
}

pub fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<LineRead> {
    let mut buf = Vec::new();
    let mut overflow = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            if buf.is_empty() && !overflow {
                return Ok(LineRead::Eof);
            }
            break;
        }
        if let Some(pos) = chunk.iter().position(|b| *b == b'\n') {
            if !overflow && buf.len() + pos <= max_bytes {
                buf.extend_from_slice(&chunk[..pos]);
            } else {
                overflow = true;
            }
            reader.consume(pos + 1);
            break;
        }
        let len = chunk.len();
        if !overflow && buf.len() + len <= max_bytes {
            buf.extend_from_slice(chunk);
        } else {
            overflow = true;
        }
        reader.consume(len);
    }
    if overflow {
        return Ok(LineRead::TooLarge);
    }
    let s = String::from_utf8(buf)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid UTF-8 line"))?;
    Ok(LineRead::Line(s))
}

pub fn initialize_result(client_version: Option<&str>) -> Value {
    json!({
        "protocolVersion": negotiate_version(client_version),
        "capabilities": {
            "tools": { "listChanged": false },
            "resources": { "listChanged": false }
        },
        "serverInfo": {
            "name": "tandem",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}
