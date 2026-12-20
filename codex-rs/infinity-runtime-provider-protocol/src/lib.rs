//! Infinity Runtime Provider 控制协议的 Rust 类型。

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDescription {
    pub protocol_version: u32,
    pub provider: String,
    pub provider_version: String,
    pub architecture: String,
    pub capabilities: Vec<ProviderCapability>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ProviderCapability {
    #[serde(rename = "provider.describe")]
    Describe,
    #[serde(rename = "command.exec")]
    CommandExec,
    #[serde(rename = "display.open")]
    DisplayOpen,
    #[serde(rename = "display.launch")]
    DisplayLaunch,
    #[serde(rename = "display.close")]
    DisplayClose,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DisplayTarget {
    None,
    Session { session_id: String },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecParams {
    pub program: String,
    #[serde(rename = "args")]
    pub arguments: Vec<String>,
    #[serde(rename = "cwd")]
    pub working_directory: Option<String>,
    #[serde(rename = "env")]
    pub environment: BTreeMap<String, String>,
    pub display: DisplayTarget,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayOpenParams {
    pub owner_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayOpenResult {
    pub session_id: String,
    pub remote_socket: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayLaunchParams {
    pub session_id: String,
    pub program: String,
    #[serde(rename = "args")]
    pub arguments: Vec<String>,
    #[serde(rename = "cwd")]
    pub working_directory: Option<String>,
    #[serde(rename = "env")]
    pub environment: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayLaunchResult {
    pub process_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayCloseParams {
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl JsonRpcRequest {
    pub fn new<T: Serialize>(
        id: u64,
        method: impl Into<String>,
        params: &T,
    ) -> serde_json::Result<Self> {
        Ok(Self {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.into(),
            params: serde_json::to_value(params)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn success<T: Serialize>(id: u64, result: &T) -> serde_json::Result<Self> {
        Ok(Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(serde_json::to_value(result)?),
            error: None,
        })
    }

    pub fn failure(id: u64, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }

    pub fn into_result(self) -> Result<Value, JsonRpcError> {
        match (self.result, self.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(error),
            _ => Err(JsonRpcError {
                code: -32603,
                message: "响应必须且只能包含 result 或 error".to_string(),
                data: None,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl std::fmt::Display for JsonRpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for JsonRpcError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_request_uses_the_cross_platform_wire_shape() {
        let request = JsonRpcRequest::new(
            7,
            "command.exec",
            &CommandExecParams {
                program: "printf".to_string(),
                arguments: vec!["hello".to_string()],
                working_directory: None,
                environment: BTreeMap::new(),
                display: DisplayTarget::None,
            },
        )
        .expect("request");
        assert_eq!(request.params["args"], serde_json::json!(["hello"]));
        assert_eq!(request.params["display"]["kind"], "none");
    }

    #[test]
    fn response_rejects_ambiguous_result_and_error_states() {
        let response = JsonRpcResponse {
            jsonrpc: "2.0".to_string(),
            id: 1,
            result: Some(Value::Null),
            error: Some(JsonRpcError {
                code: -1,
                message: "invalid".to_string(),
                data: None,
            }),
        };
        assert!(response.into_result().is_err());
    }
}
