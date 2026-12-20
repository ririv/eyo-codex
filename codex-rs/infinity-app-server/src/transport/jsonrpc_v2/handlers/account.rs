use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::LoginCancelHandle;
use crate::transport::jsonrpc_v2::handlers::account_mapping::auth_mode_to_api;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::AccountLoginCompletedNotification;
use codex_app_server_protocol::AccountUpdatedNotification;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ServerNotification;
use codex_backend_client::Client as BackendClient;
use codex_login::AuthCredentialsStoreMode;
use codex_login::CLIENT_ID;
use codex_login::CODEX_OPEN_APP_URL;
use codex_login::CodexAuth;
use codex_login::LoginSuccessPage;
use codex_login::LoginSuccessPageBrand;
use codex_login::ServerOptions;
use codex_login::auth::login_with_chatgpt_auth_tokens;
use codex_login::complete_device_code_login;
use codex_login::login_with_api_key;
use codex_login::request_device_code;
use codex_login::run_login_server;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub async fn handle_account_login_start(
    ctx: &JsonRpcContext,
    params: v2::LoginAccountParams,
) -> Result<v2::LoginAccountResponse, JSONRPCErrorError> {
    match params {
        v2::LoginAccountParams::ApiKey { api_key } => {
            ctx.jsonrpc_state.cancel_login_handles();
            login_with_api_key(
                ctx.codex_home.as_path(),
                api_key.as_str(),
                AuthCredentialsStoreMode::File,
                ctx.config.auth_keyring_backend_kind(),
            )
            .map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("failed to save api key: {err}"),
                data: None,
            })?;
            ctx.auth_manager.reload().await;
            notify_login_completed(ctx, None, true, None);
            Ok(v2::LoginAccountResponse::ApiKey {})
        }
        v2::LoginAccountParams::Chatgpt {
            codex_streamlined_login,
            use_hosted_login_success_page,
            app_brand,
        } => {
            log::debug!("account/login/start chatgpt browser login requested");
            let login_success_page = if use_hosted_login_success_page {
                let app_brand = match app_brand.unwrap_or_default() {
                    v2::LoginAppBrand::Codex => LoginSuccessPageBrand::Codex,
                    v2::LoginAppBrand::Chatgpt => LoginSuccessPageBrand::Chatgpt,
                };
                LoginSuccessPage::Hosted {
                    url: CODEX_OPEN_APP_URL
                        .parse()
                        .map_err(|err| JSONRPCErrorError {
                            code: INTERNAL_ERROR_CODE,
                            message: format!("invalid Codex open app URL: {err}"),
                            data: None,
                        })?,
                    app_brand,
                }
            } else {
                LoginSuccessPage::default()
            };
            let mut opts = ServerOptions::new(
                ctx.codex_home.clone(),
                CLIENT_ID.to_string(),
                None,
                AuthCredentialsStoreMode::File,
                ctx.config.auth_keyring_backend_kind(),
                ctx.config.auth_route_config(),
            );
            opts.open_browser = false;
            opts.codex_streamlined_login = codex_streamlined_login;
            opts.login_success_page = login_success_page;
            let server = run_login_server(opts).map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("failed to start login server: {err}"),
                data: None,
            })?;
            let login_id = next_login_id();
            log::debug!(
                "chatgpt browser login server started login_id={login_id} actual_port={} auth_url_len={}",
                server.actual_port,
                server.auth_url.len()
            );
            let shutdown_handle = server.cancel_handle();
            ctx.jsonrpc_state.replace_login_handle(
                login_id.clone(),
                LoginCancelHandle::Browser(shutdown_handle.clone()),
            );
            let auth_url = server.auth_url.clone();
            let auth_manager = Arc::clone(&ctx.auth_manager);
            let jsonrpc_state = Arc::clone(&ctx.jsonrpc_state);
            let login_id_for_task = login_id.clone();
            tokio::spawn(async move {
                log::debug!(
                    "waiting for chatgpt browser login completion login_id={} timeout_secs={}",
                    login_id_for_task,
                    LOGIN_TIMEOUT.as_secs()
                );
                let (success, error) =
                    match tokio::time::timeout(LOGIN_TIMEOUT, server.block_until_done()).await {
                        Ok(Ok(())) => {
                            log::debug!(
                                "chatgpt browser login completed login_id={login_id_for_task}"
                            );
                            (true, None)
                        }
                        Ok(Err(err)) => {
                            // 登录失败正文可能包含认证 URL 或响应内容，只通过结果返回调用方。
                            log::debug!(
                                "chatgpt browser login failed login_id={login_id_for_task}"
                            );
                            (false, Some(err.to_string()))
                        }
                        Err(_elapsed) => {
                            shutdown_handle.shutdown();
                            log::debug!(
                                "chatgpt browser login timed out login_id={} timeout_secs={}",
                                login_id_for_task,
                                LOGIN_TIMEOUT.as_secs()
                            );
                            (false, Some("Login timed out".to_string()))
                        }
                    };
                if jsonrpc_state
                    .take_login_handle(login_id_for_task.as_str())
                    .is_none()
                {
                    log::debug!(
                        "chatgpt browser login result ignored because handle was already removed login_id={login_id_for_task}"
                    );
                    return;
                };
                if success {
                    auth_manager.reload().await;
                }
                jsonrpc_state.send_notification(ServerNotification::AccountLoginCompleted(
                    AccountLoginCompletedNotification {
                        login_id: Some(login_id_for_task.clone()),
                        success,
                        error,
                        onboarding_entrypoint: None,
                    },
                ));
                if success {
                    let auth = auth_manager.auth_cached();
                    jsonrpc_state.send_notification(ServerNotification::AccountUpdated(
                        AccountUpdatedNotification {
                            auth_mode: auth
                                .as_ref()
                                .map(CodexAuth::api_auth_mode)
                                .map(auth_mode_to_api),
                            plan_type: auth.as_ref().and_then(CodexAuth::account_plan_type),
                        },
                    ));
                }
            });
            Ok(v2::LoginAccountResponse::Chatgpt { login_id, auth_url })
        }
        v2::LoginAccountParams::ChatgptDeviceCode => {
            let opts = ServerOptions::new(
                ctx.codex_home.clone(),
                CLIENT_ID.to_string(),
                None,
                AuthCredentialsStoreMode::File,
                ctx.config.auth_keyring_backend_kind(),
                ctx.config.auth_route_config(),
            );
            let device_code =
                request_device_code(&opts)
                    .await
                    .map_err(|err| JSONRPCErrorError {
                        code: INTERNAL_ERROR_CODE,
                        message: format!("failed to request device code: {err}"),
                        data: None,
                    })?;
            let login_id = next_login_id();
            let cancel = Arc::new(tokio::sync::Notify::new());
            ctx.jsonrpc_state.replace_login_handle(
                login_id.clone(),
                LoginCancelHandle::DeviceCode(Arc::clone(&cancel)),
            );
            let verification_url = device_code.verification_url.clone();
            let user_code = device_code.user_code.clone();
            let auth_manager = Arc::clone(&ctx.auth_manager);
            let jsonrpc_state = Arc::clone(&ctx.jsonrpc_state);
            let login_id_for_task = login_id.clone();
            tokio::spawn(async move {
                let (success, error) = tokio::select! {
                    _ = cancel.notified() => {
                        (false, Some("Login was not completed".to_string()))
                    }
                    result = complete_device_code_login(opts, device_code) => {
                        match result {
                            Ok(()) => (true, None),
                            Err(err) => (false, Some(err.to_string())),
                        }
                    }
                };
                if jsonrpc_state
                    .take_login_handle(login_id_for_task.as_str())
                    .is_none()
                {
                    return;
                }
                if success {
                    auth_manager.reload().await;
                }
                jsonrpc_state.send_notification(ServerNotification::AccountLoginCompleted(
                    AccountLoginCompletedNotification {
                        login_id: Some(login_id_for_task.clone()),
                        success,
                        error,
                        onboarding_entrypoint: None,
                    },
                ));
                if success {
                    let auth = auth_manager.auth_cached();
                    jsonrpc_state.send_notification(ServerNotification::AccountUpdated(
                        AccountUpdatedNotification {
                            auth_mode: auth
                                .as_ref()
                                .map(CodexAuth::api_auth_mode)
                                .map(auth_mode_to_api),
                            plan_type: auth.as_ref().and_then(CodexAuth::account_plan_type),
                        },
                    ));
                }
            });
            Ok(v2::LoginAccountResponse::ChatgptDeviceCode {
                login_id,
                verification_url,
                user_code,
            })
        }
        v2::LoginAccountParams::ChatgptAuthTokens {
            access_token,
            chatgpt_account_id,
            chatgpt_plan_type,
        } => {
            ctx.jsonrpc_state.cancel_login_handles();
            login_with_chatgpt_auth_tokens(
                ctx.codex_home.as_path(),
                access_token.as_str(),
                chatgpt_account_id.as_str(),
                chatgpt_plan_type.as_deref(),
            )
            .map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("failed to save external auth tokens: {err}"),
                data: None,
            })?;
            ctx.auth_manager.reload().await;
            notify_login_completed(ctx, None, true, None);
            Ok(v2::LoginAccountResponse::ChatgptAuthTokens {})
        }
        v2::LoginAccountParams::AmazonBedrock { .. } => Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "infinity-app-host 尚未提供 Amazon Bedrock 托管登录".to_string(),
            data: None,
        }),
        v2::LoginAccountParams::AmazonBedrockAccessKeys { .. } => Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "infinity-app-host 尚未提供 Amazon Bedrock 访问密钥登录".to_string(),
            data: None,
        }),
    }
}

fn next_login_id() -> String {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("mobile-login-{millis}-{seq}")
}

pub async fn handle_account_login_cancel(
    ctx: &JsonRpcContext,
    params: v2::CancelLoginAccountParams,
) -> Result<v2::CancelLoginAccountResponse, JSONRPCErrorError> {
    if let Some(handle) = ctx
        .jsonrpc_state
        .take_login_handle(params.login_id.as_str())
    {
        handle.shutdown();
        return Ok(v2::CancelLoginAccountResponse {
            status: v2::CancelLoginAccountStatus::Canceled,
        });
    }
    Ok(v2::CancelLoginAccountResponse {
        status: v2::CancelLoginAccountStatus::NotFound,
    })
}

pub async fn handle_account_logout(
    ctx: &JsonRpcContext,
    _params: Option<()>,
) -> Result<v2::LogoutAccountResponse, JSONRPCErrorError> {
    ctx.jsonrpc_state.cancel_login_handles();
    ctx.auth_manager
        .logout()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("logout failed: {err}"),
            data: None,
        })?;
    ctx.jsonrpc_state
        .send_notification(ServerNotification::AccountUpdated(
            AccountUpdatedNotification {
                auth_mode: None,
                plan_type: None,
            },
        ));
    Ok(v2::LogoutAccountResponse {})
}

pub async fn handle_account_read(
    ctx: &JsonRpcContext,
    params: v2::GetAccountParams,
) -> Result<v2::GetAccountResponse, JSONRPCErrorError> {
    if params.refresh_token {
        let _ = ctx.auth_manager.refresh_token().await;
    }

    let auth = ctx.auth_manager.auth_cached();
    let account = match auth.as_ref() {
        Some(auth) => match auth.auth_mode() {
            codex_protocol::auth::AuthMode::ApiKey => Some(v2::Account::ApiKey {}),
            codex_protocol::auth::AuthMode::BedrockApiKey => Some(v2::Account::AmazonBedrock {
                uses_codex_managed_credentials: true,
            }),
            codex_protocol::auth::AuthMode::BedrockAccessKeys => Some(v2::Account::AmazonBedrock {
                uses_codex_managed_credentials: true,
            }),
            codex_protocol::auth::AuthMode::Chatgpt
            | codex_protocol::auth::AuthMode::ChatgptAuthTokens
            | codex_protocol::auth::AuthMode::PersonalAccessToken => {
                let plan_type = auth.account_plan_type().ok_or_else(|| JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: "plan type not available for chatgpt account".to_string(),
                    data: None,
                })?;
                Some(v2::Account::Chatgpt {
                    email: auth.get_account_email(),
                    plan_type,
                    workspace_name: None,
                })
            }
            codex_protocol::auth::AuthMode::Headers
            | codex_protocol::auth::AuthMode::AgentIdentity => None,
        },
        None => None,
    };
    let user_id = match (&account, auth.as_ref()) {
        (Some(v2::Account::Chatgpt { .. }), Some(auth)) => auth.get_chatgpt_user_id(),
        _ => None,
    };
    Ok(v2::GetAccountResponse {
        account,
        user_id,
        requires_openai_auth: true,
        // 宿主未开放工作区路由实验接口，不把缺省账户伪装成路由配置。
        workspace_routing: None,
    })
}

pub async fn handle_account_rate_limits_read(
    ctx: &JsonRpcContext,
    _params: v2::NullableGetAccountRateLimitsParams,
) -> Result<v2::GetAccountRateLimitsResponse, JSONRPCErrorError> {
    let Some(auth) = ctx.auth_manager.auth().await else {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "account authentication required".to_string(),
            data: None,
        });
    };
    if !auth.is_chatgpt_auth() {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: "chatgpt authentication required to read rate limits".to_string(),
            data: None,
        });
    }
    let client = BackendClient::from_auth(
        ctx.config.chatgpt_base_url.clone(),
        &auth,
        ctx.config.http_client_factory(),
    );
    let snapshots = client
        .get_rate_limits_many()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to fetch codex rate limits: {err}"),
            data: None,
        })?;
    if snapshots.is_empty() {
        return Err(JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: "failed to fetch codex rate limits: no snapshots returned".to_string(),
            data: None,
        });
    }

    let primary = snapshots
        .iter()
        .find(|snapshot| snapshot.limit_id.as_deref() == Some("codex"))
        .cloned()
        .unwrap_or_else(|| snapshots[0].clone());
    let rate_limits_by_limit_id = snapshots
        .into_iter()
        .map(|snapshot| {
            let limit_id = snapshot
                .limit_id
                .clone()
                .unwrap_or_else(|| "codex".to_string());
            (limit_id, v2::RateLimitSnapshot::from(snapshot))
        })
        .collect();

    Ok(v2::GetAccountRateLimitsResponse {
        ordinary_usage_allowed: None,
        rate_limits: v2::RateLimitSnapshot::from(primary),
        rate_limits_by_limit_id: Some(rate_limits_by_limit_id),
        rate_limit_reset_credits: None,
        account_id: None,
        rate_limit_upsell: None,
    })
}

fn notify_login_completed(
    ctx: &JsonRpcContext,
    login_id: Option<String>,
    success: bool,
    error: Option<String>,
) {
    ctx.jsonrpc_state
        .send_notification(ServerNotification::AccountLoginCompleted(
            AccountLoginCompletedNotification {
                login_id,
                success,
                error,
                onboarding_entrypoint: None,
            },
        ));
    ctx.jsonrpc_state
        .send_notification(ServerNotification::AccountUpdated(
            AccountUpdatedNotification {
                auth_mode: ctx
                    .auth_manager
                    .auth_cached()
                    .as_ref()
                    .map(CodexAuth::api_auth_mode)
                    .map(auth_mode_to_api),
                plan_type: ctx
                    .auth_manager
                    .auth_cached()
                    .as_ref()
                    .and_then(CodexAuth::account_plan_type),
            },
        ));
}
