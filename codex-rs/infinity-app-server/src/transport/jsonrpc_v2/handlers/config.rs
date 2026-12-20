use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::handlers::config_mapping::config_layer_metadata_to_api;
use crate::transport::jsonrpc_v2::handlers::config_mapping::config_layer_to_api;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_config::ConfigLayerEntry;
use codex_config::ConfigLayerSource;
use codex_config::ConfigLayerStack;
use codex_config::ConfigRequirementsToml;
use codex_config::HookEventsToml;
use codex_config::HookHandlerConfig;
use codex_config::LoaderOverrides;
use codex_config::ManagedHooksRequirementsToml;
use codex_config::MatcherGroup;
use codex_config::NoopThreadConfigLoader;
use codex_config::config_toml::ConfigToml;
use codex_config::loader::load_config_layers_state;
use codex_core::config::deserialize_config_toml_with_base;
use codex_core::config::edit::ConfigEdit;
use codex_core::config::edit::ConfigEditsBuilder;
use codex_core::config::validate_feature_requirements_for_config_toml;
use codex_core::path_utils;
use codex_core::path_utils::SymlinkWritePaths;
use codex_core::path_utils::resolve_symlink_write_paths;
use codex_core::path_utils::write_atomically;
use codex_utils_absolute_path::AbsolutePathBuf;
use serde_json::Value as JsonValue;
use std::borrow::Cow;
use std::path::Path;
use std::path::PathBuf;
use thiserror::Error;
use tokio::task;
use toml::Value as TomlValue;
use toml_edit::Item as TomlItem;

pub async fn handle_config_read(
    ctx: &JsonRpcContext,
    params: v2::ConfigReadParams,
) -> Result<v2::ConfigReadResponse, JSONRPCErrorError> {
    let layers = load_layers(ctx, params.cwd.as_deref())
        .await
        .map_err(map_error)?;
    let effective = layers.effective_config();
    let mut effective_config_toml: ConfigToml = effective
        .try_into()
        .map_err(|err| ConfigHandlerError::toml("invalid configuration", err))
        .map_err(map_error)?;
    layers
        .requirements_toml()
        .apply_exact_to_config(&mut effective_config_toml);
    effective_config_toml.allow_login_shell.get_or_insert(true);
    let json_value = serde_json::to_value(&effective_config_toml)
        .map_err(|err| ConfigHandlerError::json("failed to serialize configuration", err))
        .map_err(map_error)?;
    let config = serde_json::from_value(json_value)
        .map_err(|err| ConfigHandlerError::json("failed to deserialize configuration", err))
        .map_err(map_error)?;

    let mut origins = layers.origins();
    origins.retain(|path, _| {
        let segments = path.split('.').map(str::to_string).collect::<Vec<_>>();
        layers
            .requirements_toml()
            .exact_requirement_for_config_path(&segments)
            .is_none()
    });

    Ok(v2::ConfigReadResponse {
        config,
        origins: origins
            .into_iter()
            .map(|(path, metadata)| (path, config_layer_metadata_to_api(metadata)))
            .collect(),
        layers: params.include_layers.then(|| {
            layers
                .all_layers_high_to_low()
                .map(|layer| config_layer_to_api(layer.as_layer()))
                .collect()
        }),
    })
}

pub async fn handle_config_value_write(
    ctx: &JsonRpcContext,
    params: v2::ConfigValueWriteParams,
) -> Result<v2::ConfigWriteResponse, JSONRPCErrorError> {
    apply_config_edits(
        ctx,
        params.file_path,
        params.expected_version,
        vec![(params.key_path, params.value, params.merge_strategy)],
    )
    .await
    .map_err(map_error)
}

pub async fn handle_config_batch_write(
    ctx: &JsonRpcContext,
    params: v2::ConfigBatchWriteParams,
) -> Result<v2::ConfigWriteResponse, JSONRPCErrorError> {
    let edits = params
        .edits
        .into_iter()
        .map(|edit| (edit.key_path, edit.value, edit.merge_strategy))
        .collect();
    let response = apply_config_edits(ctx, params.file_path, params.expected_version, edits)
        .await
        .map_err(map_error)?;
    if params.reload_user_config {
        let thread_ids = ctx.thread_manager.list_thread_ids().await;
        for thread_id in thread_ids {
            let Ok(thread) = ctx.thread_manager.get_thread(thread_id).await else {
                continue;
            };
            let _ = thread
                .submit(codex_protocol::protocol::Op::ReloadUserConfig)
                .await;
        }
    }
    Ok(response)
}

pub async fn handle_config_requirements_read(
    ctx: &JsonRpcContext,
    _params: Option<()>,
) -> Result<v2::ConfigRequirementsReadResponse, JSONRPCErrorError> {
    let layers = load_layers(ctx, /*cwd*/ None).await.map_err(map_error)?;
    let requirements = layers.requirements_toml().clone();
    let allowed_login_methods = ctx.auth_manager.allowed_login_methods();
    let unrestricted_login = allowed_login_methods
        == [
            codex_protocol::config_types::ForcedLoginMethod::Api,
            codex_protocol::config_types::ForcedLoginMethod::Chatgpt,
        ];
    Ok(v2::ConfigRequirementsReadResponse {
        supports_independent_speed_modes: Some(true),
        requirements: (!requirements.is_empty() || !unrestricted_login)
            .then(|| map_requirements_toml_to_api(requirements, allowed_login_methods)),
    })
}

async fn load_layers(
    ctx: &JsonRpcContext,
    cwd: Option<&str>,
) -> Result<ConfigLayerStack, ConfigHandlerError> {
    let cwd = cwd
        .map(|cwd| {
            AbsolutePathBuf::try_from(PathBuf::from(cwd)).map_err(|err| {
                ConfigHandlerError::io("failed to resolve config cwd to an absolute path", err)
            })
        })
        .transpose()?;
    load_config_layers_state(
        codex_exec_server::LOCAL_FS.as_ref(),
        &ctx.codex_home,
        cwd,
        &[],
        LoaderOverrides::default(),
        &NoopThreadConfigLoader,
    )
    .await
    .map_err(|err| ConfigHandlerError::io("failed to read configuration layers", err))
}

async fn apply_config_edits(
    ctx: &JsonRpcContext,
    file_path: Option<String>,
    expected_version: Option<String>,
    edits: Vec<(String, JsonValue, v2::MergeStrategy)>,
) -> Result<v2::ConfigWriteResponse, ConfigHandlerError> {
    let allowed_path =
        AbsolutePathBuf::resolve_path_against_base(codex_config::CONFIG_TOML_FILE, &ctx.codex_home);
    let provided_path = match file_path {
        Some(path) => AbsolutePathBuf::from_absolute_path(PathBuf::from(path))
            .map_err(|err| ConfigHandlerError::io("failed to resolve user config path", err))?,
        None => allowed_path.clone(),
    };

    if !paths_match(&allowed_path, &provided_path) {
        return Err(ConfigHandlerError::write(
            v2::ConfigWriteErrorCode::ConfigLayerReadonly,
            "Only writes to the user config are allowed",
        ));
    }

    let layers = load_layers(ctx, /*cwd*/ None).await?;
    let user_layer = match user_layer_for_path(&layers, &allowed_path) {
        Some(layer) => Cow::Borrowed(layer),
        None => Cow::Owned(create_empty_user_layer(&allowed_path).await?),
    };

    if let Some(expected) = expected_version.as_deref()
        && expected != user_layer.version
    {
        return Err(ConfigHandlerError::write(
            v2::ConfigWriteErrorCode::ConfigVersionConflict,
            "Configuration was modified since last read. Fetch latest version and retry.",
        ));
    }

    let mut user_config = user_layer.config.clone();
    let mut parsed_segments = Vec::new();
    let mut config_edits = Vec::new();

    for (key_path, value, strategy) in edits {
        let segments = parse_key_path(&key_path).map_err(|message| {
            ConfigHandlerError::write(v2::ConfigWriteErrorCode::ConfigValidationError, message)
        })?;
        let original_value = value_at_path(&user_config, &segments).cloned();
        let parsed_value = parse_value(value).map_err(|message| {
            ConfigHandlerError::write(v2::ConfigWriteErrorCode::ConfigValidationError, message)
        })?;

        apply_merge(&mut user_config, &segments, parsed_value.as_ref(), strategy).map_err(
            |err| match err {
                MergeError::PathNotFound => ConfigHandlerError::write(
                    v2::ConfigWriteErrorCode::ConfigPathNotFound,
                    "Path not found",
                ),
                MergeError::Validation(message) => ConfigHandlerError::write(
                    v2::ConfigWriteErrorCode::ConfigValidationError,
                    message,
                ),
            },
        )?;

        let updated_value = value_at_path(&user_config, &segments).cloned();
        if original_value != updated_value {
            let edit = match updated_value {
                Some(value) => ConfigEdit::SetPath {
                    segments: segments.clone(),
                    value: toml_value_to_item(&value).map_err(|err| {
                        ConfigHandlerError::anyhow("failed to build config edits", err)
                    })?,
                },
                None => ConfigEdit::ClearPath {
                    segments: segments.clone(),
                },
            };
            config_edits.push(edit);
        }
        parsed_segments.push(segments);
    }

    validate_config(&user_config).map_err(|err| {
        ConfigHandlerError::write(
            v2::ConfigWriteErrorCode::ConfigValidationError,
            format!("Invalid configuration: {err}"),
        )
    })?;
    let user_config_toml = deserialize_config_toml_with_base(user_config.clone(), &ctx.codex_home)
        .map_err(|err| {
            ConfigHandlerError::write(
                v2::ConfigWriteErrorCode::ConfigValidationError,
                format!("Invalid configuration: {err}"),
            )
        })?;
    validate_feature_requirements_for_config_toml(
        &user_config_toml,
        layers.requirements().feature_requirements.as_ref(),
    )
    .map_err(|err| {
        ConfigHandlerError::write(
            v2::ConfigWriteErrorCode::ConfigValidationError,
            format!("Invalid configuration: {err}"),
        )
    })?;
    let updated_layers = layers
        .with_user_config(&provided_path, user_config.clone())
        .map_err(|err| ConfigHandlerError::io("failed to update user config layer", err))?;
    let effective = updated_layers.effective_config();
    validate_config(&effective).map_err(|err| {
        ConfigHandlerError::write(
            v2::ConfigWriteErrorCode::ConfigValidationError,
            format!("Invalid configuration: {err}"),
        )
    })?;

    if !config_edits.is_empty() {
        ConfigEditsBuilder::new(&ctx.codex_home)
            .with_edits(config_edits)
            .apply()
            .await
            .map_err(|err| ConfigHandlerError::anyhow("failed to persist config.toml", err))?;
    }

    let overridden = first_overridden_edit(&updated_layers, &effective, &parsed_segments);
    let status = overridden
        .as_ref()
        .map(|_| v2::WriteStatus::OkOverridden)
        .unwrap_or(v2::WriteStatus::Ok);

    Ok(v2::ConfigWriteResponse {
        status,
        version: user_layer_for_path(&updated_layers, &provided_path)
            .ok_or_else(|| {
                ConfigHandlerError::write(
                    v2::ConfigWriteErrorCode::UserLayerNotFound,
                    "user layer not found in updated layers",
                )
            })?
            .version
            .clone(),
        file_path: provided_path,
        overridden_metadata: overridden,
    })
}

fn map_requirements_toml_to_api(
    requirements: ConfigRequirementsToml,
    allowed_login_methods: Vec<codex_protocol::config_types::ForcedLoginMethod>,
) -> v2::ConfigRequirements {
    v2::ConfigRequirements {
        model_provider: requirements.model_provider,
        model_providers: requirements.model_providers.map(|providers| {
            providers
                .into_iter()
                .map(|(id, provider)| (id, serde_json::json!(provider)))
                .collect()
        }),
        allowed_login_methods: Some(allowed_login_methods),
        application: requirements
            .application
            .map(|application| v2::ApplicationRequirements {
                storage: application
                    .storage
                    .map(|storage| v2::ApplicationStorageRequirements {
                        default_project_parent: storage.default_project_parent.map(Into::into),
                        projectless_workspace_root: storage
                            .projectless_workspace_root
                            .map(Into::into),
                    }),
                network: application
                    .network
                    .map(|network| v2::ApplicationNetworkRequirements {
                        enabled: network.enabled,
                        domains: network
                            .domains
                            .into_iter()
                            .map(|(domain, permission)| {
                                (domain, map_network_domain_permission_to_api(permission))
                            })
                            .collect(),
                    }),
            }),
        cli_auth_credentials_store: requirements.cli_auth_credentials_store.map(
            |mode| match mode {
                codex_config::types::AuthCredentialsStoreMode::File => {
                    v2::CliAuthCredentialsStoreMode::File
                }
                codex_config::types::AuthCredentialsStoreMode::Keyring => {
                    v2::CliAuthCredentialsStoreMode::Keyring
                }
                codex_config::types::AuthCredentialsStoreMode::Auto => {
                    v2::CliAuthCredentialsStoreMode::Auto
                }
                codex_config::types::AuthCredentialsStoreMode::Ephemeral => {
                    v2::CliAuthCredentialsStoreMode::Ephemeral
                }
            },
        ),
        chatgpt_base_url: requirements.chatgpt_base_url,
        additional_developer_instructions: requirements.additional_developer_instructions,
        allowed_approval_policies: requirements
            .allowed_approval_policies
            .map(|policies| policies.into_iter().map(v2::AskForApproval::from).collect()),
        allowed_approvals_reviewers: requirements.allowed_approvals_reviewers.map(|reviewers| {
            reviewers
                .into_iter()
                .map(v2::ApprovalsReviewer::from)
                .collect()
        }),
        allowed_sandbox_modes: requirements.allowed_sandbox_modes.map(|modes| {
            modes
                .into_iter()
                .filter_map(map_sandbox_mode_requirement_to_api)
                .collect()
        }),
        allowed_windows_sandbox_implementations: requirements.windows.and_then(|windows| {
            windows
                .allowed_sandbox_implementations
                .map(|implementations| {
                    implementations
                        .into_iter()
                        .map(|implementation| match implementation {
                            codex_config::WindowsSandboxImplementationToml::Elevated => {
                                v2::WindowsSandboxImplementation::Elevated
                            }
                            codex_config::WindowsSandboxImplementationToml::Unelevated => {
                                v2::WindowsSandboxImplementation::Unelevated
                            }
                        })
                        .collect()
                })
        }),
        allowed_permission_profiles: requirements.allowed_permission_profiles,
        default_permissions: requirements.default_permissions,
        allowed_web_search_modes: requirements.allowed_web_search_modes.map(|modes| {
            let mut normalized = modes
                .into_iter()
                .map(Into::into)
                .collect::<Vec<codex_protocol::config_types::WebSearchMode>>();
            if !normalized.contains(&codex_protocol::config_types::WebSearchMode::Disabled) {
                normalized.push(codex_protocol::config_types::WebSearchMode::Disabled);
            }
            normalized
        }),
        allow_managed_hooks_only: requirements.allow_managed_hooks_only,
        allow_browser_and_computer_use: requirements.allow_browser_and_computer_use,
        allow_appshots: requirements.allow_appshots,
        allow_remote_control: requirements.allow_remote_control,
        computer_use: requirements
            .computer_use
            .map(map_computer_use_requirements_to_api),
        browser_use: requirements
            .browser_use
            .map(map_browser_use_requirements_to_api),
        in_app_browser: requirements.in_app_browser.map(|in_app_browser| {
            v2::InAppBrowserRequirements {
                allow_external_browser_settings_import: in_app_browser
                    .allow_external_browser_settings_import,
            }
        }),
        feature_requirements: requirements
            .feature_requirements
            .map(|requirements| requirements.entries),
        hooks: requirements
            .hooks
            .map(map_hooks_requirements_to_api)
            .map(Box::new),
        otel: requirements
            .otel
            .map(|otel| super::config_otel::map_otel_requirements_to_api(*otel)),
        enforce_residency: requirements
            .enforce_residency
            .map(map_residency_requirement_to_api),
        network: requirements.network.map(map_network_requirements_to_api),
        auto_review: requirements
            .auto_review
            .map(|auto_review| v2::AutoReviewRequirements {
                required_on_models: auto_review.required_on_models,
                ignore_rules: auto_review.ignore_rules,
            }),
        models: requirements.models.map(|models| v2::ModelsRequirements {
            new_thread: models
                .new_thread
                .map(|new_thread| v2::NewThreadModelDefaults {
                    model: new_thread.model,
                    model_reasoning_effort: new_thread.model_reasoning_effort,
                    service_tier: new_thread.service_tier,
                }),
        }),
        sqlite_home: requirements.sqlite_home.map(Into::into),
        log_dir: requirements.log_dir.map(Into::into),
        model_catalog_json: requirements.model_catalog_json.map(Into::into),
        check_for_update_on_startup: requirements.check_for_update_on_startup,
        allow_login_shell: requirements.allow_login_shell,
        feedback: requirements
            .feedback
            .map(|feedback| v2::FeedbackRequirements {
                enabled: feedback.enabled,
            }),
    }
}

fn map_computer_use_requirements_to_api(
    computer_use: codex_config::ComputerUseRequirementsToml,
) -> v2::ComputerUseRequirements {
    v2::ComputerUseRequirements {
        allow_locked_computer_use: computer_use.allow_locked_computer_use,
        allow_persistent_approval: computer_use.allow_persistent_approval,
        default_app_access: computer_use
            .default_app_access
            .map(map_allow_deny_requirement_to_api),
        macos: computer_use
            .macos
            .map(|macos| v2::ComputerUseMacosRequirements {
                bundle_ids: macos.bundle_ids.map(|bundle_ids| {
                    bundle_ids
                        .into_iter()
                        .map(|(bundle_id, requirement)| {
                            (bundle_id, map_allow_deny_requirement_to_api(requirement))
                        })
                        .collect()
                }),
            }),
        windows: computer_use
            .windows
            .map(|windows| v2::ComputerUseWindowsRequirements {
                aumids: windows.aumids.map(|aumids| {
                    aumids
                        .into_iter()
                        .map(|(aumid, requirement)| {
                            (aumid, map_allow_deny_requirement_to_api(requirement))
                        })
                        .collect()
                }),
                exes: windows.exes.map(|exes| {
                    exes.into_iter()
                        .map(|exe| v2::ComputerUseWindowsExeRequirement {
                            publisher_name: exe.publisher_name,
                            product_name: exe.product_name,
                            binary_name: exe.binary_name,
                            access: map_allow_deny_requirement_to_api(exe.access),
                        })
                        .collect()
                }),
            }),
    }
}

fn map_browser_use_requirements_to_api(
    browser_use: codex_config::BrowserUseRequirementsToml,
) -> v2::BrowserUseRequirements {
    v2::BrowserUseRequirements {
        extension: browser_use
            .extension
            .map(|extension| v2::BrowserUseExtensionRequirements {
                request_headers: extension.request_headers.map(|headers| {
                    headers
                        .into_iter()
                        .map(|header| v2::RequestHeader {
                            name: header.name,
                            value: header.value,
                        })
                        .collect()
                }),
            }),
        allow_webmcp: browser_use.allow_webmcp,
        allow_history_access: browser_use.allow_history_access,
        disable_auto_review: browser_use.disable_auto_review,
        allow_global_persistent_approval: browser_use.allow_global_persistent_approval,
        default_origin_policy: browser_use
            .default_origin_policy
            .map(map_browser_use_origin_policy_to_api),
        origins: browser_use.origins.map(|origins| {
            origins
                .into_iter()
                .map(|(pattern, policy)| (pattern, map_browser_use_origin_policy_to_api(policy)))
                .collect()
        }),
    }
}

fn map_browser_use_origin_policy_to_api(
    policy: codex_config::BrowserUseOriginPolicyToml,
) -> v2::BrowserUseOriginPolicy {
    v2::BrowserUseOriginPolicy {
        access: policy.access.map(map_allow_deny_requirement_to_api),
        downloads: policy.downloads.map(map_allow_deny_requirement_to_api),
        uploads: policy.uploads.map(map_allow_deny_requirement_to_api),
        full_cdp_access: policy
            .full_cdp_access
            .map(map_allow_deny_requirement_to_api),
        auto_review: policy.auto_review.map(map_allow_deny_requirement_to_api),
        persistent_approval: policy.persistent_approval,
        access_approval_lifetime: policy
            .access_approval_lifetime
            .map(map_browser_use_access_approval_lifetime_to_api),
    }
}

fn map_allow_deny_requirement_to_api(
    requirement: codex_config::AllowDenyRequirementToml,
) -> v2::AllowDenyRequirement {
    match requirement {
        codex_config::AllowDenyRequirementToml::Allow => v2::AllowDenyRequirement::Allow,
        codex_config::AllowDenyRequirementToml::Deny => v2::AllowDenyRequirement::Deny,
    }
}

fn map_browser_use_access_approval_lifetime_to_api(
    lifetime: codex_config::BrowserUseAccessApprovalLifetimeToml,
) -> v2::BrowserUseAccessApprovalLifetime {
    match lifetime {
        codex_config::BrowserUseAccessApprovalLifetimeToml::Turn => {
            v2::BrowserUseAccessApprovalLifetime::Turn
        }
        codex_config::BrowserUseAccessApprovalLifetimeToml::Thread => {
            v2::BrowserUseAccessApprovalLifetime::Thread
        }
    }
}

fn map_hooks_requirements_to_api(
    hooks: ManagedHooksRequirementsToml,
) -> v2::ManagedHooksRequirements {
    let ManagedHooksRequirementsToml {
        managed_dir,
        windows_managed_dir,
        hooks,
    } = hooks;
    let HookEventsToml {
        pre_model_request,
        post_model_request,
        pre_tool_use,
        permission_request,
        post_tool_use,
        pre_compact,
        post_compact,
        session_start,
        session_end,
        user_prompt_submit,
        subagent_start,
        subagent_stop,
        stop,
        interrupt,
    } = *hooks;

    v2::ManagedHooksRequirements {
        managed_dir,
        windows_managed_dir,
        pre_model_request: map_hook_matcher_groups_to_api(pre_model_request),
        post_model_request: map_hook_matcher_groups_to_api(post_model_request),
        pre_tool_use: map_hook_matcher_groups_to_api(pre_tool_use),
        permission_request: map_hook_matcher_groups_to_api(permission_request),
        post_tool_use: map_hook_matcher_groups_to_api(post_tool_use),
        pre_compact: map_hook_matcher_groups_to_api(pre_compact),
        post_compact: map_hook_matcher_groups_to_api(post_compact),
        session_start: map_hook_matcher_groups_to_api(session_start),
        session_end: map_hook_matcher_groups_to_api(session_end),
        user_prompt_submit: map_hook_matcher_groups_to_api(user_prompt_submit),
        subagent_start: map_hook_matcher_groups_to_api(subagent_start),
        subagent_stop: map_hook_matcher_groups_to_api(subagent_stop),
        stop: map_hook_matcher_groups_to_api(stop),
        interrupt: map_hook_matcher_groups_to_api(interrupt),
    }
}

fn map_hook_matcher_groups_to_api(
    groups: Vec<MatcherGroup>,
) -> Vec<v2::ConfiguredHookMatcherGroup> {
    groups
        .into_iter()
        .map(map_hook_matcher_group_to_api)
        .collect()
}

fn map_hook_matcher_group_to_api(group: MatcherGroup) -> v2::ConfiguredHookMatcherGroup {
    v2::ConfiguredHookMatcherGroup {
        matcher: group.matcher,
        hooks: group
            .hooks
            .into_iter()
            .map(map_hook_handler_to_api)
            .collect(),
    }
}

fn map_hook_handler_to_api(handler: HookHandlerConfig) -> v2::ConfiguredHookHandler {
    match handler {
        HookHandlerConfig::Command {
            command,
            command_windows,
            timeout_sec,
            r#async,
            status_message,
            additional_context_limit,
        } => v2::ConfiguredHookHandler::Command {
            command,
            command_windows,
            timeout_sec,
            r#async,
            status_message,
            additional_context_limit,
        },
        HookHandlerConfig::McpTool {
            server,
            tool,
            input,
            timeout_sec,
            status_message,
        } => v2::ConfiguredHookHandler::McpTool {
            server,
            tool,
            input,
            timeout_sec,
            status_message,
        },
        HookHandlerConfig::Prompt {} => v2::ConfiguredHookHandler::Prompt {},
        HookHandlerConfig::Agent {} => v2::ConfiguredHookHandler::Agent {},
    }
}

fn map_sandbox_mode_requirement_to_api(
    mode: codex_config::SandboxModeRequirement,
) -> Option<v2::SandboxMode> {
    match mode {
        codex_config::SandboxModeRequirement::ReadOnly => Some(v2::SandboxMode::ReadOnly),
        codex_config::SandboxModeRequirement::WorkspaceWrite => {
            Some(v2::SandboxMode::WorkspaceWrite)
        }
        codex_config::SandboxModeRequirement::DangerFullAccess => {
            Some(v2::SandboxMode::DangerFullAccess)
        }
        codex_config::SandboxModeRequirement::ExternalSandbox => None,
    }
}

fn map_residency_requirement_to_api(
    residency: codex_config::ResidencyRequirement,
) -> v2::ResidencyRequirement {
    match residency {
        codex_config::ResidencyRequirement::Us => v2::ResidencyRequirement::Us,
    }
}

fn map_network_requirements_to_api(
    network: codex_config::NetworkRequirementsToml,
) -> v2::NetworkRequirements {
    let allowed_domains = network
        .domains
        .as_ref()
        .and_then(codex_config::NetworkDomainPermissionsToml::allowed_domains);
    let denied_domains = network
        .domains
        .as_ref()
        .and_then(codex_config::NetworkDomainPermissionsToml::denied_domains);
    let allow_unix_sockets = network
        .unix_sockets
        .as_ref()
        .map(codex_config::NetworkUnixSocketPermissionsToml::allow_unix_sockets)
        .filter(|entries| !entries.is_empty());

    v2::NetworkRequirements {
        enabled: network.enabled,
        http_port: network.http_port,
        socks_port: network.socks_port,
        allow_upstream_proxy: network.allow_upstream_proxy,
        dangerously_allow_non_loopback_proxy: network.dangerously_allow_non_loopback_proxy,
        dangerously_allow_all_unix_sockets: network.dangerously_allow_all_unix_sockets,
        domains: network.domains.map(|domains| {
            domains
                .entries
                .into_iter()
                .map(|(pattern, permission)| {
                    (pattern, map_network_domain_permission_to_api(permission))
                })
                .collect()
        }),
        managed_allowed_domains_only: network.managed_allowed_domains_only,
        allowed_domains,
        denied_domains,
        review_domains: network.review_domains,
        unix_sockets: network.unix_sockets.map(|unix_sockets| {
            unix_sockets
                .entries
                .into_iter()
                .map(|(path, permission)| {
                    (path, map_network_unix_socket_permission_to_api(permission))
                })
                .collect()
        }),
        allow_unix_sockets,
        allow_local_binding: network.allow_local_binding,
    }
}

fn map_network_domain_permission_to_api(
    permission: codex_config::NetworkDomainPermissionToml,
) -> v2::NetworkDomainPermission {
    match permission {
        codex_config::NetworkDomainPermissionToml::Allow => v2::NetworkDomainPermission::Allow,
        codex_config::NetworkDomainPermissionToml::Deny => v2::NetworkDomainPermission::Deny,
    }
}

fn map_network_unix_socket_permission_to_api(
    permission: codex_config::NetworkUnixSocketPermissionToml,
) -> v2::NetworkUnixSocketPermission {
    match permission {
        codex_config::NetworkUnixSocketPermissionToml::Allow => {
            v2::NetworkUnixSocketPermission::Allow
        }
        codex_config::NetworkUnixSocketPermissionToml::Deny => {
            v2::NetworkUnixSocketPermission::Deny
        }
    }
}

fn user_layer_for_path<'a>(
    layers: &'a ConfigLayerStack,
    config_toml: &AbsolutePathBuf,
) -> Option<&'a ConfigLayerEntry> {
    layers.layers_low_to_high().find(|layer| {
        matches!(
            &layer.name,
            ConfigLayerSource::User { file, .. } if paths_match(file, config_toml)
        )
    })
}

async fn create_empty_user_layer(
    config_toml: &AbsolutePathBuf,
) -> Result<ConfigLayerEntry, ConfigHandlerError> {
    let SymlinkWritePaths {
        read_path,
        write_path,
    } = resolve_symlink_write_paths(config_toml.as_path())
        .map_err(|err| ConfigHandlerError::io("failed to resolve user config path", err))?;
    let toml_value = match read_path {
        Some(path) => match tokio::fs::read_to_string(&path).await {
            Ok(contents) => toml::from_str(&contents).map_err(|err| {
                ConfigHandlerError::toml("failed to parse existing user config.toml", err)
            })?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                write_empty_user_config(write_path.clone()).await?;
                TomlValue::Table(toml::map::Map::new())
            }
            Err(err) => {
                return Err(ConfigHandlerError::io(
                    "failed to read user config.toml",
                    err,
                ));
            }
        },
        None => {
            write_empty_user_config(write_path).await?;
            TomlValue::Table(toml::map::Map::new())
        }
    };
    Ok(ConfigLayerEntry::new(
        ConfigLayerSource::User {
            file: config_toml.clone(),
            profile: None,
        },
        toml_value,
    ))
}

async fn write_empty_user_config(write_path: PathBuf) -> Result<(), ConfigHandlerError> {
    task::spawn_blocking(move || write_atomically(&write_path, ""))
        .await
        .map_err(|err| ConfigHandlerError::anyhow("config persistence task panicked", err.into()))?
        .map_err(|err| ConfigHandlerError::io("failed to create empty user config.toml", err))
}

fn parse_value(value: JsonValue) -> Result<Option<TomlValue>, String> {
    if value.is_null() {
        return Ok(None);
    }

    serde_json::from_value::<TomlValue>(value)
        .map(Some)
        .map_err(|err| format!("invalid value: {err}"))
}

fn parse_key_path(path: &str) -> Result<Vec<String>, String> {
    if path.trim().is_empty() {
        return Err("keyPath must not be empty".to_string());
    }
    Ok(path.split('.').map(ToString::to_string).collect())
}

#[derive(Debug)]
enum MergeError {
    PathNotFound,
    Validation(String),
}

fn apply_merge(
    root: &mut TomlValue,
    segments: &[String],
    value: Option<&TomlValue>,
    strategy: v2::MergeStrategy,
) -> Result<bool, MergeError> {
    let Some(value) = value else {
        return clear_path(root, segments);
    };
    let Some((last, parents)) = segments.split_last() else {
        return Err(MergeError::Validation(
            "keyPath must not be empty".to_string(),
        ));
    };

    let mut current = root;
    for segment in parents {
        match current {
            TomlValue::Table(table) => {
                current = table
                    .entry(segment.clone())
                    .or_insert_with(|| TomlValue::Table(toml::map::Map::new()));
            }
            _ => {
                *current = TomlValue::Table(toml::map::Map::new());
                if let TomlValue::Table(table) = current {
                    current = table
                        .entry(segment.clone())
                        .or_insert_with(|| TomlValue::Table(toml::map::Map::new()));
                }
            }
        }
    }

    let table = current.as_table_mut().ok_or_else(|| {
        MergeError::Validation("cannot set value on non-table parent".to_string())
    })?;

    if matches!(strategy, v2::MergeStrategy::Upsert)
        && let Some(existing) = table.get_mut(last)
        && matches!(existing, TomlValue::Table(_))
        && matches!(value, TomlValue::Table(_))
    {
        codex_config::merge_toml_values(existing, value);
        return Ok(true);
    }

    let changed = table
        .get(last)
        .map(|existing| Some(existing) != Some(value))
        .unwrap_or(true);
    table.insert(last.clone(), value.clone());
    Ok(changed)
}

fn clear_path(root: &mut TomlValue, segments: &[String]) -> Result<bool, MergeError> {
    let Some((last, parents)) = segments.split_last() else {
        return Err(MergeError::Validation(
            "keyPath must not be empty".to_string(),
        ));
    };

    let mut current = root;
    for segment in parents {
        match current {
            TomlValue::Table(table) => {
                current = table.get_mut(segment).ok_or(MergeError::PathNotFound)?;
            }
            _ => return Err(MergeError::PathNotFound),
        }
    }

    let Some(parent) = current.as_table_mut() else {
        return Err(MergeError::PathNotFound);
    };

    Ok(parent.remove(last).is_some())
}

fn toml_value_to_item(value: &TomlValue) -> anyhow::Result<TomlItem> {
    match value {
        TomlValue::Table(table) => {
            let mut table_item = toml_edit::Table::new();
            table_item.set_implicit(false);
            for (key, val) in table {
                table_item.insert(key, toml_value_to_item(val)?);
            }
            Ok(TomlItem::Table(table_item))
        }
        other => Ok(TomlItem::Value(toml_value_to_value(other)?)),
    }
}

fn toml_value_to_value(value: &TomlValue) -> anyhow::Result<toml_edit::Value> {
    match value {
        TomlValue::String(val) => Ok(toml_edit::Value::from(val.clone())),
        TomlValue::Integer(val) => Ok(toml_edit::Value::from(*val)),
        TomlValue::Float(val) => Ok(toml_edit::Value::from(*val)),
        TomlValue::Boolean(val) => Ok(toml_edit::Value::from(*val)),
        TomlValue::Datetime(val) => Ok(toml_edit::Value::from(*val)),
        TomlValue::Array(items) => {
            let mut array = toml_edit::Array::new();
            for item in items {
                array.push(toml_value_to_value(item)?);
            }
            Ok(toml_edit::Value::Array(array))
        }
        TomlValue::Table(table) => {
            let mut inline = toml_edit::InlineTable::new();
            for (key, val) in table {
                inline.insert(key, toml_value_to_value(val)?);
            }
            Ok(toml_edit::Value::InlineTable(inline))
        }
    }
}

fn validate_config(value: &TomlValue) -> Result<(), toml::de::Error> {
    let _: ConfigToml = value.clone().try_into()?;
    Ok(())
}

fn paths_match(expected: impl AsRef<Path>, provided: impl AsRef<Path>) -> bool {
    path_utils::paths_match_after_normalization(expected, provided)
}

fn value_at_path<'a>(root: &'a TomlValue, segments: &[String]) -> Option<&'a TomlValue> {
    let mut current = root;
    for segment in segments {
        match current {
            TomlValue::Table(table) => {
                current = table.get(segment)?;
            }
            TomlValue::Array(items) => {
                let idx = segment.parse::<i64>().ok()?;
                let idx = usize::try_from(idx).ok()?;
                current = items.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn override_message(layer: &ConfigLayerSource) -> String {
    match layer {
        ConfigLayerSource::PackagedDefaults { file } => {
            format!("Overridden by packaged defaults: {}", file.display())
        }
        ConfigLayerSource::Mdm { domain, key: _ } => {
            format!("Overridden by managed policy (MDM): {domain}")
        }
        ConfigLayerSource::System { file } => {
            format!("Overridden by managed config (system): {}", file.display())
        }
        ConfigLayerSource::EnterpriseManaged { id: _, name } => {
            format!("Overridden by enterprise-managed config: {name}")
        }
        ConfigLayerSource::Project { dot_codex_folder } => format!(
            "Overridden by project config: {}/{CONFIG_TOML_FILE}",
            dot_codex_folder.display(),
            CONFIG_TOML_FILE = codex_config::CONFIG_TOML_FILE,
        ),
        ConfigLayerSource::SessionFlags => "Overridden by session flags".to_string(),
        ConfigLayerSource::User { file, profile: _ } => {
            format!("Overridden by user config: {}", file.display())
        }
        ConfigLayerSource::LegacyManagedConfigTomlFromFile { file } => {
            format!(
                "Overridden by legacy managed_config.toml: {}",
                file.display()
            )
        }
        ConfigLayerSource::LegacyManagedConfigTomlFromMdm => {
            "Overridden by legacy managed configuration from MDM".to_string()
        }
    }
}

fn first_overridden_edit(
    layers: &ConfigLayerStack,
    effective: &TomlValue,
    edits: &[Vec<String>],
) -> Option<v2::OverriddenMetadata> {
    for segments in edits {
        if let Some(meta) = compute_override_metadata(layers, effective, segments) {
            return Some(meta);
        }
    }
    None
}

fn compute_override_metadata(
    layers: &ConfigLayerStack,
    effective: &TomlValue,
    segments: &[String],
) -> Option<v2::OverriddenMetadata> {
    let user_config = layers.effective_user_config()?;
    let user_value = value_at_path(&user_config, segments);
    let effective_value = value_at_path(effective, segments);

    if user_value.is_some() && user_value == effective_value {
        return None;
    }
    if user_value.is_none() && effective_value.is_none() {
        return None;
    }

    let overriding_layer = find_effective_layer(layers, segments)?;
    let message = override_message(&overriding_layer.name);

    Some(v2::OverriddenMetadata {
        message,
        overriding_layer: config_layer_metadata_to_api(overriding_layer),
        effective_value: effective_value
            .and_then(|value| serde_json::to_value(value).ok())
            .unwrap_or(JsonValue::Null),
    })
}

fn find_effective_layer(
    layers: &ConfigLayerStack,
    segments: &[String],
) -> Option<codex_config::ConfigLayerMetadata> {
    for layer in layers.layers_high_to_low() {
        if let Some(meta) = value_at_path(&layer.config, segments).map(|_| layer.metadata()) {
            return Some(meta);
        }
    }
    None
}

fn map_error(err: ConfigHandlerError) -> JSONRPCErrorError {
    if let Some(code) = err.write_error_code() {
        return JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: err.to_string(),
            data: Some(serde_json::json!({
                "config_write_error_code": code,
            })),
        };
    }

    JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: err.to_string(),
        data: None,
    }
}

#[derive(Debug, Error)]
enum ConfigHandlerError {
    #[error("{message}")]
    Write {
        code: v2::ConfigWriteErrorCode,
        message: String,
    },

    #[error("{context}: {source}")]
    Io {
        context: &'static str,
        #[source]
        source: std::io::Error,
    },

    #[error("{context}: {source}")]
    Json {
        context: &'static str,
        #[source]
        source: serde_json::Error,
    },

    #[error("{context}: {source}")]
    Toml {
        context: &'static str,
        #[source]
        source: toml::de::Error,
    },

    #[error("{context}: {source}")]
    Anyhow {
        context: &'static str,
        #[source]
        source: anyhow::Error,
    },
}

impl ConfigHandlerError {
    fn write(code: v2::ConfigWriteErrorCode, message: impl Into<String>) -> Self {
        Self::Write {
            code,
            message: message.into(),
        }
    }

    fn io(context: &'static str, source: std::io::Error) -> Self {
        Self::Io { context, source }
    }

    fn json(context: &'static str, source: serde_json::Error) -> Self {
        Self::Json { context, source }
    }

    fn toml(context: &'static str, source: toml::de::Error) -> Self {
        Self::Toml { context, source }
    }

    fn anyhow(context: &'static str, source: anyhow::Error) -> Self {
        Self::Anyhow { context, source }
    }

    fn write_error_code(&self) -> Option<v2::ConfigWriteErrorCode> {
        match self {
            Self::Write { code, .. } => Some(code.clone()),
            _ => None,
        }
    }
}
