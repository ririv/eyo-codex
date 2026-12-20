use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::McpServerOauthLoginCompletedNotification;
use codex_app_server_protocol::ServerNotification;
use codex_config::LoaderOverrides;
use codex_config::NoopThreadConfigLoader;
use codex_config::loader::load_config_layers_state;
use codex_core::config::ConfigBuilder;
use codex_mcp::McpRuntimeContext;
use codex_mcp::McpServerSource;
use codex_mcp::McpSnapshotDetail;
use codex_mcp::collect_mcp_server_status_snapshot_with_detail;
use codex_mcp::discover_supported_scopes;
use codex_mcp::effective_mcp_servers;
use codex_mcp::resolve_oauth_scopes;
use codex_models_manager::manager::RefreshStrategy;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::ReasoningEffortPreset;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::SkillDependencies as CoreSkillDependencies;
use codex_protocol::protocol::SkillInterface as CoreSkillInterface;
use codex_protocol::protocol::SkillMetadata as CoreSkillMetadata;
use codex_protocol::protocol::SkillToolDependency as CoreSkillToolDependency;
use codex_rmcp_client::McpOAuthClientRegistration;
use codex_rmcp_client::StreamableHttpRedirectMode;
use codex_rmcp_client::perform_oauth_login_return_url;
use codex_utils_absolute_path::AbsolutePathBuf;
use std::path::PathBuf;
use std::sync::Arc;

pub async fn handle_model_list(
    ctx: &JsonRpcContext,
    params: v2::ModelListParams,
) -> Result<v2::ModelListResponse, JSONRPCErrorError> {
    let models = ctx
        .thread_manager
        .list_models(
            RefreshStrategy::OnlineIfUncached,
            ctx.config.http_client_factory(),
        )
        .await
        .into_iter()
        .filter(|preset| params.include_hidden.unwrap_or(false) || preset.show_in_picker)
        .map(model_from_preset)
        .collect::<Vec<_>>();
    paginate_models(models, params.cursor, params.limit)
}

pub async fn handle_collaboration_mode_list(
    ctx: &JsonRpcContext,
    _params: v2::CollaborationModeListParams,
) -> Result<v2::CollaborationModeListResponse, JSONRPCErrorError> {
    Ok(v2::CollaborationModeListResponse {
        data: ctx
            .thread_manager
            .list_collaboration_modes()
            .into_iter()
            .map(v2::CollaborationModeMask::from)
            .collect(),
    })
}

pub async fn handle_skills_list(
    ctx: &JsonRpcContext,
    params: v2::SkillsListParams,
) -> Result<v2::SkillsListResponse, JSONRPCErrorError> {
    let cwds = if params.cwds.is_empty() {
        vec![default_cwd(ctx)]
    } else {
        params.cwds
    };
    let skills_service = ctx.thread_manager.skills_service();
    let plugins_manager = ctx.thread_manager.plugins_manager();
    let fs = ctx
        .thread_manager
        .environment_manager()
        .default_environment()
        .map(|environment| environment.get_filesystem());
    let mut config = ConfigBuilder::default()
        .codex_home(ctx.codex_home.clone())
        .build()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to load config for skills/list: {err}"),
            data: None,
        })?;
    crate::domain::config_policy::apply(&mut config);
    let plugins_input = config.plugins_config_input();
    if params.force_reload {
        plugins_manager.clear_cache();
        skills_service.clear_cache();
    }
    let plugins = plugins_manager.plugins_for_config(&plugins_input).await;
    let effective_skill_roots = plugins.effective_plugin_skill_roots();
    let plugin_skill_snapshots = plugins_manager.plugin_skill_snapshots_for_config(&plugins_input);
    let skills_request = skills_service.for_request();
    let mut data = Vec::new();
    for cwd in cwds {
        let cwd_abs =
            AbsolutePathBuf::relative_to_current_dir(&cwd).map_err(|err| JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: format!("invalid cwd for skills/list: {err}"),
                data: None,
            })?;
        let config_layer_stack = load_config_layers_state(
            codex_exec_server::LOCAL_FS.as_ref(),
            &ctx.codex_home,
            Some(cwd_abs.clone()),
            &[],
            LoaderOverrides::default(),
            &NoopThreadConfigLoader,
        )
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to load config layers for skills/list: {err}"),
            data: None,
        })?;
        let input = codex_skills_extension::HostSkillsLoadInput::new(
            cwd_abs,
            effective_skill_roots.clone(),
            config_layer_stack,
        )
        .with_plugin_skill_snapshots(plugin_skill_snapshots.clone());
        let snapshot = skills_request
            .snapshot_for_cwd(&input, params.force_reload, fs.clone())
            .await;
        let outcome = snapshot.outcome();
        let skills = outcome
            .skills
            .iter()
            .map(|skill| {
                let enabled = outcome.is_skill_enabled(skill);
                let mut mapped = v2::SkillMetadata::from(core_skill_metadata(skill, enabled)?);
                mapped.enabled = enabled;
                Ok(mapped)
            })
            .collect::<Result<Vec<_>, JSONRPCErrorError>>()?;
        let errors = outcome
            .errors
            .iter()
            .map(|error| v2::SkillErrorInfo {
                path: error.path.to_path_buf(),
                message: error.message.clone(),
            })
            .collect::<Vec<_>>();
        data.push(v2::SkillsListEntry {
            cwd,
            skills,
            errors,
        });
    }

    Ok(v2::SkillsListResponse { data })
}

pub async fn handle_mcp_server_status_list(
    ctx: &JsonRpcContext,
    params: v2::ListMcpServerStatusParams,
) -> Result<v2::ListMcpServerStatusResponse, JSONRPCErrorError> {
    let mut config = ConfigBuilder::default()
        .codex_home(ctx.codex_home.clone())
        .build()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to load config for mcpServerStatus/list: {err}"),
            data: None,
        })?;
    crate::domain::config_policy::apply(&mut config);

    let mcp_config = config
        .to_mcp_config(&ctx.thread_manager.plugins_manager())
        .await;
    let mcp_manager = ctx.thread_manager.mcp_manager();
    ctx.thread_manager
        .runtime_auth_for_mcp_manager(&config, &mcp_manager)
        .map_err(|error| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: error.to_string(),
            data: None,
        })?;
    let auth_manager = mcp_manager.auth_manager();
    let snapshot = collect_mcp_server_status_snapshot_with_detail(
        &mcp_config,
        &auth_manager,
        Some(&auth_manager),
        mcp_manager.runtime_auth_for_config(&config),
        McpRuntimeContext::new(
            ctx.thread_manager.environment_manager(),
            config.cwd.to_path_buf(),
        ),
        mcp_manager.codex_apps_tools_cache(),
        mcp_manager.tool_catalog_cache(),
        McpSnapshotDetail::Full,
        params.server_name.as_deref(),
    )
    .await;

    let mut server_names: Vec<String> = config
        .mcp_servers
        .keys()
        .cloned()
        .chain(snapshot.auth_statuses.keys().cloned())
        .chain(snapshot.resources.keys().cloned())
        .chain(snapshot.resource_templates.keys().cloned())
        .collect();
    server_names.sort();
    server_names.dedup();
    if let Some(server_name) = &params.server_name {
        server_names.retain(|name| name == server_name);
    }

    let total = server_names.len();
    let start = parse_cursor(params.cursor, "MCP servers", total)?;
    let limit = params.limit.unwrap_or(total as u32).max(1) as usize;
    let end = start.saturating_add(limit).min(total);
    let data = server_names[start..end]
        .iter()
        .map(|name| v2::McpServerStatus {
            name: name.clone(),
            runtime_status: None,
            plugin_id: mcp_config
                .mcp_server_catalog
                .server(name)
                .and_then(|server| match server.source() {
                    McpServerSource::Plugin(plugin) | McpServerSource::SelectedPlugin(plugin) => {
                        Some(plugin.plugin_id().to_owned())
                    }
                    McpServerSource::Config
                    | McpServerSource::Compatibility { .. }
                    | McpServerSource::Extension { .. } => None,
                }),
            server_info: snapshot.server_infos.get(name).cloned(),
            server_capabilities: snapshot.server_capabilities.get(name).cloned(),
            tool_list_meta: snapshot
                .tool_list_meta
                .get(name)
                .cloned()
                .map(Arc::unwrap_or_clone),
            http_origin: mcp_config.mcp_server_catalog.server(name).and_then(
                |server| match &server.config().transport {
                    codex_config::types::McpServerTransportConfig::StreamableHttp {
                        url, ..
                    } => url::Url::parse(url).ok().and_then(|url| {
                        matches!(url.scheme(), "http" | "https")
                            .then(|| url.origin().ascii_serialization())
                    }),
                    codex_config::types::McpServerTransportConfig::Stdio { .. } => None,
                },
            ),
            tools: snapshot
                .tools_by_server
                .get(name)
                .cloned()
                .unwrap_or_default(),
            tools_error: snapshot.tools_errors.get(name).cloned(),
            resources: snapshot.resources.get(name).cloned().unwrap_or_default(),
            resource_templates: snapshot
                .resource_templates
                .get(name)
                .cloned()
                .unwrap_or_default(),
            auth_status: snapshot
                .auth_statuses
                .get(name)
                .cloned()
                .unwrap_or(codex_protocol::protocol::McpAuthStatus::Unsupported)
                .into(),
        })
        .collect::<Vec<_>>();
    let next_cursor = (end < total).then(|| end.to_string());
    Ok(v2::ListMcpServerStatusResponse { data, next_cursor })
}

pub async fn handle_mcp_server_refresh(
    ctx: &JsonRpcContext,
    _params: Option<()>,
) -> Result<v2::McpServerRefreshResponse, JSONRPCErrorError> {
    for thread_id in ctx.thread_manager.list_thread_ids().await {
        let thread = ctx
            .thread_manager
            .get_thread(thread_id)
            .await
            .map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Failed to load thread {thread_id} for MCP refresh: {err}"),
                data: None,
            })?;
        thread
            .submit(Op::RefreshMcpServers)
            .await
            .map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Failed to refresh MCP servers for thread {thread_id}: {err}"),
                data: None,
            })?;
    }
    Ok(v2::McpServerRefreshResponse {})
}

pub async fn handle_mcp_server_oauth_login(
    ctx: &JsonRpcContext,
    params: v2::McpServerOauthLoginParams,
) -> Result<v2::McpServerOauthLoginResponse, JSONRPCErrorError> {
    let v2::McpServerOauthLoginParams {
        name,
        thread_id,
        client_registration,
        scopes,
        timeout_secs,
    } = params;
    let client_registration = match client_registration.unwrap_or_default() {
        v2::McpServerOauthClientRegistration::Auto => McpOAuthClientRegistration::Auto,
        v2::McpServerOauthClientRegistration::Cimd => McpOAuthClientRegistration::Cimd,
        v2::McpServerOauthClientRegistration::Dcr => McpOAuthClientRegistration::Dcr,
    };
    let auth = ctx.auth_manager.auth().await;
    let (mcp_config, runtime_context) = match thread_id.as_deref() {
        Some(thread_id) => {
            let thread_id = codex_protocol::ThreadId::from_string(thread_id).map_err(|err| {
                JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: format!("invalid thread id: {err}"),
                    data: None,
                }
            })?;
            let thread = ctx
                .thread_manager
                .get_thread(thread_id)
                .await
                .map_err(|_| JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: format!("thread not found: {thread_id}"),
                    data: None,
                })?;
            let (config, runtime_context) = thread.current_mcp_config_and_runtime_context().await;
            ((*config).clone(), runtime_context)
        }
        None => {
            let mcp_config = ctx
                .thread_manager
                .mcp_manager()
                .runtime_config(&ctx.config)
                .await;
            let runtime_context = McpRuntimeContext::new(
                ctx.thread_manager.environment_manager(),
                ctx.config.cwd.to_path_buf(),
            );
            (mcp_config, runtime_context)
        }
    };
    let effective_servers = effective_mcp_servers(&mcp_config, auth.as_ref());
    let effective_server = effective_servers
        .get(&name)
        .ok_or_else(|| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("No MCP server named '{name}' found."),
            data: None,
        })?;
    let redirect_mode = if effective_server.is_agent_plugin() {
        StreamableHttpRedirectMode::AgentPluginV1
    } else {
        StreamableHttpRedirectMode::Legacy
    };
    let server = effective_server.config();

    let (url, http_headers, env_http_headers) = match &server.transport {
        codex_config::types::McpServerTransportConfig::StreamableHttp {
            url,
            http_headers,
            env_http_headers,
            ..
        } => (url.clone(), http_headers.clone(), env_http_headers.clone()),
        _ => {
            return Err(JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: "OAuth login is only supported for streamable HTTP servers.".to_string(),
                data: None,
            });
        }
    };
    let http_client = runtime_context
        .resolve_http_client(&name, server)
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to resolve MCP server runtime: {err}"),
            data: None,
        })?;
    let discovered_scopes = if scopes.is_none() && server.scopes.is_none() {
        discover_supported_scopes(
            &server.transport,
            Arc::clone(&http_client),
            codex_rmcp_client::OAuthDiscoveryTimeout::Requested,
            redirect_mode,
        )
        .await
    } else {
        None
    };
    let resolved_scopes = resolve_oauth_scopes(scopes, server.scopes.clone(), discovered_scopes);
    let oauth_credential_name = server.oauth_credential_name(&name);
    let handle = perform_oauth_login_return_url(
        oauth_credential_name.as_ref(),
        &url,
        mcp_config.mcp_oauth_credentials_store_mode,
        mcp_config.auth_keyring_backend_kind,
        http_headers,
        env_http_headers,
        &resolved_scopes.scopes,
        server.oauth.as_ref(),
        client_registration,
        server.oauth_resource.as_deref(),
        timeout_secs,
        server.oauth_callback_port(mcp_config.mcp_oauth_callback_port),
        None,
        mcp_config.mcp_oauth_callback_url.as_deref(),
        http_client,
        redirect_mode,
    )
    .await
    .map_err(|err| JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: format!("Failed to login to MCP server '{name}': {err}"),
        data: None,
    })?;

    let authorization_url = handle.authorization_url().to_string();
    let login_id = uuid::Uuid::new_v4().to_string();
    let completed_login_id = login_id.clone();
    let jsonrpc_state = ctx.jsonrpc_state.clone();
    let thread_manager = ctx.thread_manager.clone();
    tokio::spawn(async move {
        let (success, error) = match handle.wait().await {
            Ok(()) => (true, None),
            Err(err) => (false, Some(err.to_string())),
        };
        if success {
            thread_manager.invalidate_mcp_runtimes().await;
        }
        jsonrpc_state.send_notification(ServerNotification::McpServerOauthLoginCompleted(
            McpServerOauthLoginCompletedNotification {
                name,
                thread_id,
                login_id: Some(completed_login_id),
                success,
                error,
            },
        ));
    });

    Ok(v2::McpServerOauthLoginResponse {
        authorization_url,
        login_id: Some(login_id),
    })
}

#[allow(clippy::redundant_closure_for_method_calls)]
pub(super) fn model_from_preset(preset: ModelPreset) -> v2::Model {
    let upgrade_id = preset.upgrade.as_ref().map(|upgrade| upgrade.id.clone());
    let upgrade_info = preset.upgrade.map(|upgrade| v2::ModelUpgradeInfo {
        model: upgrade.id,
        upgrade_copy: upgrade.upgrade_copy,
        model_link: upgrade.model_link,
        migration_markdown: upgrade.migration_markdown,
        retirement_at: upgrade
            .retirement_at
            .as_ref()
            .map(|retirement_at| retirement_at.timestamp()),
    });
    v2::Model {
        id: preset.id,
        model: preset.model,
        upgrade: upgrade_id,
        upgrade_info,
        availability_nux: preset.availability_nux.map(v2::ModelAvailabilityNux::from),
        display_name: preset.display_name,
        description: preset.description,
        model_specialty: preset.model_specialty,
        hidden: !preset.show_in_picker,
        supported_reasoning_efforts: preset
            .supported_reasoning_efforts
            .into_iter()
            .map(reasoning_effort_from_preset)
            .collect(),
        default_reasoning_effort: preset.default_reasoning_effort,
        input_modalities: preset.input_modalities,
        supports_personality: false,
        multi_agent_version: preset.multi_agent_version.map(Into::into),
        is_default: preset.is_default,
        additional_speed_tiers: Vec::new(),
        service_tiers: preset
            .service_tiers
            .into_iter()
            .map(|service_tier| v2::ModelServiceTier {
                id: service_tier.id,
                name: service_tier.name,
                description: service_tier.description,
            })
            .collect(),
        default_service_tier: preset.default_service_tier,
        available_access_programs: preset.available_access_programs.map(Into::into),
    }
}

fn reasoning_effort_from_preset(preset: ReasoningEffortPreset) -> v2::ReasoningEffortOption {
    v2::ReasoningEffortOption {
        reasoning_effort: preset.effort,
        description: preset.description,
    }
}

fn paginate_models(
    models: Vec<v2::Model>,
    cursor: Option<String>,
    limit: Option<u32>,
) -> Result<v2::ModelListResponse, JSONRPCErrorError> {
    let total = models.len();
    let start = parse_cursor(cursor, "models", total)?;
    let limit = limit.unwrap_or(total as u32).max(1) as usize;
    let end = start.saturating_add(limit).min(total);
    let next_cursor = (end < total).then(|| end.to_string());
    Ok(v2::ModelListResponse {
        data: models[start..end].to_vec(),
        next_cursor,
    })
}

fn parse_cursor(
    cursor: Option<String>,
    entity_name: &str,
    total: usize,
) -> Result<usize, JSONRPCErrorError> {
    let start = match cursor {
        Some(value) => value.parse::<usize>().map_err(|_| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid cursor: {value}"),
            data: None,
        })?,
        None => 0,
    };
    if start > total {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("cursor {start} exceeds total {entity_name} {total}"),
            data: None,
        });
    }
    Ok(start)
}

fn default_cwd(ctx: &JsonRpcContext) -> PathBuf {
    ctx.codex_home
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| ctx.codex_home.clone())
        .join("workspace")
}

fn core_skill_metadata(
    skill: &codex_skills::SkillMetadata,
    enabled: bool,
) -> Result<CoreSkillMetadata, JSONRPCErrorError> {
    Ok(CoreSkillMetadata {
        name: skill.name.clone(),
        description: skill.description.clone(),
        short_description: skill.short_description.clone(),
        interface: skill.interface.clone().map(core_skill_interface),
        dependencies: skill.dependencies.clone().map(core_skill_dependencies),
        path: skill
            .path_to_skills_md
            .to_abs_path()
            .map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Local skill path is not an absolute filesystem path: {err}"),
                data: None,
            })?,
        scope: skill.scope,
        enabled,
    })
}

fn core_skill_interface(interface: codex_skills::SkillInterface) -> CoreSkillInterface {
    CoreSkillInterface {
        display_name: interface.display_name,
        short_description: interface.short_description,
        icon_small: interface.icon_small,
        icon_large: interface.icon_large,
        brand_color: interface.brand_color,
        default_prompt: interface.default_prompt,
    }
}

fn core_skill_dependencies(dependencies: codex_skills::SkillDependencies) -> CoreSkillDependencies {
    CoreSkillDependencies {
        tools: dependencies
            .tools
            .into_iter()
            .map(core_skill_tool_dependency)
            .collect(),
    }
}

fn core_skill_tool_dependency(tool: codex_skills::SkillToolDependency) -> CoreSkillToolDependency {
    CoreSkillToolDependency {
        r#type: tool.r#type,
        value: tool.value,
        description: tool.description,
        transport: tool.transport,
        command: tool.command,
        url: tool.url,
    }
}
