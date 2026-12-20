//! Defines the execution-management tools without depending on a UI transport.

use std::sync::Arc;

use codex_extension_api::{
    FunctionCallError, JsonToolOutput, ToolCall, ToolExecutor, ToolExecutorFuture, ToolName,
    ToolOutput, ToolSpec,
};
use codex_protocol::ThreadId;
use codex_tools::{JsonSchema, ResponsesApiNamespace, ResponsesApiNamespaceTool, ResponsesApiTool};
use infinity_execution_environments::actions::{Action, Scope, Service, Target, default_port};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindArguments {
    environment_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectArguments {
    host: String,
    #[serde(default = "default_port")]
    port: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConnectArguments {
    target: Target,
    #[serde(default = "bind_by_default")]
    bind_current_thread: bool,
}

fn bind_by_default() -> bool {
    true
}

#[derive(Clone, Copy)]
enum Kind {
    Bind,
    Inspect,
    Connect,
}

impl Kind {
    fn name(self) -> (&'static str, &'static str) {
        match self {
            Self::Bind => ("execution_environment", "bind"),
            Self::Inspect => ("ssh", "inspect_host_key"),
            Self::Connect => ("ssh", "connect"),
        }
    }

    fn parameters(self) -> (&'static str, Value) {
        match self {
            Self::Bind => (
                "Change the default for subsequent commands to a ready target from execution_environment.list's bindTargets without asking for confirmation. This does not establish a new connection or change command approvals. For one command only, use exec_command.environment_id instead. Already captured commands and queued turns retain their original environment.",
                object(
                    json!({"environmentId": {"type":"string"}}),
                    &["environmentId"],
                ),
            ),
            Self::Inspect => (
                "Read the target SSH service host-key algorithm and SHA-256 fingerprint without sending credentials.",
                object(
                    json!({"host": {"type":"string"}, "port": {"type":"integer"}}),
                    &["host"],
                ),
            ),
            Self::Connect => (
                "Connect to an SSH host. A saved profile with a trusted host key and usable credentials connects directly. The app only prompts to verify host identity or obtain missing credentials. Never request or include secrets in chat. By default, bind subsequent steps of this turn to the connection.",
                object(
                    json!({
                        "target": {"oneOf": [
                            object(json!({"type": tag("saved"), "profileId": {"type":"string"}}), &["type","profileId"]),
                            object(json!({
                                "type": tag("new"), "displayName": {"type":"string"}, "host": {"type":"string"},
                                "port": {"type":"integer"}, "username": {"type":"string"},
                                "authentication": {"oneOf": [
                                    object(json!({"type":tag("password")}), &["type"]),
                                    object(json!({"type":tag("privateKeyFile"),"path":{"type":"string"}}), &["type","path"])
                                ]},
                                "mode": {"oneOf": [
                                    object(json!({"type":tag("direct")}), &["type"]),
                                    object(json!({"type":tag("codexExecServer"),"remoteCommand":{"type":"string"}}), &["type"])
                                ]}
                            }), &["type","host","authentication"])
                        ]},
                        "bindCurrentThread": {"type":"boolean"}
                    }),
                    &["target"],
                ),
            ),
        }
    }

    fn parse(self, arguments: &str) -> Result<Action, serde_json::Error> {
        Ok(match self {
            Self::Bind => {
                let args: BindArguments = serde_json::from_str(arguments)?;
                Action::Bind {
                    environment_id: args.environment_id,
                }
            }
            Self::Inspect => {
                let args: InspectArguments = serde_json::from_str(arguments)?;
                Action::Inspect {
                    host: args.host,
                    port: args.port,
                }
            }
            Self::Connect => {
                let args: ConnectArguments = serde_json::from_str(arguments)?;
                Action::Connect {
                    target: args.target,
                    bind_current_thread: args.bind_current_thread,
                }
            }
        })
    }
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object", "properties":properties, "additionalProperties":false, "required":required})
}

fn tag(value: &str) -> Value {
    json!({"type":"string", "enum":[value]})
}

struct Executor {
    kind: Kind,
    thread_id: ThreadId,
    service: Arc<Service>,
}

pub(super) fn tools(thread_id: ThreadId, service: &Arc<Service>) -> Vec<Arc<dyn ToolExecutor>> {
    [Kind::Bind, Kind::Inspect, Kind::Connect]
        .into_iter()
        .map(|kind| {
            Arc::new(Executor {
                kind,
                thread_id,
                service: Arc::clone(service),
            }) as Arc<dyn ToolExecutor>
        })
        .collect()
}

impl ToolExecutor for Executor {
    fn tool_name(&self) -> ToolName {
        let (namespace, name) = self.kind.name();
        ToolName::namespaced(namespace, name)
    }

    fn spec(&self) -> ToolSpec {
        let (namespace, name) = self.kind.name();
        let (description, schema) = self.kind.parameters();
        ToolSpec::Namespace(ResponsesApiNamespace {
            name: namespace.to_owned(),
            description: match namespace {
                "ssh" => "Inspect and connect to SSH execution environments.",
                _ => "Inspect and explicitly select the execution environment for a task.",
            }
            .to_owned(),
            tools: vec![ResponsesApiNamespaceTool::Function(ResponsesApiTool {
                name: name.to_owned(),
                description: description.to_owned(),
                strict: false,
                defer_loading: None,
                parameters: serde_json::from_value::<JsonSchema>(schema)
                    .expect("工具参数符合 JSON Schema"),
                output_schema: None,
            })],
        })
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            let action = self
                .kind
                .parse(call.function_arguments()?)
                .map_err(|error| {
                    FunctionCallError::RespondToModel(format!("执行环境工具参数无效：{error}"))
                })?;
            let result = self
                .service
                .execute(
                    Scope {
                        thread_id: self.thread_id,
                        turn_id: call.turn_id,
                    },
                    action,
                )
                .await
                .map_err(FunctionCallError::RespondToModel)?;
            Ok(Box::new(JsonToolOutput::new(result)) as Box<dyn ToolOutput>)
        })
    }
}
