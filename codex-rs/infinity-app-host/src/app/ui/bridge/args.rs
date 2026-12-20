#![allow(dead_code)]

use crate::app::ui::bridge::UiBridgeError;
use serde_json::Map;
use serde_json::Value;
use std::future::Future;
use tokio::runtime::Handle;

#[derive(Debug, Clone)]
// Bridge parameter adapter: supports object args and positional array args.
pub(crate) enum Args {
    Named(Map<String, Value>),
    Indexed(Vec<Value>),
}

pub(crate) fn arg_string_by_name(
    args: &Map<String, Value>,
    label: &str,
) -> Result<String, UiBridgeError> {
    args.get(label)
        .and_then(Value::as_str)
        .map(std::string::ToString::to_string)
        .ok_or_else(|| UiBridgeError::MissingArg {
            label: label.to_string(),
        })
}

pub(crate) fn arg_string_by_index(
    args: &[Value],
    index: usize,
    label: &str,
) -> Result<String, UiBridgeError> {
    args.get(index)
        .and_then(Value::as_str)
        .map(std::string::ToString::to_string)
        .ok_or_else(|| UiBridgeError::MissingArg {
            label: label.to_string(),
        })
}

pub(crate) fn arg_string_or_by_name(
    args: &Map<String, Value>,
    label: &str,
    default: &str,
) -> String {
    args.get(label)
        .and_then(Value::as_str)
        .map(std::string::ToString::to_string)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

pub(crate) fn arg_string_opt_by_name(args: &Map<String, Value>, label: &str) -> Option<String> {
    args.get(label)
        .and_then(Value::as_str)
        .map(std::string::ToString::to_string)
        .filter(|value| !value.trim().is_empty())
}

pub(crate) fn arg_string_or_by_index(args: &[Value], index: usize) -> Option<String> {
    args.get(index)
        .and_then(Value::as_str)
        .map(std::string::ToString::to_string)
        .filter(|value| !value.trim().is_empty())
}

pub(crate) fn arg_string_opt_by_index(args: &[Value], index: usize) -> Option<String> {
    arg_string_or_by_index(args, index)
}

pub(crate) fn arg_usize_by_name(args: &Map<String, Value>, label: &str) -> Option<usize> {
    args.get(label)
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
}

pub(crate) fn arg_usize_by_index(args: &[Value], index: usize) -> Option<usize> {
    args.get(index)
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
}

pub(crate) fn arg_u64_by_name(args: &Map<String, Value>, label: &str) -> Option<u64> {
    args.get(label).and_then(Value::as_u64)
}

pub(crate) fn arg_u64_by_index(args: &[Value], index: usize) -> Option<u64> {
    args.get(index).and_then(Value::as_u64)
}

pub(crate) async fn run_on_runtime<T, F, E>(handle: &Handle, fut: F) -> Result<T, UiBridgeError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, E>> + Send + 'static,
    E: Into<UiBridgeError> + Send + 'static,
{
    handle
        .spawn(fut)
        .await
        .map_err(|e| UiBridgeError::Internal(e.to_string()))?
        .map_err(Into::into)
}
