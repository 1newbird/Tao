use crate::models::{
    ActivityItem, AppSettings, AttachmentReference, ConnectionTestRequest, ConnectionTestResult,
    Conversation, Message, ModelInfo, PrepareSessionRequest, ProviderModel, RetryConfiguration,
    RetryMessageRequest, SendMessageRequest,
    TraceItem,
};
use crate::runtime::TaoRuntimeManager;
use crate::storage;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

const MAX_MESSAGE_ATTACHMENTS: usize = 8;
const MAX_ATTACHMENT_SIZE: u64 = 20 * 1024 * 1024;

fn normalize_attachments(
    attachments: &[AttachmentReference],
) -> Result<Vec<AttachmentReference>, String> {
    if attachments.len() > MAX_MESSAGE_ATTACHMENTS {
        return Err(format!("一次最多附加 {} 个文件", MAX_MESSAGE_ATTACHMENTS));
    }

    let mut normalized = Vec::with_capacity(attachments.len());
    for attachment in attachments {
        let raw_path = attachment.path.trim();
        if raw_path.is_empty() {
            return Err("附件路径不能为空".to_string());
        }
        let path = fs::canonicalize(raw_path)
            .map_err(|error| format!("无法读取附件 {}：{error}", raw_path))?;
        let metadata = fs::metadata(&path)
            .map_err(|error| format!("无法读取附件 {}：{error}", path.display()))?;
        if !metadata.is_file() {
            return Err(format!("附件不是文件：{}", path.display()));
        }
        if metadata.len() > MAX_ATTACHMENT_SIZE {
            return Err(format!(
                "附件 {} 超过 20 MB 限制",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("未命名文件")
            ));
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| format!("无法获取附件文件名：{}", path.display()))?;
        let extension = Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        normalized.push(AttachmentReference {
            path: path.to_string_lossy().into_owned(),
            name: name.to_string(),
            extension,
            size: metadata.len(),
        });
    }
    Ok(normalized)
}

pub async fn test_connection(
    app: &AppHandle,
    request: ConnectionTestRequest,
) -> Result<ConnectionTestResult, String> {
    let base_url = validate_base_url(&request.base_url)?;
    let provider_id = request.provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider ID 不能为空".to_string());
    }
    let provider_name = if request.provider_name.trim().is_empty() {
        provider_id
    } else {
        request.provider_name.trim()
    };
    let submitted_api_key = request.api_key.trim();
    let saved_api_key = if submitted_api_key.is_empty() {
        storage::load_api_key(app, provider_id)?
    } else {
        None
    };
    let api_key = if submitted_api_key.is_empty() {
        saved_api_key
            .as_deref()
            .ok_or_else(|| "请先填写或保存 API key".to_string())?
    } else {
        submitted_api_key
    };

    let api = request.api.as_deref().unwrap_or("openai-completions");
    if !storage::valid_api(api) { return Err("API 协议无效".into()); }
    test_model_list(provider_id, provider_name, base_url, api, api_key).await
}

async fn test_model_list(provider_id: &str, provider_name: &str, base_url: String, api: &str, api_key: &str) -> Result<ConnectionTestResult, String> {
    let endpoint = if base_url.ends_with("/models") {
        base_url
    } else if api == "anthropic-messages" {
        format!("{base_url}/v1/models")
    } else {
        format!("{base_url}/models")
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("无法创建连接测试客户端：{error}"))?;
    let started = Instant::now();
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = None;
    loop {
        let request = model_list_request(&client, &endpoint, api, api_key, cursor.as_deref())?;
        let response = request.send().await.map_err(|error| format!("无法连接模型接口：{error}"))?;
        let status = response.status();
        let body = response.text().await.map_err(|error| format!("无法读取模型接口响应：{error}"))?;
        if !status.is_success() {
            let detail = body.replace(api_key, "[已隐藏]");
            let detail: String = detail.chars().take(500).collect();
            return Err(format!("连接失败（HTTP {}）：{}", status.as_u16(),
                if detail.trim().is_empty() { "接口未返回错误详情" } else { detail.trim() }));
        }
        let payload: Value = serde_json::from_str(&body)
            .map_err(|error| format!("连接成功，但模型列表不是有效 JSON：{error}"))?;
        let candidates = payload.get("data").and_then(Value::as_array)
            .or_else(|| payload.get("models").and_then(Value::as_array))
            .or_else(|| payload.as_array())
            .ok_or("连接成功，但响应中没有模型数组（data 或 models）")?;
        models.extend(candidates.iter().filter_map(|model| parse_listed_model(model, api)));
        cursor = match api {
            "google-generative-ai" => payload["nextPageToken"].as_str(),
            "anthropic-messages" if payload["has_more"].as_bool() == Some(true) => {
                Some(payload["last_id"].as_str().ok_or("模型列表缺少下一页游标")?)
            }
            _ => None,
        }.filter(|value| !value.is_empty()).map(str::to_owned);
        let Some(next) = cursor.as_ref() else { break };
        if !seen.insert(next.clone()) || seen.len() > 100 {
            return Err("模型列表返回的分页信息无效".into());
        }
    }

    models.sort_by(|left, right| left.id.cmp(&right.id));
    models.dedup_by(|left, right| left.id == right.id);
    Ok(ConnectionTestResult {
        provider_id: provider_id.to_string(),
        provider_name: provider_name.to_string(),
        endpoint,
        latency_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        models,
    })
}

fn model_list_request(client: &reqwest::Client, endpoint: &str, api: &str, key: &str, cursor: Option<&str>) -> Result<reqwest::RequestBuilder, String> {
    let mut url = reqwest::Url::parse(endpoint).map_err(|error| format!("模型列表地址无效：{error}"))?;
    Ok(match api {
        "anthropic-messages" => {
            url.query_pairs_mut().append_pair("limit", "1000");
            if let Some(token) = cursor { url.query_pairs_mut().append_pair("after_id", token); }
            client.get(url).header("x-api-key", key).header("anthropic-version", "2023-06-01")
        }
        "google-generative-ai" => {
            url.query_pairs_mut().append_pair("pageSize", "1000");
            if let Some(token) = cursor { url.query_pairs_mut().append_pair("pageToken", token); }
            client.get(url).header("x-goog-api-key", key)
        }
        _ => client.get(url).bearer_auth(key),
    })
}

fn parse_listed_model(value: &Value, api: &str) -> Option<ProviderModel> {
    if api != "google-generative-ai" {
        let mut model = parse_provider_model(value)?;
        if let Some(display) = value["display_name"].as_str().filter(|s| !s.is_empty()) {
            model.name = display.into();
        }
        return Some(model);
    }
    if value["supportedGenerationMethods"].as_array()
        .is_some_and(|items| !items.iter().any(|item| item.as_str() == Some("generateContent"))) {
        return None;
    }
    let id = value["name"].as_str()?.strip_prefix("models/")?;
    if id.is_empty() { return None; }
    Some(ProviderModel {
        id: id.into(), name: value["displayName"].as_str().unwrap_or(id).into(),
        reasoning: value["thinking"].as_bool().unwrap_or(false),
        reasoning_declared: value["thinking"].is_boolean(),
        context_window: value["inputTokenLimit"].as_u64(),
        max_tokens: value["outputTokenLimit"].as_u64(),
    })
}

fn parse_provider_model(value: &Value) -> Option<ProviderModel> {
    let id = value
        .as_str()
        .or_else(|| value.get("id").and_then(Value::as_str))?
        .trim();
    if id.is_empty() {
        return None;
    }
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(id);
    Some(ProviderModel {
        id: id.to_string(),
        name: name.to_string(),
        reasoning: value["reasoning"].as_bool().unwrap_or(false),
        reasoning_declared: value["reasoning"].is_boolean(),
        context_window: value
            .get("contextWindow")
            .or_else(|| value.get("context_window"))
            .and_then(Value::as_u64),
        max_tokens: value
            .get("maxTokens")
            .or_else(|| value.get("max_tokens"))
            .and_then(Value::as_u64),
    })
}

type ModelCatalog = BTreeMap<(String, String), ModelInfo>;

fn builtin_models(pi_root: &Path) -> Result<ModelCatalog, String> {
    let data_dir = pi_root.join("packages/ai/src/providers/data");
    let mut models = BTreeMap::new();

    for entry in fs::read_dir(&data_dir).map_err(|error| format!("无法读取 Pi 模型数据：{error}"))? {
        let entry = entry.map_err(|error| format!("无法读取模型文件：{error}"))?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }

        let content = fs::read_to_string(&path)
            .map_err(|error| format!("无法读取模型文件（{}）：{error}", path.display()))?;
        let root: Value = serde_json::from_str(&content)
            .map_err(|error| format!("模型文件格式错误（{}）：{error}", path.display()))?;
        let Some(api_groups) = root.as_object() else {
            continue;
        };

        for (api, group_value) in api_groups {
            let Some(group) = group_value.as_object() else {
                continue;
            };
            for model in group.values().filter_map(Value::as_object) {
                let Some(provider) = model.get("provider").and_then(Value::as_str) else {
                    continue;
                };
                let Some(id) = model.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let name = model.get("name").and_then(Value::as_str).unwrap_or(id);
                let info = ModelInfo {
                    provider: provider.to_string(),
                    id: id.to_string(),
                    name: name.to_string(),
                    reasoning: model.get("reasoning").and_then(Value::as_bool).unwrap_or(false),
                    api: model
                        .get("api")
                        .and_then(Value::as_str)
                        .unwrap_or(api)
                        .to_string(),
                    base_url: model.get("baseUrl").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    built_in: true,
                    context_window: model.get("contextWindow").and_then(Value::as_u64),
                    max_tokens: model.get("maxTokens").and_then(Value::as_u64),
                };
                models.insert((provider.to_owned(), id.to_owned()), info);
            }
        }
    }

    Ok(models)
}

fn template_models(models: ModelCatalog) -> Vec<ModelInfo> {
    models.into_values().filter(|m| {
        storage::valid_api(&m.api) && m.provider != "github-copilot"
            && !m.base_url.contains(['{','}']) && validate_base_url(&m.base_url).is_ok()
    }).collect()
}

pub fn list_provider_templates(app: &AppHandle) -> Result<Vec<ModelInfo>, String> {
    Ok(template_models(builtin_models(&resolve_pi_root(app)?)?))
}

pub fn list_models(app: &AppHandle) -> Result<Vec<ModelInfo>, String> {
    let settings = storage::load_settings(app)?;
    if settings.providers.iter().all(|profile| profile.models.is_empty()) {
        return Ok(Vec::new());
    }
    let catalog = builtin_models(&resolve_pi_root(app)?)?;
    Ok(saved_models(&settings.providers, &catalog))
}

fn saved_native_model<'a>(catalog: &'a ModelCatalog, profile: &crate::models::ProviderProfile, model: &ProviderModel) -> Option<&'a ModelInfo> {
    catalog.get(&(profile.id.clone(), model.id.clone())).filter(|native| {
        profile.base_url.is_empty() || (native.api == profile.api && native.base_url.trim_end_matches('/') == profile.base_url)
    })
}

pub(crate) fn room_manual_reasoning_models(app: &AppHandle, settings: &AppSettings) -> Result<BTreeMap<String, Vec<String>>, String> {
    if settings.providers.iter().all(|p| p.models.is_empty()) { return Ok(BTreeMap::new()); }
    let catalog = builtin_models(&resolve_pi_root(app)?)?;
    Ok(manual_reasoning_models(&settings.providers, &catalog))
}

fn manual_reasoning_models(profiles: &[crate::models::ProviderProfile], catalog: &ModelCatalog) -> BTreeMap<String, Vec<String>> {
    let mut result = BTreeMap::new();
    for profile in profiles {
        if !matches!(profile.api.as_str(), "openai-completions" | "openai-responses") { continue; }
        let ids: Vec<_> = profile.models.iter().filter(|model| !model.reasoning && !model.reasoning_declared
            && saved_native_model(catalog, profile, model).is_none()).map(|model| model.id.clone()).collect();
        if !ids.is_empty() { result.insert(profile.id.clone(), ids); }
    }
    result
}

fn saved_models(profiles: &[crate::models::ProviderProfile], catalog: &ModelCatalog) -> Vec<ModelInfo> {
    let mut saved = Vec::new();
    for profile in profiles {
        for model in &profile.models {
            // Native metadata can enrich an existing entry, never add a model to a provider's saved list.
            let native = saved_native_model(catalog, profile, model);
            saved.push(ModelInfo {
                provider: profile.id.clone(),
                id: model.id.clone(),
                name: model.name.clone(),
                api: native.map_or(&profile.api, |m| &m.api).clone(),
                base_url: native.map_or(&profile.base_url, |m| &m.base_url).clone(),
                built_in: native.is_some(),
                reasoning: native.map_or(model.reasoning, |m| m.reasoning),
                context_window: model.context_window.or_else(|| native.and_then(|m| m.context_window)),
                max_tokens: model.max_tokens.or_else(|| native.and_then(|m| m.max_tokens)),
            });
        }
    }
    saved
}

pub fn save_global_model_configuration(
    app: &AppHandle,
    settings: &AppSettings,
    api_keys: &BTreeMap<String, String>,
) -> Result<(), String> {
    let agent_dir = storage::app_data_root(app)?;
    let catalog = if settings.providers.iter().any(|p| !p.base_url.is_empty()) {
        builtin_models(&resolve_pi_root(app)?)?
    } else {
        ModelCatalog::new()
    };
    write_model_config(&agent_dir, &settings.providers, &catalog)?;
    for (provider, api_key) in api_keys {
        if !api_key.trim().is_empty() {
            storage::save_api_key(app, provider, api_key)?;
        }
    }
    storage::save_pi_defaults(
        app,
        storage::credential_provider(settings),
        &settings.model,
        &settings.thinking_level,
    )
}

pub(crate) struct PreparedPrompt {
    pub conversation: Conversation,
    pub command: Value,
    pub retry: RetryConfiguration,
}

pub(crate) fn prepare_message(app: &AppHandle, mut request: SendMessageRequest) -> Result<PreparedPrompt, String> {
    let text = request.text.trim().to_string();
    let attachments = normalize_attachments(&request.attachments)?;
    request.attachments = attachments.clone();
    let provider = request.provider.trim();
    let model = request.model.trim();
    if request.request_id.trim().is_empty() { return Err("请求 ID 不能为空".into()); }
    if text.is_empty() && attachments.is_empty() { return Err("消息或附件不能为空".into()); }
    if provider.is_empty() || model.is_empty() { return Err("请先配置 Provider 和 Model".into()); }
    let mut conversation = storage::load_conversation_unlocked(app, &request.conversation_id)?
        .ok_or("会话已不存在，请重新打开或新建对话")?;
    storage::ensure_conversation_idle(&conversation)?;
    crate::agents::ensure_snapshot(app, &mut conversation)?;
    let timestamp = storage::now_millis();
    conversation.messages.push(Message {
        id: storage::new_id("message"), role: "user".into(), content: text.clone(), created_at: timestamp,
        status: None, retry: None, thinking: None, duration_ms: None, activities: None, traces: None,
        attachments: (!attachments.is_empty()).then_some(attachments.clone()),
    });
    conversation.provider = provider.into();
    conversation.model = model.into();
    conversation.thinking_level = request.thinking_level.trim().into();
    conversation.permission_mode = normalize_permission_mode(&request.permission_mode).into();
    conversation.updated_at = timestamp;
    if conversation.title == "新对话" {
        conversation.title = if text.is_empty() { format!("附件：{}", attachments[0].name) } else { text.chars().take(24).collect() };
    }
    prepared_prompt(app, conversation, &text, &request)
}

pub(crate) fn prepare_retry(app: &AppHandle, request: RetryMessageRequest) -> Result<PreparedPrompt, String> {
    let mut conversation = storage::load_conversation_unlocked(app, &request.conversation_id)?.ok_or("找不到需要重试的对话")?;
    storage::ensure_conversation_idle(&conversation)?;
    let index = conversation.messages.iter().position(|message| message.id == request.error_message_id && message.role == "error")
        .ok_or("找不到需要重试的失败消息")?;
    if conversation.messages[index + 1..].iter().any(|message| matches!(message.role.as_str(), "user" | "assistant")) {
        return Err("只可重试最近失败的请求；较早问题请重新发送".into());
    }
    let retry = conversation.messages[index].retry.clone().ok_or("这条失败消息没有可重试配置")?;
    let user_message = conversation.messages[..index].iter().rev().find(|message| message.role == "user").cloned().ok_or("找不到原始用户消息")?;
    conversation.messages.remove(index);
    conversation.provider = retry.provider.clone();
    conversation.model = retry.model.clone();
    conversation.thinking_level = retry.thinking_level.clone();
    if retry.agent_snapshot.is_some() { conversation.agent_snapshot = retry.agent_snapshot.clone(); }
    let text = user_message.content.trim().to_string();
    let prompt = SendMessageRequest {
        request_id: request.request_id, conversation_id: request.conversation_id, text: text.clone(),
        provider: retry.provider, model: retry.model, base_url: retry.base_url, api: retry.api, thinking_level: retry.thinking_level,
        permission_mode: conversation.permission_mode.clone(), permission_timeout_ms: storage::load_settings(app)?.permission_timeout_ms,
        attachments: user_message.attachments.unwrap_or_default(),
    };
    if text.is_empty() && prompt.attachments.is_empty() { return Err("原始消息和附件为空，无法重试".into()); }
    prepared_prompt(app, conversation, &text, &prompt)
}

fn prepared_prompt(app: &AppHandle, conversation: Conversation, text: &str, request: &SendMessageRequest) -> Result<PreparedPrompt, String> {
    let command = serde_json::json!({
        "type": "prompt", "conversationStart": conversation.messages.len() <= 1,
        "conversationId": conversation.id, "requestId": request.request_id, "message": text,
        "provider": request.provider, "model": request.model, "baseUrl": request.base_url, "api": request.api,
        "thinkingLevel": request.thinking_level, "permissionMode": conversation.permission_mode,
        "permissionTimeoutMs": request.permission_timeout_ms, "workspacePath": conversation.workspace_path,
        "runtimeConfiguration": conversation.agent_snapshot.as_ref().map(|snapshot| &snapshot.configuration),
        "agentInfo": conversation.agent_snapshot.as_ref().map(|snapshot| serde_json::json!({ "profileId": snapshot.profile_id, "name": snapshot.name, "revision": snapshot.revision })),
        "delegationProfiles": crate::agents::delegation_snapshots(app, conversation.agent_snapshot.as_ref())?,
        "attachments": request.attachments,
    });
    let retry = RetryConfiguration {
        provider: request.provider.trim().into(), model: request.model.trim().into(), base_url: request.base_url.trim().into(),
        api: request.api.trim().into(), thinking_level: request.thinking_level.trim().into(), agent_snapshot: conversation.agent_snapshot.clone(),
    };
    Ok(PreparedPrompt { conversation, command, retry })
}

pub(crate) fn error_message(content: String, retry: Option<RetryConfiguration>) -> Message {
    Message { id: storage::new_id("message"), role: "error".into(), content, created_at: storage::now_millis(), status: None,
        retry, thinking: None, duration_ms: None, activities: None, traces: None, attachments: None }
}

pub fn prepare_session(
    app: &AppHandle,
    manager: &TaoRuntimeManager,
    request: PrepareSessionRequest,
) -> Result<(), String> {
    let provider = request.provider.trim();
    let model = request.model.trim();
    if request.conversation_id.trim().is_empty() || provider.is_empty() || model.is_empty() {
        return Err("会话预热参数不完整".to_string());
    }
    let mut conversation = storage::load_conversation_if_exists(app, &request.conversation_id)?
        .unwrap_or_else(|| {
            let mut conversation =
                storage::new_conversation(provider, model, &request.thinking_level);
            conversation.id = request.conversation_id.clone();
            conversation
        });
    crate::agents::ensure_snapshot(app, &mut conversation)?;
    let rpc_request = SendMessageRequest {
        request_id: storage::new_id("prepare"),
        conversation_id: request.conversation_id,
        text: String::new(),
        provider: provider.to_string(),
        model: model.to_string(),
        base_url: request.base_url,
        api: request.api,
        thinking_level: request.thinking_level.clone(),
        permission_mode: request.permission_mode.clone(),
        permission_timeout_ms: request.permission_timeout_ms,
        attachments: Vec::new(),
    };
    let _ = manager.request(
        app,
        serde_json::json!({
            "type": "prepare_session",
            "conversationId": conversation.id,
            "requestId": rpc_request.request_id,
            "provider": rpc_request.provider,
            "model": rpc_request.model,
            "baseUrl": rpc_request.base_url,
            "api": rpc_request.api,
            "thinkingLevel": rpc_request.thinking_level,
            "permissionMode": conversation.permission_mode.clone(),
            "permissionTimeoutMs": rpc_request.permission_timeout_ms,
            "workspacePath": conversation.workspace_path,
            "runtimeConfiguration": conversation.agent_snapshot.as_ref().map(|snapshot| &snapshot.configuration),
            "agentInfo": conversation.agent_snapshot.as_ref().map(|snapshot| serde_json::json!({ "profileId": snapshot.profile_id, "name": snapshot.name, "revision": snapshot.revision })),
            "delegationProfiles": crate::agents::delegation_snapshots(app, conversation.agent_snapshot.as_ref())?,
            "attachments": rpc_request.attachments,
        }),
        Duration::from_secs(120),
    )?;
    Ok(())
}

pub(crate) fn parse_prompt_messages(response: &Value) -> Result<Vec<Message>, String> {
    let values = response
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| "Tao Runtime 没有返回消息".to_string())?;
    let mut messages = Vec::new();
    for value in values {
        let Some(role) = value.get("role").and_then(Value::as_str) else {
            continue;
        };
        let Some(content) = value.get("content").and_then(Value::as_str) else {
            continue;
        };
        messages.push(Message {
            id: storage::new_id("message"),
            role: role.to_string(),
            content: content.to_string(),
            created_at: storage::now_millis(),
            status: value.get("status").and_then(Value::as_str).map(str::to_string),
            retry: None,
            thinking: value
                .get("thinking")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|thinking| !thinking.trim().is_empty()),
            duration_ms: value.get("durationMs").and_then(Value::as_u64),
            activities: value
                .get("activities")
                .and_then(|activities| serde_json::from_value::<Vec<ActivityItem>>(activities.clone()).ok())
                .filter(|activities| !activities.is_empty()),
            traces: value
                .get("traces")
                .and_then(|traces| serde_json::from_value::<Vec<TraceItem>>(traces.clone()).ok())
                .filter(|traces| !traces.is_empty()),
            attachments: value
                .get("attachments")
                .and_then(|attachments| serde_json::from_value::<Vec<AttachmentReference>>(attachments.clone()).ok())
                .filter(|attachments| !attachments.is_empty()),
        });
    }
    if !messages.iter().any(|message| message.role == "assistant") {
        return Err("Tao Runtime 没有返回回答".to_string());
    }
    Ok(messages)
}

fn normalize_permission_mode(mode: &str) -> &str {
    match mode.trim() {
        "full_access" => "full_access",
        _ => "ask",
    }
}

#[cfg(any())]
fn ensure_rpc_process(
    app: &AppHandle,
    manager: &PiManager,
    conversation: &Conversation,
    request: &SendMessageRequest,
) -> Result<(Arc<PiRpcProcess>, bool), String> {
    let fingerprint = configuration_fingerprint(request);
    let (process, reused) = {
        let mut sessions = manager
            .sessions
            .lock()
            .map_err(|_| "当前会话的 Pi 进程状态损坏".to_string())?;
        let process_matches = if let Some(process) = sessions.get(&conversation.id) {
            process.configuration_fingerprint == fingerprint && process.is_running()?
        } else {
            false
        };
        if process_matches {
            (
                sessions
                    .get(&conversation.id)
                    .cloned()
                    .ok_or_else(|| "Pi 进程状态丢失".to_string())?,
                true,
            )
        } else {
            if let Some(process) = sessions.remove(&conversation.id) {
                process.stop();
            }
            let process = Arc::new(start_rpc_process(app, conversation, request, fingerprint)?);
            sessions.insert(conversation.id.clone(), Arc::clone(&process));
            (process, false)
        }
    };
    ensure_process_ready(&process)?;
    Ok((process, reused))
}

#[cfg(any())]
fn start_rpc_process(
    app: &AppHandle,
    conversation: &Conversation,
    request: &SendMessageRequest,
    fingerprint: u64,
) -> Result<PiRpcProcess, String> {
    let pi_root = resolve_pi_root(app)?;
    let tsx_cli = pi_root.join(TSX_ENTRY);
    let pi_cli = pi_root.join(PI_CLI_ENTRY);
    if !tsx_cli.is_file() {
        return Err(format!(
            "Pi 依赖未安装：缺少 {}。请在 vendor\\pi 中执行 npm.cmd install --ignore-scripts",
            tsx_cli.display()
        ));
    }
    if !pi_cli.is_file() {
        return Err(format!("找不到 Pi CLI：{}", pi_cli.display()));
    }

    let agent_dir = storage::app_data_root(app)?;
    let sessions_dir = agent_dir.join("sessions");
    fs::create_dir_all(&sessions_dir).map_err(|error| format!("无法创建 Pi 会话目录：{error}"))?;
    let session_file = sessions_dir.join(format!("{}.jsonl", conversation.id));

    let effective_provider = request.provider.trim();

    let mut command = Command::new("node.exe");
    command
        .arg(TSX_ENTRY)
        .arg(PI_CLI_ENTRY)
        .arg("--mode")
        .arg("rpc")
        .arg("--session")
        .arg(&session_file)
        .arg("--provider")
        .arg(effective_provider)
        .arg("--model")
        .arg(request.model.trim())
        .arg("--thinking")
        .arg(request.thinking_level.trim())
        .arg("--no-extensions")
        .arg("--no-skills")
        .arg("--no-prompt-templates")
        .arg("--no-context-files")
        .arg("--no-approve")
        .arg("--offline")
        .current_dir(&pi_root)
        .env("PI_CODING_AGENT_DIR", &agent_dir)
        .env("NO_COLOR", "1")
        .env("FORCE_COLOR", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let runtime_configuration = storage::load_runtime_configuration(app)?;
    if runtime_configuration.enabled {
        let system_prompt = runtime_configuration.system_prompt.trim();
        if !system_prompt.is_empty() {
            if runtime_configuration.system_prompt_mode == "replace" {
                command.arg("--system-prompt").arg(system_prompt);
            } else {
                command.arg("--append-system-prompt").arg(system_prompt);
            }
        }
        let conversation_prompt = runtime_configuration.conversation_prompt.trim();
        if !conversation_prompt.is_empty() {
            command
                .arg("--append-system-prompt")
                .arg(conversation_prompt);
        }
    }

    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);

    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 Pi：{error}。请确认 node.exe 已加入 PATH"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法连接 Pi 标准输入".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法连接 Pi 标准输出".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "无法连接 Pi 错误输出".to_string())?;

    let (stdout_sender, stdout_lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match line {
                Ok(line) => {
                    if stdout_sender.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let stderr_lines = Arc::new(Mutex::new(VecDeque::new()));
    let stderr_target = Arc::clone(&stderr_lines);
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Ok(mut lines) = stderr_target.lock() {
                lines.push_back(line);
                while lines.len() > 40 {
                    lines.pop_front();
                }
            }
        }
    });

    Ok(PiRpcProcess {
        child: Mutex::new(child),
        stdin: Mutex::new(stdin),
        stdout_lines: Mutex::new(stdout_lines),
        stderr_lines,
        ready: Mutex::new(false),
        configuration_fingerprint: fingerprint,
    })
}

#[cfg(any())]
fn ensure_process_ready(process: &PiRpcProcess) -> Result<(), String> {
    let mut ready = process
        .ready
        .lock()
        .map_err(|_| "Pi 就绪状态损坏".to_string())?;
    if *ready {
        return Ok(());
    }
    let request_id = storage::new_id("state");
    process.send_command(&serde_json::json!({
        "id": request_id,
        "type": "get_state",
    }))?;
    let started = Instant::now();
    let stdout_lines = process
        .stdout_lines
        .lock()
        .map_err(|_| "Pi 输出通道状态损坏".to_string())?;
    loop {
        if started.elapsed() > Duration::from_secs(60) {
            return Err("Pi 启动超时（60 秒）".to_string());
        }
        let line = match stdout_lines.recv_timeout(Duration::from_millis(250)) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => {
                if !process.is_running()? {
                    let detail = process.stderr_summary();
                    return Err(if detail.trim().is_empty() {
                        "Pi 进程启动后立即退出".to_string()
                    } else {
                        format!("Pi 进程启动失败：{detail}")
                    });
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("Pi 输出通道已关闭".to_string());
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let event: Value = serde_json::from_str(line.trim_end_matches('\r'))
            .map_err(|error| format!("Pi 启动返回了无效 JSON：{error}"))?;
        if event.get("type").and_then(Value::as_str) != Some("response")
            || event.get("id").and_then(Value::as_str) != Some(request_id.as_str())
        {
            continue;
        }
        if event.get("success").and_then(Value::as_bool) != Some(true) {
            return Err(event
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Pi 未能完成启动检查")
                .to_string());
        }
        *ready = true;
        return Ok(());
    }
}

#[cfg(any())]
fn run_rpc_prompt(
    app: &AppHandle,
    request: &SendMessageRequest,
    process: &PiRpcProcess,
    text: &str,
) -> Result<PiPromptResult, String> {
    let command = serde_json::json!({
        "id": request.request_id,
        "type": "prompt",
        "message": text,
    });
    process.send_command(&command)?;
    emit_stream(app, request, "status", Some("正在等待模型响应…".to_string()));

    let started = Instant::now();
    let mut first_output_emitted = false;
    let stdout_lines = process
        .stdout_lines
        .lock()
        .map_err(|_| "Pi 输出通道状态损坏".to_string())?;
    let mut messages = Vec::new();
    let mut current_answer = String::new();
    let mut assistant_error = None;
    let mut initial_user_seen = false;
    let mut aborted = false;
    let mut assistant_turns = 0_u32;

    loop {
        if started.elapsed() > RPC_RESPONSE_TIMEOUT {
            return Err("等待 Pi 响应超时（30 分钟）".to_string());
        }

        let line = match stdout_lines.recv_timeout(Duration::from_millis(250)) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => {
                if !process.is_running()? {
                    let detail = process.stderr_summary();
                    return Err(if detail.trim().is_empty() {
                        "Pi 进程已意外退出".to_string()
                    } else {
                        format!("Pi 进程已退出：{detail}")
                    });
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                let detail = process.stderr_summary();
                return Err(if detail.trim().is_empty() {
                    "Pi 输出通道已关闭".to_string()
                } else {
                    format!("Pi 输出通道已关闭：{detail}")
                });
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let event: Value = serde_json::from_str(line.trim_end_matches('\r'))
            .map_err(|error| format!("Pi RPC 返回了无效 JSON：{error}\n{line}"))?;
        match event.get("type").and_then(Value::as_str) {
            Some("response")
                if event.get("id").and_then(Value::as_str) == Some(request.request_id.as_str())
                    && event.get("success").and_then(Value::as_bool) == Some(false) =>
            {
                return Err(event
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Pi 拒绝了请求")
                    .to_string());
            }
            Some("response") if event.get("success").and_then(Value::as_bool) == Some(false) => {
                emit_stream(
                    app,
                    request,
                    "queue_error",
                    Some(
                        event
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("Pi 拒绝了追加消息")
                            .to_string(),
                    ),
                );
            }
            Some("message_start") => {
                if event["message"].get("role").and_then(Value::as_str) == Some("assistant") {
                    current_answer.clear();
                    if assistant_turns > 0 {
                        emit_stream(app, request, "turn_start", None);
                    }
                    assistant_turns += 1;
                }
            }
            Some("message_update") => {
                let delta = &event["assistantMessageEvent"];
                let Some(text_delta) = delta.get("delta").and_then(Value::as_str) else {
                    continue;
                };
                let delta_type = delta.get("type").and_then(Value::as_str);
                if matches!(delta_type, Some("thinking_delta" | "text_delta"))
                    && !first_output_emitted
                {
                    first_output_emitted = true;
                    emit_timing(app, request, "first_output", started.elapsed());
                }
                match delta_type {
                    Some("thinking_delta") => {
                        emit_stream(app, request, "thinking_delta", Some(text_delta.to_string()));
                    }
                    Some("text_delta") => {
                        current_answer.push_str(text_delta);
                        emit_stream(app, request, "text_delta", Some(text_delta.to_string()));
                    }
                    _ => {}
                }
            }
            Some("message_end") => {
                let message = &event["message"];
                match message.get("role").and_then(Value::as_str) {
                    Some("user") => {
                        if initial_user_seen {
                            let content = extract_message_text(message);
                            if !content.trim().is_empty() {
                                messages.push(Message {
                                    id: storage::new_id("message"),
                                    role: "user".to_string(),
                                    content,
                                    created_at: storage::now_millis(),
                                    status: None,
                                });
                            }
                        } else {
                            initial_user_seen = true;
                        }
                    }
                    Some("assistant") => {
                        let stop_reason = message.get("stopReason").and_then(Value::as_str);
                        if stop_reason == Some("error") {
                            assistant_error = message
                                .get("errorMessage")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            continue;
                        }
                        if stop_reason == Some("aborted") {
                            aborted = true;
                        }
                        let authoritative = extract_message_text(message);
                        let content = if authoritative.is_empty() {
                            current_answer.clone()
                        } else {
                            authoritative
                        };
                        if !content.trim().is_empty() || stop_reason == Some("aborted") {
                            messages.push(Message {
                                id: storage::new_id("message"),
                                role: "assistant".to_string(),
                                content: if content.trim().is_empty() {
                                    "生成已停止，可以继续提问。".to_string()
                                } else {
                                    content
                                },
                                created_at: storage::now_millis(),
                                status: (stop_reason == Some("aborted")).then(|| "stopped".to_string()),
                            });
                        }
                        current_answer.clear();
                    }
                    _ => {}
                }
            }
            Some("queue_update") => {
                let steering = event
                    .get("steering")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let follow_up = event
                    .get("followUp")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                emit_stream(
                    app,
                    request,
                    "queue_update",
                    Some(format!("调整队列 {steering} · 后续队列 {follow_up}")),
                );
            }
            Some("agent_settled") => {
                if aborted {
                    emit_stream(app, request, "aborted", None);
                    emit_timing(app, request, "completed", started.elapsed());
                    return Ok(PiPromptResult { messages });
                }
                if !messages.iter().any(|message| message.role == "assistant") {
                    return Err(assistant_error.unwrap_or_else(|| "Pi 没有返回文本".to_string()));
                }
                emit_stream(app, request, "completed", None);
                emit_timing(app, request, "completed", started.elapsed());
                return Ok(PiPromptResult { messages });
            }
            _ => {}
        }
    }
}

#[cfg(any())]
fn emit_timing(
    app: &AppHandle,
    request: &SendMessageRequest,
    phase: &str,
    elapsed: Duration,
) {
    let event = match phase {
        "ready" => "ready",
        "first_output" => "first_output",
        "completed" => "completed",
        _ => phase,
    };
    emit_runtime_event(
        app,
        request,
        "metric",
        event,
        None,
        Some(elapsed.as_millis().min(u128::from(u64::MAX)) as u64),
    );
}

#[cfg(any())]
fn extract_message_text(message: &Value) -> String {
    if let Some(content) = message.get("content").and_then(Value::as_str) {
        return content.to_string();
    }
    message
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

#[cfg(any())]
fn emit_stream(app: &AppHandle, request: &SendMessageRequest, kind: &str, text: Option<String>) {
    let (category, event) = match kind {
        "status" => ("runtime", "status"),
        "thinking_delta" => ("message", "thinking_delta"),
        "text_delta" => ("message", "text_delta"),
        "turn_start" => ("turn", "started"),
        "queue_update" => ("queue", "updated"),
        "queue_error" => ("queue", "error"),
        "aborted" => ("turn", "aborted"),
        "completed" => ("turn", "completed"),
        "error" => ("error", "runtime"),
        _ => ("runtime", kind),
    };
    emit_runtime_event(app, request, category, event, text, None);
}

#[cfg(any())]
fn emit_runtime_event(
    app: &AppHandle,
    request: &SendMessageRequest,
    category: &str,
    event: &str,
    text: Option<String>,
    elapsed_ms: Option<u64>,
) {
    let _ = app.emit(
        "tao-runtime-event",
        TaoRuntimeEvent {
            version: 1,
            category: category.to_string(),
            event: event.to_string(),
            conversation_id: request.conversation_id.clone(),
            request_id: Some(request.request_id.clone()),
            text,
            elapsed_ms,
        },
    );
}

#[cfg(any())]
fn configuration_fingerprint(request: &SendMessageRequest) -> u64 {
    let mut hasher = DefaultHasher::new();
    request.provider.trim().hash(&mut hasher);
    request.model.trim().hash(&mut hasher);
    request.base_url.trim().hash(&mut hasher);
    request.api.trim().hash(&mut hasher);
    request.thinking_level.trim().hash(&mut hasher);
    hasher.finish()
}

fn resolve_pi_root(app: &AppHandle) -> Result<PathBuf, String> {
    let development_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../vendor/pi");
    if cfg!(debug_assertions) && development_root.join("packages/coding-agent/src/cli.ts").is_file() {
        return Ok(development_root);
    }

    let resource_root = app
        .path()
        .resource_dir()
        .map_err(|error| format!("无法定位应用资源目录：{error}"))?
        .join("pi");
    if resource_root.join("packages/coding-agent/src/cli.ts").is_file() {
        return Ok(resource_root);
    }

    Err("找不到 Tao 内核资源（vendor/pi）".to_string())
}

pub(crate) fn validate_base_url(value: &str) -> Result<String, String> {
    let value = value.trim().trim_end_matches('/');
    if value.is_empty() {
        return Err("请填写 Base URL，例如 https://example.com/v1".to_string());
    }
    let parsed = reqwest::Url::parse(value).map_err(|error| format!("Base URL 无效：{error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Base URL 只支持 http 或 https".to_string());
    }
    Ok(value.to_string())
}

fn write_model_config(
    agent_dir: &std::path::Path,
    providers: &[crate::models::ProviderProfile],
    catalog: &ModelCatalog,
) -> Result<(), String> {
    let mut provider_configs = serde_json::Map::new();
    for provider in providers {
        let base_url = provider.base_url.trim();
        if base_url.is_empty() {
            continue;
        }
        let base_url = validate_base_url(base_url)?;
        if !storage::valid_api(&provider.api) {
            return Err("API 协议无效".to_string());
        }
        let native_route = |model: &ModelInfo| {
            model.provider == provider.id && model.api == provider.api
                && model.base_url.trim_end_matches('/') == base_url
        };
        let uses_native_route = catalog.values().any(native_route);
        let models = provider
            .models
            .iter()
            // Pi's full native definition includes image input, thinking maps and compatibility flags.
            .filter(|model| !catalog.get(&(provider.id.clone(), model.id.clone())).is_some_and(native_route))
            .map(|model| {
                let mut definition = serde_json::json!({
                    "id": model.id,
                    "name": model.name,
                    "reasoning": model.reasoning,
                    "input": ["text"],
                });
                if uses_native_route {
                    definition["baseUrl"] = base_url.clone().into();
                }
                if let Some(context_window) = model.context_window {
                    definition["contextWindow"] = serde_json::json!(context_window);
                }
                if let Some(max_tokens) = model.max_tokens {
                    definition["maxTokens"] = serde_json::json!(max_tokens);
                }
                definition
            })
            .collect::<Vec<_>>();
        if uses_native_route && models.is_empty() { continue; }
        let mut config = serde_json::json!({ "name": provider.name, "api": provider.api, "models": models });
        if !uses_native_route { config["baseUrl"] = base_url.into(); }
        provider_configs.insert(provider.id.clone(), config);
    }
    let config = serde_json::json!({ "providers": provider_configs });
    storage::write_json(&agent_dir.join("models.json"), &config, "自定义模型配置")
}

#[cfg(test)]
mod provider_tests {
    use super::*;
    use crate::models::ProviderProfile;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn serve_pages(pages: Vec<Value>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for page in pages {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut headers = String::new();
                let mut line = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; }
                    headers.push_str(&line);
                }
                requests.push(headers.to_ascii_lowercase());
                let body = page.to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            }
            requests
        });
        (base, server)
    }

    #[test]
    fn manual_reasoning_requires_unreported_capability_on_a_saved_compatible_route() {
        let directory = vec![
            parse_provider_model(&json!({"id":"unknown"})).unwrap(),
            parse_provider_model(&json!({"id":"explicit-no","reasoning":false})).unwrap(),
            parse_provider_model(&json!({"id":"explicit-yes","reasoning":true})).unwrap(),
        ];
        assert!(!directory[0].reasoning_declared);
        assert!(directory[1].reasoning_declared && !directory[1].reasoning);
        assert!(directory[2].reasoning_declared && directory[2].reasoning);
        let mut profile = ProviderProfile { id:"gateway".into(), name:"Gateway".into(),
            api:"openai-responses".into(), base_url:"https://example.test/v1".into(), models:directory };
        profile.models.push(serde_json::from_value(json!({"id":"legacy","name":"Legacy","reasoning":false})).unwrap());
        profile.models.push(serde_json::from_value(json!({"id":"legacy-yes","name":"Legacy yes","reasoning":true})).unwrap());
        let mut settings = AppSettings::default();
        settings.providers.push(profile);
        let persisted = serde_json::to_vec(&settings).unwrap();
        let mut restored: AppSettings = serde_json::from_slice(&persisted).unwrap();
        let catalog = builtin_models(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../vendor/pi")).unwrap();
        let result = manual_reasoning_models(&restored.providers, &catalog);
        assert_eq!(result.get("gateway").unwrap(), &["unknown", "legacy"]);
        restored.providers[0].api = "anthropic-messages".into();
        assert!(manual_reasoning_models(&restored.providers, &catalog).is_empty());

        let native = catalog.values().find(|m| !m.reasoning && m.api == "openai-completions").unwrap();
        let mut same_id = ProviderProfile { id:native.provider.clone(), name:"Template".into(), api:native.api.clone(),
            base_url:native.base_url.clone(), models:vec![parse_provider_model(&json!({"id":native.id})).unwrap()] };
        assert!(manual_reasoning_models(std::slice::from_ref(&same_id), &catalog).is_empty());
        same_id.base_url = "https://separate-gateway.test/v1".into();
        assert_eq!(manual_reasoning_models(&[same_id], &catalog)[&native.provider], vec![native.id.clone()]);
    }

    #[test]
    fn native_model_discovery_uses_protocol_auth_and_paginates() {
        let (base, server) = serve_pages(vec![
            json!({"data":[{"id":"one","display_name":"First"}],"has_more":true,"last_id":"one"}),
            json!({"data":[{"id":"two","display_name":"Second"}],"has_more":false}),
        ]);
        let result = tauri::async_runtime::block_on(test_model_list("vendor", "Vendor", base, "anthropic-messages", "sample")).unwrap();
        assert_eq!(result.models.len(), 2);
        assert_eq!(result.models[1].name, "Second");
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("get /v1/models?") && requests[1].contains("after_id=one"));
        assert!(requests.iter().all(|r| r.contains("x-api-key: sample") && r.contains("anthropic-version: 2023-06-01") && !r.contains("authorization:")));

        let (base, server) = serve_pages(vec![
            json!({"models":[{"name":"models/embed","supportedGenerationMethods":["embedContent"]}],"nextPageToken":"page 2"}),
            json!({"models":[{"name":"models/gemini","displayName":"Gemini","supportedGenerationMethods":["generateContent"],
                    "thinking":true,"inputTokenLimit":1024,"outputTokenLimit":128}]}),
        ]);
        let result = tauri::async_runtime::block_on(test_model_list("vendor", "Vendor", format!("{base}/v1beta"), "google-generative-ai", "sample")).unwrap();
        let ids: Vec<_> = result.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gemini"]);
        assert_eq!(result.models[0].max_tokens, Some(128));
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("get /v1beta/models?") && requests[1].contains("pagetoken=page+2"));
        assert!(requests.iter().all(|r| r.contains("x-goog-api-key: sample") && !r.contains("authorization:")));
    }

    #[test]
    fn compatible_model_discovery_keeps_its_bearer_contract() {
        let (base, server) = serve_pages(vec![json!({"data":[{"id":"chat-model"},{"id":"other"},{"id":"third"}]})]);
        let result = tauri::async_runtime::block_on(test_model_list("custom", "Custom", format!("{base}/v1"), "openai-responses", "sample")).unwrap();
        assert_eq!(result.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["chat-model","other","third"]);
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("get /v1/models ") && requests[0].contains("authorization: bearer sample"));
    }

    #[test]
    fn successfully_fetching_an_empty_directory_returns_an_empty_list() {
        let (base, server) = serve_pages(vec![json!({"models":[]})]);
        let result = tauri::async_runtime::block_on(test_model_list("custom", "Custom", base, "google-generative-ai", "sample")).unwrap();
        assert!(result.models.is_empty());
        assert_eq!(server.join().unwrap().len(), 1);
    }

    #[test]
    fn native_defaults_survive_template_save_and_custom_routes_remain_separate() {
        let pi = Path::new(env!("CARGO_MANIFEST_DIR")).join("../vendor/pi");
        let catalog = builtin_models(&pi).unwrap();
        let native = catalog.values().find(|m| m.provider == "anthropic").unwrap();
        assert!(native.built_in && native.api == "anthropic-messages");
        let root = std::env::temp_dir().join(storage::new_id("tao-model-config-test"));
        let model = ProviderModel { id:native.id.clone(),name:native.name.clone(),reasoning:false,reasoning_declared:false,context_window:None,max_tokens:None };
        let mut profile = ProviderProfile { id:native.provider.clone(), name:"Anthropic".into(), api:native.api.clone(), base_url:native.base_url.clone(), models:vec![model] };
        let read = || serde_json::from_slice::<Value>(&fs::read(root.join("models.json")).unwrap()).unwrap();
        let visible = saved_models(std::slice::from_ref(&profile), &catalog);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, native.id);
        assert!(visible[0].built_in);
        assert!(saved_models(&[], &catalog).is_empty());
        write_model_config(&root, std::slice::from_ref(&profile), &catalog).unwrap();
        assert_eq!(read()["providers"], json!({}));
        profile.models.push(ProviderModel { id:"custom-id".into(), ..profile.models[0].clone() });
        write_model_config(&root, std::slice::from_ref(&profile), &catalog).unwrap();
        let stored = read();
        let saved = &stored["providers"]["anthropic"];
        assert!(saved.get("baseUrl").is_none());
        assert_eq!(saved["models"][0]["id"], "custom-id");
        assert_eq!(saved["models"][0]["baseUrl"], native.base_url);
        profile.base_url = "http://127.0.0.1:4500/gateway".into();
        let visible = saved_models(std::slice::from_ref(&profile), &catalog);
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().all(|m| !m.built_in && m.base_url == profile.base_url));
        write_model_config(&root, std::slice::from_ref(&profile), &catalog).unwrap();
        assert_eq!(read()["providers"]["anthropic"]["baseUrl"], profile.base_url);
        assert_ne!(native.base_url, profile.base_url);
        let templates = template_models(catalog);
        assert!(templates.iter().any(|m| m.provider == "google" && m.api == "google-generative-ai"));
        assert!(templates.iter().all(|m| m.built_in && !m.base_url.contains('{') && m.provider != "github-copilot" && storage::valid_api(&m.api)));
        fs::remove_dir_all(root).unwrap();
    }
}
