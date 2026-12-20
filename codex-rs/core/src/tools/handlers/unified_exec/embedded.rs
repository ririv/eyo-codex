//! 内嵌前台命令沿用 exec_command 的工作目录、事件和返回格式，不分配进程会话。

use super::ExecCommandArgs;
use super::ExecCommandWorkdirArgs;
use crate::function_tool::FunctionCallError;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::AbortedToolOutput;
use crate::tools::context::ExecCommandToolOutput;
use crate::tools::context::SharedTurnDiffTracker;
use crate::tools::context::ToolOutput;
use crate::tools::context::boxed_tool_output;
use crate::tools::events::ToolEmitter;
use crate::tools::events::ToolEventCtx;
use crate::tools::events::ToolEventFailure;
use crate::tools::events::ToolEventStage;
use crate::tools::handlers::parse_arguments;
use crate::unified_exec::UnifiedExecContext;
use crate::unified_exec::generate_chunk_id;
use crate::unified_exec::output::CapturedStream;
use codex_exec_server::EmbeddedCommandRunner;
use codex_exec_server::EmbeddedExecutionProfile;
use codex_protocol::exec_output::ExecToolCallOutput;
use codex_protocol::exec_output::StreamOutput;
use codex_protocol::protocol::ExecCommandSource;
use codex_protocol::protocol::{EventMsg, ExecCommandOutputDeltaEvent, ExecOutputStream};
use codex_tools::JsonSchema;
use codex_tools::ToolSpec;
use std::collections::BTreeMap;
use std::num::NonZeroU64;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExecutionArgs {
    #[serde(rename = "type")]
    name: String,
    timeout_ms: Option<NonZeroU64>,
}

pub(super) fn spec(spec: ToolSpec, execution_profiles: &[EmbeddedExecutionProfile]) -> ToolSpec {
    let ToolSpec::Function(mut spec) = spec else {
        unreachable!("exec_command has a function schema");
    };
    spec.description = "Run a foreground command in the selected local workspace using the bundled shell. Defaults to the current project directory and returns output and an exit code. Interactive processes and OS executables are not supported.".into();
    let properties = spec.parameters.properties.get_or_insert_default();
    properties.retain(|name, _| {
        matches!(
            name.as_str(),
            "cmd" | "workdir" | "max_output_tokens" | "environment_id"
        )
    });
    if !execution_profiles.is_empty() {
        properties.insert(
            "execution".into(),
            JsonSchema::one_of(
                execution_profiles
                    .iter()
                    .map(|profile| {
                        let mut fields = BTreeMap::from([(
                            "type".into(),
                            JsonSchema::string_enum(
                                vec![profile.name.into()],
                                Some(profile.description.into()),
                            ),
                        )]);
                        if profile.supports_timeout {
                            fields.insert("timeout_ms".into(), JsonSchema::integer(Some(
                                "Positive command runtime limit in milliseconds. On expiry the worker is stopped.".into(),
                            )));
                        }
                        JsonSchema::object(fields, Some(vec!["type".into()]), Some(false.into()))
                    })
                    .collect(),
                Some("Omit to use the selected runner's default.".into()),
            ),
        );
    }
    ToolSpec::Function(spec)
}

pub(super) async fn run(
    runner: &dyn EmbeddedCommandRunner,
    arguments: &str,
    environment: &TurnEnvironment,
    context: &UnifiedExecContext,
    tracker: &SharedTurnDiffTracker,
) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
    let args: ExecCommandArgs = parse_arguments(arguments)?;
    if args.tty || args.shell.is_some() || args.login == Some(true) {
        return Err(FunctionCallError::RespondToModel(
            "此本机命令入口不启动独立 Shell，也不支持交互终端。".into(),
        ));
    }
    if args.timeout_ms.is_some() {
        return Err(FunctionCallError::RespondToModel(
            "本机命令的 timeout_ms 必须放在支持超时的 execution 中。".into(),
        ));
    }
    let (execution, timeout_ms) = match args.execution {
        None => (None, None),
        Some(execution) => {
            let profile = runner
                .execution_profiles()
                .iter()
                .find(|profile| profile.name == execution.name)
                .ok_or_else(|| {
                    FunctionCallError::RespondToModel(
                        "当前本机执行器不支持指定的 execution。".into(),
                    )
                })?;
            if execution.timeout_ms.is_some() && !profile.supports_timeout {
                return Err(FunctionCallError::RespondToModel(
                    "选定的 execution 不支持 timeout_ms。".into(),
                ));
            }
            (
                Some(execution.name),
                execution.timeout_ms.map(NonZeroU64::get),
            )
        }
    };
    if args.additional_permissions.is_some()
        || args
            .sandbox_permissions
            .is_some_and(|mode| mode.requires_escalated_permissions())
    {
        return Err(FunctionCallError::RespondToModel(
            "此本机命令入口不能申请额外系统权限。".into(),
        ));
    }
    let cwd = parse_arguments::<ExecCommandWorkdirArgs>(arguments)?.resolve_cwd(environment)?;
    if context.cancellation_token.is_cancelled() {
        return Ok(boxed_tool_output(AbortedToolOutput::exec_command(0.1)));
    }
    let started = std::time::Instant::now();
    let hook_command = args.cmd.clone();
    let fs = environment.environment().get_filesystem();
    let command = ["sh".into(), "-c".into(), args.cmd.clone()];
    let model = &context.step_context.settings.model_info;
    let event = ToolEventCtx::new(
        &context.session,
        &context.step_context.turn,
        model,
        &context.call_id,
        Some(tracker),
    );
    let emitter = ToolEmitter::unified_exec(
        &command,
        cwd.clone(),
        ExecCommandSource::UnifiedExecStartup,
        None,
        None,
    );
    crate::tools::lifecycle::notify_command_start(
        &context.session,
        &context.step_context.turn,
        &context.call_id,
        &command,
        &cwd,
        fs.as_ref(),
    )
    .await;
    emitter.begin(event).await;
    let (output, mut updates) = tokio::sync::mpsc::unbounded_channel();
    let execution = runner.run(
        args.cmd,
        cwd.clone(),
        execution,
        timeout_ms,
        context.cancellation_token.clone(),
        output,
    );
    tokio::pin!(execution);
    let mut pending = [Vec::new(), Vec::new()];
    let result = loop {
        tokio::select! {
            update = updates.recv(), if !updates.is_closed() || !updates.is_empty() => {
                if let Some((is_stderr, bytes)) = update {
                    emit_output(context, is_stderr, &mut pending[usize::from(is_stderr)], bytes, false).await;
                }
            }
            result = &mut execution => break result,
        }
    };
    while let Ok((is_stderr, bytes)) = updates.try_recv() {
        emit_output(
            context,
            is_stderr,
            &mut pending[usize::from(is_stderr)],
            bytes,
            false,
        )
        .await;
    }
    for (index, bytes) in pending.iter_mut().enumerate() {
        emit_output(context, index == 1, bytes, Vec::new(), true).await;
    }
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            let text = error.to_string();
            emitter
                .emit(
                    event,
                    ToolEventStage::Failure(ToolEventFailure::Message(text.clone())),
                )
                .await;
            return Err(FunctionCallError::RespondToModel(text));
        }
    };
    let duration = started.elapsed();
    let mut output = result.stdout.clone();
    if !output.is_empty() && !output.ends_with('\n') && !result.stderr.is_empty() {
        output.push('\n');
    }
    output.push_str(&result.stderr);
    if result.truncated {
        output.push_str("\n（输出已截断）");
    }
    if result.timed_out {
        output.push_str("\n（命令已超时并终止）");
    }
    emitter
        .emit(
            event,
            ToolEventStage::Success {
                output: ExecToolCallOutput {
                    exit_code: result.exit_code,
                    stdout: StreamOutput::new(result.stdout),
                    stderr: StreamOutput::new(result.stderr),
                    aggregated_output: StreamOutput::new(output.clone()),
                    duration,
                    timed_out: result.timed_out,
                },
                applied_patch_delta: None,
            },
        )
        .await;
    Ok(boxed_tool_output(ExecCommandToolOutput {
        event_call_id: context.call_id.clone(),
        chunk_id: generate_chunk_id(),
        wall_time: duration,
        raw_output: CapturedStream {
            text: output,
            omitted_bytes: 0,
        },
        truncation_policy: model.truncation_policy.into(),
        max_output_tokens: args.max_output_tokens,
        process_id: None,
        exit_code: Some(result.exit_code),
        original_token_count: None,
        hook_command: Some(hook_command),
        tool_cwd: Some(cwd),
    }))
}

async fn emit_output(
    context: &UnifiedExecContext,
    is_stderr: bool,
    pending: &mut Vec<u8>,
    bytes: Vec<u8>,
    done: bool,
) {
    // JSON-RPC 按块解码 UTF-8。只保留未收齐的尾部字符，不能把跨块的中文显示成乱码。
    pending.extend(bytes);
    let mut boundary = pending.len();
    if !done {
        let mut rest = pending.as_slice();
        while let Err(error) = std::str::from_utf8(rest) {
            let Some(length) = error.error_len() else {
                boundary = pending.len() - rest.len() + error.valid_up_to();
                break;
            };
            rest = &rest[error.valid_up_to() + length..];
        }
    }
    if boundary == 0 {
        return;
    }
    let chunk = pending.drain(..boundary).collect();
    let event = ExecCommandOutputDeltaEvent {
        call_id: context.call_id.clone(),
        stream: if is_stderr {
            ExecOutputStream::Stderr
        } else {
            ExecOutputStream::Stdout
        },
        chunk,
    };
    context
        .session
        .send_event(
            &context.step_context.turn,
            EventMsg::ExecCommandOutputDelta(event),
        )
        .await;
}
