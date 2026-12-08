use crate::models::{
    AppSettings, AppState, Conversation, CustomToolConfiguration, Message, ProviderModel, ProviderProfile,
    RuntimeConfiguration,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

static ID_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static CONVERSATION_MUTATIONS: Mutex<()> = Mutex::new(());

// Short disk transactions only. Never hold this guard during model/tool calls.
pub(crate) fn conversation_guard() -> Result<MutexGuard<'static, ()>, String> {
    CONVERSATION_MUTATIONS.lock().map_err(|_| "会话保存状态不可用".to_string())
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn new_id(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}-{}",
        now_millis(),
        std::process::id(),
        ID_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

pub fn app_data_root(app: &AppHandle) -> Result<PathBuf, String> {
    let root = app
        .path()
        .home_dir()
        .map_err(|error| format!("无法定位用户目录：{error}"))?
        .join(".tao");
    fs::create_dir_all(&root).map_err(|error| format!("无法创建 Tao 数据目录：{error}"))?;
    migrate_data_layout(app, &root)?;
    Ok(root)
}

pub fn conversation_dir(app: &AppHandle, id: &str) -> Result<PathBuf, String> {
    validate_id(id)?;
    let directory = app_data_root(app)?.join("conversations").join(id);
    fs::create_dir_all(&directory).map_err(|error| format!("无法创建对话目录：{error}"))?;
    Ok(directory)
}

pub fn get_app_state(app: &AppHandle) -> Result<AppState, String> {
    let _guard = conversation_guard()?;
    let settings = load_settings(app)?;
    let agent_catalog = crate::agents::load(app)?;
    let (conversations, storage_warnings) = load_conversations_with_warnings(app)?;
    let provider_auth_configured = provider_auth_status(app, &settings)?;

    Ok(AppState {
        conversations,
        api_key_configured: provider_auth_configured
            .get(&settings.provider)
            .copied()
            .unwrap_or(false),
        provider_auth_configured,
        settings,
        runtime_configuration: crate::agents::snapshot(&agent_catalog, &agent_catalog.default_profile_id)?.configuration,
        agent_catalog,
        storage_warnings,
    })
}

pub(crate) fn load_runtime_configuration_at(root: &Path) -> Result<RuntimeConfiguration, String> {
    let path = root.join("runtime").join("profile.json");
    if !path.exists() {
        return Ok(RuntimeConfiguration::new_profile());
    }
    let content = fs::read_to_string(&path)
        .map_err(|error| format!("无法读取 Runtime 配置：{error}"))?;
    let configuration: RuntimeConfiguration =
        serde_json::from_str(&content).map_err(|error| format!("Runtime 配置损坏：{error}"))?;
    normalize_runtime_configuration(configuration)
}

pub fn save_runtime_configuration(
    app: &AppHandle,
    configuration: RuntimeConfiguration,
) -> Result<RuntimeConfiguration, String> {
    if !matches!(configuration.system_prompt_mode.as_str(), "append" | "replace") {
        return Err("系统提示词模式无效".to_string());
    }
    if configuration.system_prompt.len() > 100_000
        || configuration.conversation_prompt.len() > 100_000
    {
        return Err("提示词内容不能超过 100000 个字符".to_string());
    }
    let mut configuration = normalize_runtime_configuration(configuration)?;
    // An explicit save in this version is a user choice, including switching both tools off.
    configuration.web.defaults_version = configuration.web.defaults_version.max(crate::models::WebConfiguration::DEFAULTS_VERSION);
    let runtime_dir = app_data_root(app)?.join("runtime");
    fs::create_dir_all(&runtime_dir)
        .map_err(|error| format!("无法创建 Runtime 配置目录：{error}"))?;
    fs::create_dir_all(app_data_root(app)?.join("skills"))
        .map_err(|error| format!("无法创建 Tao Skills 目录：{error}"))?;
    write_json(&runtime_dir.join("profile.json"), &configuration, "Runtime 配置")?;
    Ok(configuration)
}

pub(crate) fn normalize_runtime_configuration(
    mut configuration: RuntimeConfiguration,
) -> Result<RuntimeConfiguration, String> {
    if configuration.mcp_servers.len() > 20 { return Err("MCP 服务最多配置 20 个".into()); }
    let mut mcp_ids = std::collections::HashSet::new();
    for server in &mut configuration.mcp_servers {
        server.name = server.name.trim().to_string();
        if server.id.is_empty() || server.id.len() > 64 || !server.id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) || !mcp_ids.insert(server.id.clone())
            || server.name.is_empty() || server.name.chars().count() > 100 { return Err("MCP 服务 ID 或名称无效/重复".into()); }
        let endpoint = server.url.trim();
        let url = tauri::Url::parse(endpoint).map_err(|_| "MCP 接口地址无效")?;
        if endpoint.len() > 2048 || !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
            return Err("MCP 地址须为完整 HTTP/HTTPS 接口，不含登录凭据、查询参数或片段".into());
        }
        server.url = url.to_string();
        if !server.token_env.is_empty() && (server.token_env.len() > 80 || !server.token_env.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') || !server.token_env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
            return Err("MCP 凭据只填写环境变量名称".into());
        }
        if server.allowed_tools.len() > 100 || server.allowed_tools.iter().any(|name| name.is_empty() || name.len() > 128 || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))) { return Err("MCP 工具名称无效或超过 100 项".into()); }
        let mut seen = std::collections::HashSet::new();
        server.allowed_tools.retain(|name| seen.insert(name.clone()));
    }
    if !matches!(configuration.web.provider.as_str(), "mwmbl" | "brave" | "searxng") { return Err("搜索来源无效".into()); }
    let endpoint = configuration.web.searxng_url.trim();
    if !endpoint.is_empty() {
        let url = tauri::Url::parse(endpoint).map_err(|_| "SearXNG 搜索接口地址无效")?;
        if endpoint.len() > 2048 || !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
            return Err("SearXNG 地址须为完整 HTTP/HTTPS 接口地址，不含登录凭据、查询参数或片段".into());
        }
        configuration.web.searxng_url = url.to_string();
    } else {
        configuration.web.searxng_url.clear();
        if configuration.web.search_enabled && configuration.web.provider == "searxng" { return Err("请填写 SearXNG 搜索接口地址（含 /search）".into()); }
    }
    let key_env = &configuration.web.api_key_env;
    if configuration.enabled_skills.as_ref().is_some_and(|names| names.len() > 500 || names.iter().any(|name| name.is_empty() || name.len() > 64 || name.starts_with('-') || name.ends_with('-') || name.contains("--") || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))) {
        return Err("技能选择包含无效名称或超过 500 项".into());
    }
    if key_env.is_empty() || key_env.len() > 80 || !key_env.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !key_env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("搜索密钥请填写有效环境变量名称，不要填写密钥本身".into());
    }
    let execution = &configuration.execution;
    if !matches!(execution.backend.as_str(), "local" | "docker" | "windows") || !matches!(execution.file_scope.as_str(), "any" | "workspace")
        || !matches!(execution.workspace_access.as_str(), "read_write" | "read_only") || !matches!(execution.network.as_str(), "inherit" | "allow" | "deny")
        || execution.image.is_empty() || execution.image.len() > 200 || !execution.image.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !execution.image.chars().all(|c| c.is_ascii_alphanumeric() || "._/:@-".contains(c))
        || execution.allowed_hosts.len() > 64 || execution.allowed_env.len() > 64
        || execution.allowed_hosts.iter().any(|host| host.is_empty() || host.len() > 253
            || !host.starts_with(|c: char| c.is_ascii_alphanumeric()) || !host.ends_with(|c: char| c.is_ascii_alphanumeric())
            || !host.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c)))
        || execution.allowed_env.iter().any(|name| name.is_empty() || name.len() > 80 || !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
        return Err("执行策略、域名或凭据变量名单无效".into());
    }
    let compaction = &configuration.compaction;
    if execution.allowed_env.iter().any(|name| {
        let upper = name.to_ascii_uppercase();
        ["PATH", "PATHEXT", "SYSTEMROOT", "WINDIR", "COMSPEC", "TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "LANG", "LC_ALL", "TERM", "NODE_OPTIONS", "NODE_PATH", "BASH_ENV", "ENV", "SHELLOPTS", "TAO_HOME", "TAO_PI_ROOT", "TAO_NODE_PATH", "TAO_TOOL_INPUT_JSON", "TAO_SANDBOX_CHILD", "TAO_SANDBOX_WORKSPACE"].contains(&upper.as_str())
            || ["LD_", "DYLD_", "DOCKER_", "PI_"].iter().any(|prefix| upper.starts_with(prefix))
    }) { return Err("凭据变量名单不能覆盖平台或进程保留变量".into()); }
    if !matches!(compaction.mode.as_str(), "inherit" | "automatic" | "disabled") || !(256..=131072).contains(&compaction.reserve_tokens)
        || !(512..=131072).contains(&compaction.keep_recent_tokens) || compaction.instructions.len() > 16000 {
        return Err("上下文压缩策略无效".into());
    }
    let delegation = &configuration.delegation;
    if !(1..=4).contains(&delegation.max_concurrent) || !(1..=32).contains(&delegation.max_tasks)
        || !(1000..=1_200_000).contains(&delegation.timeout_ms) || !(1..=100).contains(&delegation.max_turns)
        || delegation.allowed_profile_ids.len() > 100
        || delegation.allowed_profile_ids.iter().any(|id| id.is_empty() || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))) {
        return Err("子代理的并发、任务数、时长、轮次或组合列表无效".into());
    }
    if !matches!(configuration.system_prompt_mode.as_str(), "append" | "replace") {
        return Err("系统提示词模式无效".to_string());
    }
    if !matches!(configuration.tool_mode.as_str(), "default" | "custom") {
        return Err("工具模式无效".to_string());
    }
    if configuration.system_prompt.len() > 100_000 || configuration.conversation_prompt.len() > 100_000 {
        return Err("提示词不能超过 100000 字节".into());
    }
    let mut tool_permissions = BTreeMap::new();
    for (tool, rule) in configuration.tool_permissions {
        if tool.is_empty() || !tool.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) || !matches!(rule.mode.as_str(), "inherit" | "ask" | "allow" | "deny") || !matches!(rule.path_scope.as_str(), "any" | "workspace") {
            return Err("工具权限规则无效".into());
        }
        if tool_permissions.insert(tool.to_ascii_lowercase(), rule).is_some() { return Err("工具权限规则重复".into()); }
    }

    let mut enabled_tools = Vec::new();
    for tool in configuration.enabled_tools {
        let tool = tool.trim().to_ascii_lowercase();
        if !matches!(
            tool.as_str(),
            "read" | "bash" | "edit" | "write" | "grep" | "find" | "ls"
        ) {
            continue;
        }
        if !enabled_tools.contains(&tool) {
            enabled_tools.push(tool);
        }
    }

    let mut custom_tools = Vec::new();
    for mut tool in configuration.custom_tools {
        if [&tool.command, &tool.arguments, &tool.headers, &tool.body_template, &tool.input_schema].iter().any(|value| value.len() > 100_000) { return Err("工具模板和 Schema 不能超过 100000 字节".into()); }
        tool.id = tool.id.trim().to_string();
        tool.name = tool.name.trim().to_ascii_lowercase();
        tool.label = tool.label.trim().to_string();
        tool.description = tool.description.trim().to_string();
        tool.kind = tool.kind.trim().to_ascii_lowercase();
        tool.permission_mode = tool.permission_mode.trim().to_ascii_lowercase();
        tool.command = tool.command.trim().to_string();
        tool.executable = tool.executable.trim().to_string();
        tool.method = tool.method.trim().to_ascii_uppercase();
        tool.url = tool.url.trim().to_string();
        tool.headers = tool.headers.trim().to_string();
        tool.body_template = tool.body_template.trim().to_string();
        tool.input_schema = tool.input_schema.trim().to_string();
        if tool.id.is_empty() {
            tool.id = tool.name.clone();
        }
        if tool.name.is_empty()
            || !tool
                .name
                .chars()
                .all(|value| value.is_ascii_alphanumeric() || matches!(value, '_' | '-'))
        {
            return Err("自定义工具名称只能使用字母、数字、下划线和连字符".to_string());
        }
        if !matches!(tool.kind.as_str(), "command" | "http" | "process") {
            return Err("自定义工具类型无效".to_string());
        }
        if !matches!(tool.permission_mode.as_str(), "ask" | "allow" | "deny") {
            return Err(format!("自定义工具 {} 的权限模式无效", tool.name));
        }
        if matches!(
            tool.name.as_str(),
            "read" | "bash" | "edit" | "write" | "grep" | "find" | "ls"
                | "spawn_agent" | "get_agent_status" | "wait_agent" | "cancel_agent" | "review_agent_task"
                | "read_tao_doc"
                | "list_agents" | "send_message" | "read_agent_messages" | "followup_task"
                | "create_task" | "list_tasks" | "claim_task" | "assign_task" | "retry_agent_task" | "cancel_task"
        ) {
            return Err(format!("自定义工具不能使用内置工具名称：{}", tool.name));
        }
        if (tool.name == "web_search" && configuration.web.search_enabled)
            || (tool.name == "web_fetch" && configuration.web.fetch_enabled) {
            return Err(format!("请先重命名同名自定义工具，再启用联网能力：{}", tool.name));
        }
        if matches!(tool.name.as_str(), "mcp_list_tools" | "mcp_call_tool") && configuration.mcp_servers.iter().any(|server| server.enabled) {
            return Err("请先重命名同名自定义工具，再启用 MCP".into());
        }
        if matches!(tool.name.as_str(), "list_installed_skills" | "inspect_github_skill" | "install_github_skill") && configuration.skill_install_enabled {
            return Err("请先重命名同名自定义工具，再启用对话技能管理".into());
        }
        if tool.description.len() > 2_000 {
            return Err("自定义工具描述不能超过 2000 个字符".to_string());
        }
        if tool.kind == "command" && tool.command.is_empty() {
            return Err(format!("自定义工具 {} 缺少命令模板", tool.name));
        }
        if tool.kind == "http" && tool.url.is_empty() {
            return Err(format!("自定义工具 {} 缺少 URL", tool.name));
        }
        if tool.kind == "process" && (tool.executable.trim().is_empty() || serde_json::from_str::<Vec<String>>(&tool.arguments).is_err()) {
            return Err(format!("工具 {} 需要可执行文件和 JSON 字符串参数数组", tool.name));
        }
        if !tool.headers.is_empty() && serde_json::from_str::<BTreeMap<String, String>>(&tool.headers).is_err() {
            return Err(format!("工具 {} 的请求头必须是 JSON 字符串对象", tool.name));
        }
        if tool.kind == "http" && !matches!(tool.method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS") {
            return Err("HTTP 方法无效".into());
        }
        tool.timeout_ms = tool.timeout_ms.clamp(1000, 120_000);
        tool.allowed_hosts = tool.allowed_hosts.iter().map(|host| host.trim().to_ascii_lowercase()).filter(|host| !host.is_empty()).collect();
        if tool.allowed_hosts.iter().any(|host| host.contains('/') || host.contains(':') || host.contains('*') || host.chars().any(char::is_whitespace)) {
            return Err("HTTP 允许域名填写完整主机名，不含协议、端口、路径或通配符".into());
        }
        if !tool.input_schema.is_empty() {
            let schema: serde_json::Value = serde_json::from_str(&tool.input_schema)
                .map_err(|_| format!("自定义工具 {} 的输入 Schema 不是有效 JSON", tool.name))?;
            if !schema.is_object() || schema.get("type").and_then(serde_json::Value::as_str) != Some("object") {
                return Err(format!("自定义工具 {} 的输入 Schema 必须是 object", tool.name));
            }
        }
        if custom_tools.iter().any(|item: &CustomToolConfiguration| item.name == tool.name) {
            return Err(format!("自定义工具名称重复：{}", tool.name));
        }
        custom_tools.push(tool);
    }

    Ok(RuntimeConfiguration {
        enabled: configuration.enabled,
        system_prompt_mode: configuration.system_prompt_mode,
        system_prompt: configuration.system_prompt.trim().to_string(),
        conversation_prompt: configuration.conversation_prompt.trim().to_string(),
        tool_mode: configuration.tool_mode,
        enabled_tools,
        skills_enabled: configuration.skills_enabled,
        skill_install_enabled: configuration.skill_install_enabled,
        enabled_skills: configuration.enabled_skills,
        extensions_enabled: configuration.extensions_enabled,
        custom_tools,
        tool_permissions,
        delegation: configuration.delegation,
        execution: configuration.execution,
        compaction: configuration.compaction,
        web: configuration.web,
        mcp_servers: configuration.mcp_servers,
    })
}

pub fn create_conversation(app: &AppHandle) -> Result<Conversation, String> {
    create_conversation_with_workspace(app, None, None)
}

pub fn create_conversation_with_workspace(
    app: &AppHandle,
    workspace_path: Option<&str>,
    workspace_name: Option<&str>,
) -> Result<Conversation, String> {
    let _guard = conversation_guard()?;
    let settings = load_settings(app)?;
    let mut conversation = new_conversation(
        &settings.provider,
        &settings.model,
        &settings.thinking_level,
    );
    if let Some(workspace_path) = workspace_path {
        conversation.workspace_path = normalize_workspace_path(workspace_path)?;
        conversation.workspace_name = workspace_name.unwrap_or_default().trim().to_string();
    }
    crate::agents::ensure_snapshot(app, &mut conversation)?;
    if let Some(defaults) = conversation.agent_snapshot.as_ref().and_then(|snapshot| snapshot.default_model.as_ref()) {
        conversation.provider = defaults.provider.clone();
        conversation.model = defaults.model.clone();
        conversation.thinking_level = defaults.thinking_level.clone();
    }
    write_conversation(app, &conversation)?;
    Ok(conversation)
}

pub fn new_conversation(provider: &str, model: &str, thinking_level: &str) -> Conversation {
    let timestamp = now_millis();
    Conversation {
        id: new_id("chat"),
        title: "新对话".to_string(),
        provider: provider.to_string(),
        model: model.to_string(),
        thinking_level: thinking_level.to_string(),
        permission_mode: "ask".to_string(),
        created_at: timestamp,
        updated_at: timestamp,
        pinned: false,
        workspace_path: String::new(),
        workspace_name: String::new(),
        messages: Vec::new(),
        agent_snapshot: None,
        prompt_runs: Vec::new(),
    }
}

pub fn load_conversation_if_exists(
    app: &AppHandle,
    id: &str,
) -> Result<Option<Conversation>, String> {
    let _guard = conversation_guard()?;
    load_conversation_unlocked(app, id)
}

pub(crate) fn load_conversation_unlocked(
    app: &AppHandle,
    id: &str,
) -> Result<Option<Conversation>, String> {
    let path = conversation_dir(app, id)?.join("conversation.json");
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path).map_err(|error| format!("无法读取对话：{error}"))?;
    let mut conversation: Conversation = serde_json::from_str(&content).map_err(|error| format!("对话数据损坏：{error}"))?;
    if crate::agents::ensure_snapshot(app, &mut conversation)? { write_conversation(app, &conversation)?; }
    Ok(Some(conversation))
}

pub(crate) fn delete_conversation_unlocked(app: &AppHandle, id: &str) -> Result<(), String> {
    if let Some(conversation) = load_conversation_unlocked(app, id)? {
        ensure_conversation_idle(&conversation)?;
    }
    validate_id(id)?;
    let root = app_data_root(app)?;
    let conversation_root = root.join("conversations").join(id);
    let team_root = root.join("teams").join(id);
    let context_file = root.join("contexts").join(format!("{id}.json"));
    if context_file.exists() {
        fs::remove_file(&context_file).map_err(|error| format!("无法删除上下文快照：{error}"))?;
    }
    if team_root.exists() {
        fs::remove_dir_all(&team_root).map_err(|error| format!("无法删除子代理任务记录：{error}"))?;
    }
    if conversation_root.exists() {
        fs::remove_dir_all(&conversation_root)
            .map_err(|error| format!("无法删除对话：{error}"))?;
    }
    let session_file = root.join("sessions").join(format!("{id}.jsonl"));
    if session_file.exists() {
        fs::remove_file(&session_file)
            .map_err(|error| format!("无法删除 Pi 会话：{error}"))?;
    }
    Ok(())
}

pub fn write_conversation(app: &AppHandle, conversation: &Conversation) -> Result<(), String> {
    let path = conversation_dir(app, &conversation.id)?.join("conversation.json");
    write_json(&path, conversation, "对话")
}

pub(crate) fn ensure_conversation_idle(conversation: &Conversation) -> Result<(), String> {
    if conversation.prompt_runs.last().is_some_and(|run| run.state.blocks_submission()) {
        return Err("会话仍有任务或未保存结果，请先停止任务或重试保存".to_string());
    }
    Ok(())
}

pub fn set_conversation_pinned(
    app: &AppHandle,
    id: &str,
    pinned: bool,
) -> Result<Conversation, String> {
    let _guard = conversation_guard()?;
    let mut conversation = load_conversation_unlocked(app, id)?
        .ok_or_else(|| "空白草稿不需要置顶".to_string())?;
    conversation.pinned = pinned;
    write_conversation(app, &conversation)?;
    Ok(conversation)
}

pub fn set_conversation_workspace(
    app: &AppHandle,
    id: &str,
    workspace_path: &str,
) -> Result<Conversation, String> {
    let _guard = conversation_guard()?;
    validate_id(id)?;
    let mut conversation = match load_conversation_unlocked(app, id)? {
        Some(conversation) => conversation,
        None => {
            let settings = load_settings(app)?;
            let mut conversation = new_conversation(
                &settings.provider,
                &settings.model,
                &settings.thinking_level,
            );
            conversation.id = id.to_string();
            conversation
        }
    };
    ensure_conversation_idle(&conversation)?;
    conversation.workspace_path = normalize_workspace_path(workspace_path)?;
    if conversation.workspace_path.is_empty() {
        conversation.workspace_name.clear();
    }
    conversation.updated_at = now_millis();
    write_conversation(app, &conversation)?;
    Ok(conversation)
}

pub fn set_conversation_model(
    app: &AppHandle,
    id: &str,
    provider: &str,
    model: &str,
    thinking_level: &str,
) -> Result<Conversation, String> {
    let _guard = conversation_guard()?;
    validate_id(id)?;
    let provider = provider.trim();
    let model = model.trim();
    let thinking_level = thinking_level.trim();
    if provider.is_empty() || model.is_empty() {
        return Err("Provider 鍜?Model 涓嶈兘涓虹┖".to_string());
    }
    if !valid_thinking_level(thinking_level) {
        return Err("invalid thinking level".to_string());
    }
    let mut conversation = load_conversation_unlocked(app, id)?
        .ok_or_else(|| "conversation not found".to_string())?;
    ensure_conversation_idle(&conversation)?;
    conversation.provider = provider.to_string();
    conversation.model = model.to_string();
    conversation.thinking_level = thinking_level.to_string();
    conversation.updated_at = now_millis();
    write_conversation(app, &conversation)?;
    Ok(conversation)
}

pub fn set_conversation_permission_mode(
    app: &AppHandle,
    id: &str,
    permission_mode: &str,
) -> Result<Conversation, String> {
    let _guard = conversation_guard()?;
    validate_id(id)?;
    let permission_mode = permission_mode.trim();
    if !valid_permission_mode(permission_mode) {
        return Err("invalid permission mode".to_string());
    }
    let mut conversation = load_conversation_unlocked(app, id)?
        .ok_or_else(|| "conversation not found".to_string())?;
    conversation.permission_mode = permission_mode.to_string();
    conversation.updated_at = now_millis();
    write_conversation(app, &conversation)?;
    Ok(conversation)
}

pub fn set_conversation_title(
    app: &AppHandle,
    id: &str,
    title: &str,
) -> Result<Conversation, String> {
    let _guard = conversation_guard()?;
    validate_id(id)?;
    let title = title.trim();
    if title.is_empty() {
        return Err("会话名称不能为空".to_string());
    }
    if title.chars().count() > 200 {
        return Err("会话名称不能超过 200 个字符".to_string());
    }
    let mut conversation = load_conversation_unlocked(app, id)?
        .ok_or_else(|| "会话不存在".to_string())?;
    conversation.title = title.to_string();
    conversation.updated_at = now_millis();
    write_conversation(app, &conversation)?;
    Ok(conversation)
}

pub fn rename_workspace(
    app: &AppHandle,
    workspace_path: &str,
    workspace_name: &str,
) -> Result<Vec<Conversation>, String> {
    let _guard = conversation_guard()?;
    let canonical = normalize_workspace_path(workspace_path)?;
    if canonical.is_empty() {
        return Err("未选择工作区，无法重命名".to_string());
    }
    let name = workspace_name.trim();
    if name.is_empty() {
        return Err("工作区名称不能为空".to_string());
    }
    if name.chars().count() > 200 {
        return Err("工作区名称不能超过 200 个字符".to_string());
    }
    let mut conversations = load_conversations(app)?;
    for conversation in &mut conversations {
        if conversation.workspace_path == canonical {
            conversation.workspace_name = name.to_string();
            conversation.updated_at = now_millis();
            write_conversation(app, conversation)?;
        }
    }
    Ok(conversations)
}

pub fn save_settings(app: &AppHandle, settings: AppSettings) -> Result<AppSettings, String> {
    let settings = normalize_settings(settings, false)?;
    for profile in &settings.providers {
        if !profile.base_url.is_empty() {
            crate::pi::validate_base_url(&profile.base_url)?;
        }
    }
    let path = app_data_root(app)?.join("tao.json");
    write_json(&path, &settings, "设置")?;
    Ok(settings)
}

pub fn normalize_workspace_path(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(String::new());
    }
    let path = PathBuf::from(value);
    if !path.is_dir() {
        return Err(format!("工作区目录不存在：{}", path.display()));
    }
    let canonical = fs::canonicalize(&path)
        .map_err(|error| format!("无法解析工作区目录：{error}"))?;
    Ok(canonical.to_string_lossy().into_owned())
}

pub fn save_api_key(app: &AppHandle, provider: &str, api_key: &str) -> Result<(), String> {
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return Ok(());
    }
    let path = app_data_root(app)?.join("auth.json");
    let mut auth = if path.exists() {
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("无法读取 Pi 认证配置：{error}"))?;
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&content)
            .map_err(|error| format!("Pi 认证配置损坏：{error}"))?
    } else {
        serde_json::Map::new()
    };
    auth.insert(
        provider.to_string(),
        serde_json::json!({ "type": "api_key", "key": api_key }),
    );
    write_json(&path, &auth, "Pi 认证配置")
}

pub fn save_pi_defaults(
    app: &AppHandle,
    provider: &str,
    model: &str,
    thinking_level: &str,
) -> Result<(), String> {
    let path = app_data_root(app)?.join("settings.json");
    let mut settings = if path.exists() {
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("无法读取 Pi 设置：{error}"))?;
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&content)
            .map_err(|error| format!("Pi 设置损坏：{error}"))?
    } else {
        serde_json::Map::new()
    };
    settings.insert("defaultProvider".to_string(), provider.into());
    settings.insert("defaultModel".to_string(), model.into());
    settings.insert("defaultThinkingLevel".to_string(), thinking_level.into());
    write_json(&path, &settings, "Pi 设置")
}

pub fn has_api_key(app: &AppHandle, provider: &str) -> Result<bool, String> {
    Ok(load_api_key(app, provider)?.is_some())
}

pub fn load_api_key(app: &AppHandle, provider: &str) -> Result<Option<String>, String> {
    load_api_key_at(&app_data_root(app)?, provider)
}

fn load_api_key_at(root: &Path, provider: &str) -> Result<Option<String>, String> {
    let path = root.join("auth.json");
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path)
        .map_err(|error| format!("无法读取 Pi 认证配置：{error}"))?;
    let auth: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| format!("Pi 认证配置损坏：{error}"))?;
    Ok(auth
        .get(provider)
        .and_then(|credential| credential.get("key"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string))
}

pub fn credential_provider(settings: &AppSettings) -> &str {
    settings.provider.as_str()
}

pub fn load_settings(app: &AppHandle) -> Result<AppSettings, String> {
    load_settings_at(&app_data_root(app)?)
}

fn load_settings_at(root: &Path) -> Result<AppSettings, String> {
    let path = root.join("tao.json");
    let (mut settings, legacy) = if path.exists() {
        let content = fs::read_to_string(path).map_err(|error| format!("无法读取设置：{error}"))?;
        let raw: serde_json::Value = serde_json::from_str(&content)
            .map_err(|error| format!("设置数据损坏：{error}"))?;
        let legacy = raw.get("providers").is_none();
        (serde_json::from_value(raw).map_err(|error| format!("设置数据损坏：{error}"))?, legacy)
    } else {
        (AppSettings::default(), true)
    };
    // Previously the settings form could persist arbitrary secondary-provider
    // protocols. Its reader treated them as OpenAI-compatible. Keep this
    // conversion on historical reads only; new submissions are validated.
    for profile in &mut settings.providers {
        if !valid_api(profile.api.trim()) {
            profile.api = "openai-completions".into();
        }
    }
    // Old versions could store only a credential and the built-in default pair.
    // A saved empty list is explicit, even if an unused credential still exists.
    let defaults = AppSettings::default();
    let migrate_default_profile = legacy && (settings.provider.trim() != defaults.provider
        || settings.model.trim() != defaults.model || !settings.base_url.trim().is_empty()
        || settings.api.trim() != defaults.api || load_api_key_at(root, &settings.provider)?.is_some());
    normalize_settings(settings, migrate_default_profile)
}

fn normalize_settings(mut settings: AppSettings, migrate_default_profile: bool) -> Result<AppSettings, String> {
    settings.provider = settings.provider.trim().to_string();
    settings.model = settings.model.trim().to_string();
    settings.base_url = settings
        .base_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    settings.api = settings.api.trim().to_string();
    settings.thinking_level = settings.thinking_level.trim().to_string();
    settings.permission_timeout_ms =
        normalize_permission_timeout_ms(settings.permission_timeout_ms);
    settings.accent_color = settings.accent_color.trim().to_ascii_lowercase();
    settings.theme = settings.theme.trim().to_ascii_lowercase();

    if migrate_default_profile && (settings.provider.is_empty() || settings.model.is_empty()) {
        return Err("Provider 和 Model 不能为空".to_string());
    }
    if !valid_api(settings.api.as_str()) {
        return Err("API 协议无效".to_string());
    }
    if !valid_thinking_level(settings.thinking_level.as_str()) {
        return Err("思考模式无效".to_string());
    }
    if !valid_accent_color(settings.accent_color.as_str()) {
        return Err("外观强调色无效".to_string());
    }
    if !valid_theme(settings.theme.as_str()) {
        return Err("界面主题无效".to_string());
    }

    let mut profiles = Vec::new();
    let defaults = AppSettings::default();
    for profile in settings.providers {
        let Some(profile) = normalize_provider_profile(profile)? else {
            continue;
        };
        if profiles.iter().any(|item: &ProviderProfile| item.id == profile.id) {
            continue;
        }
        profiles.push(profile);
    }

    if migrate_default_profile && profiles.is_empty() {
        profiles.push(ProviderProfile {
            id: settings.provider.clone(),
            name: settings.provider.clone(),
            base_url: settings.base_url.clone(),
            api: settings.api.clone(),
            models: vec![default_provider_model(&settings.model)],
        });
    }
    let ready = profiles.iter().filter_map(|profile| profile.models.first().map(|model| (profile, model)));
    let active = ready.clone().find(|(profile, _)| profile.id == settings.provider)
        .or_else(|| ready.into_iter().next());
    if let Some((profile, first_model)) = active {
        let chosen = if profile.id == settings.provider && profile.models.iter().any(|model| model.id == settings.model) {
            settings.model.clone()
        } else {
            first_model.id.clone()
        };
        settings.provider = profile.id.clone();
        settings.model = chosen;
        settings.api = profile.api.clone();
        settings.base_url = profile.base_url.clone();
    } else {
        settings.provider = defaults.provider;
        settings.model = defaults.model;
        settings.api = defaults.api;
        settings.base_url = defaults.base_url;
    }

    settings.providers = profiles;
    Ok(settings)
}

fn normalize_provider_profile(mut profile: ProviderProfile) -> Result<Option<ProviderProfile>, String> {
    profile.id = profile.id.trim().to_string();
    if profile.id.is_empty() {
        return Ok(None);
    }
    profile.name = profile.name.trim().to_string();
    if profile.name.is_empty() {
        profile.name = profile.id.clone();
    }
    profile.base_url = profile
        .base_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    profile.api = profile.api.trim().to_string();
    if !valid_api(profile.api.as_str()) {
        return Err(format!("Provider {} 的 API 协议无效：{}", profile.id, profile.api));
    }
    profile.models = normalize_models(profile.models);
    Ok(Some(profile))
}

fn normalize_models(models: Vec<ProviderModel>) -> Vec<ProviderModel> {
    let mut normalized = Vec::new();
    for mut model in models {
        model.id = model.id.trim().to_string();
        if model.id.is_empty()
            || normalized
                .iter()
                .any(|item: &ProviderModel| item.id == model.id)
        {
            continue;
        }
        model.name = model.name.trim().to_string();
        if model.name.is_empty() {
            model.name = model.id.clone();
        }
        normalized.push(model);
    }
    normalized
}

fn default_provider_model(model: &str) -> ProviderModel {
    ProviderModel {
        id: model.to_string(),
        name: model.to_string(),
        reasoning: false,
        reasoning_declared: false,
        context_window: Some(128_000),
        max_tokens: Some(16_384),
    }
}

pub(crate) fn valid_api(api: &str) -> bool {
    matches!(api, "openai-completions" | "openai-responses" | "anthropic-messages" | "google-generative-ai")
}

pub(crate) fn valid_thinking_level(level: &str) -> bool {
    matches!(level, "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max")
}

fn valid_accent_color(color: &str) -> bool {
    matches!(color, "tao" | "developer" | "ocean" | "amber" | "graphite")
}

fn valid_theme(theme: &str) -> bool {
    matches!(theme, "light" | "dark" | "system")
}

pub fn provider_auth_status(
    app: &AppHandle,
    settings: &AppSettings,
) -> Result<BTreeMap<String, bool>, String> {
    let mut status = BTreeMap::new();
    for profile in &settings.providers {
        status.insert(profile.id.clone(), has_api_key(app, &profile.id)?);
    }
    Ok(status)
}

fn valid_permission_mode(mode: &str) -> bool {
    matches!(mode, "ask" | "full_access")
}

fn normalize_permission_timeout_ms(value: u64) -> u64 {
    value.clamp(5_000, 600_000)
}

pub(crate) fn load_conversations(app: &AppHandle) -> Result<Vec<Conversation>, String> {
    load_conversations_with_warnings(app).map(|(conversations, _)| conversations)
}

fn load_conversations_with_warnings(app: &AppHandle) -> Result<(Vec<Conversation>, Vec<String>), String> {
    let root = app_data_root(app)?.join("conversations");
    fs::create_dir_all(&root).map_err(|error| format!("无法创建对话目录：{error}"))?;
    let mut conversations = Vec::new();
    let mut warnings = Vec::new();

    for entry in fs::read_dir(&root).map_err(|error| format!("无法读取对话目录：{error}"))? {
        let entry = entry.map_err(|error| format!("无法读取对话目录项：{error}"))?;
        let path = entry.path().join("conversation.json");
        if !path.is_file() {
            continue;
        }
        let mut conversation = match read_conversation_file(&path) {
            Ok(conversation) => conversation,
            Err(error) => { warnings.push(error); continue; }
        };
        if crate::agents::ensure_snapshot(app, &mut conversation)? { write_conversation(app, &conversation)?; }
        if let Err(error) = reconcile_conversation_from_session(app, &mut conversation) { warnings.push(error); }
        conversations.push(conversation);
    }

    conversations.sort_by(|left: &Conversation, right: &Conversation| {
        right
            .pinned
            .cmp(&left.pinned)
            .then_with(|| right.updated_at.cmp(&left.updated_at))
    });
    Ok((conversations, warnings))
}

fn read_conversation_file(path: &Path) -> Result<Conversation, String> {
    let content = fs::read_to_string(path).map_err(|e| format!("无法读取会话 {}：{e}", path.display()))?;
    let conversation: Conversation = serde_json::from_str(&content).map_err(|e| format!("已跳过损坏会话 {}：{e}", path.display()))?;
    validate_id(&conversation.id)?;
    if path.parent().and_then(Path::file_name).and_then(|name| name.to_str()) != Some(&conversation.id) { return Err(format!("会话 ID 与目录不一致：{}", path.display())); }
    Ok(conversation)
}

fn reconcile_conversation_from_session(
    app: &AppHandle,
    conversation: &mut Conversation,
) -> Result<(), String> {
    // Managed runs commit messages and the terminal record atomically. Importing
    // an in-flight SDK transcript here would duplicate or expose partial turns.
    if !conversation.prompt_runs.is_empty() { return Ok(()); }
    let session_path = app_data_root(app)?
        .join("sessions")
        .join(format!("{}.jsonl", conversation.id));
    if !session_path.is_file() {
        return Ok(());
    }
    let content = fs::read_to_string(&session_path)
        .map_err(|error| format!("无法读取 Pi 会话（{}）：{error}", session_path.display()))?;
    let previous_messages = conversation.messages.clone();
    let mut matched_previous = vec![false; previous_messages.len()];
    let mut session_messages = Vec::new();
    for (index, line) in content.lines().enumerate() {
        let entry: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| format!("Pi 会话数据损坏（{}）：{error}", session_path.display()))?;
        if entry.get("type").and_then(serde_json::Value::as_str) != Some("message") {
            continue;
        }
        let message = &entry["message"];
        let Some(role) = message.get("role").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if !matches!(role, "user" | "assistant") {
            continue;
        }
        let stop_reason = message
            .get("stopReason")
            .and_then(serde_json::Value::as_str);
        let mut message_role = role.to_string();
        let mut message_content = extract_session_message_text(message);
        let mut status = None;
        if role == "assistant" && stop_reason == Some("aborted") {
            status = Some("stopped".to_string());
            if message_content.trim().is_empty() {
                message_content = "上次生成被中断，可以继续提问。".to_string();
            }
        } else if role == "assistant" && stop_reason == Some("error") {
            message_role = "error".to_string();
            if message_content.trim().is_empty() {
                message_content = message
                    .get("errorMessage")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("上次模型请求失败")
                    .to_string();
            }
        }
        if message_content.trim().is_empty() {
            continue;
        }
        let previous_index = previous_messages
            .iter()
            .enumerate()
            .find(|(previous_index, previous)| {
                !matched_previous[*previous_index]
                    && previous.role == message_role
                    && (
                        previous.content == message_content
                            || (
                                message_role == "user"
                                    && previous
                                        .attachments
                                        .as_ref()
                                        .is_some_and(|attachments| {
                                            !attachments.is_empty()
                                                && attachments.iter().all(|attachment| {
                                                    message_content.contains(&attachment.path)
                                                })
                                        })
                            )
                    )
            })
            .map(|(previous_index, _)| previous_index);
        if let Some(previous_index) = previous_index {
            matched_previous[previous_index] = true;
        }
        let previous = previous_index.and_then(|index| previous_messages.get(index));
        if message_role == "user"
            && previous.is_some_and(|message| message.attachments.as_ref().is_some_and(|attachments| !attachments.is_empty()))
        {
            if let Some(previous) = previous {
                message_content = previous.content.clone();
            }
        }
        let thinking = extract_session_message_thinking(message);
        session_messages.push(Message {
            id: format!("session-{}-{index}", conversation.id),
            role: message_role,
            content: message_content,
            created_at: conversation.created_at.saturating_add(index as u64),
            status,
            retry: previous.and_then(|message| message.retry.clone()),
            thinking: if thinking.trim().is_empty() {
                previous.and_then(|message| message.thinking.clone())
            } else {
                Some(thinking)
            },
            duration_ms: previous.and_then(|message| message.duration_ms),
            activities: previous.and_then(|message| message.activities.clone()),
            traces: previous.and_then(|message| message.traces.clone()),
            attachments: previous.and_then(|message| message.attachments.clone()),
        });
    }

    let session_user_count = session_messages
        .iter()
        .filter(|message| message.role == "user")
        .count();
    let projection_user_count = conversation
        .messages
        .iter()
        .filter(|message| message.role == "user")
        .count();
    let session_is_settled = session_messages
        .last()
        .is_some_and(|message| message.role != "user");
    let projection_last_role = conversation.messages.last().map(|message| message.role.as_str());
    let session_last_role = session_messages.last().map(|message| message.role.as_str());
    if session_is_settled
        && session_user_count >= projection_user_count
        && (session_messages.len() > conversation.messages.len()
            || projection_last_role != session_last_role)
    {
        conversation.messages = session_messages;
        write_conversation(app, conversation)?;
    }
    Ok(())
}

fn extract_session_message_text(message: &serde_json::Value) -> String {
    if let Some(content) = message.get("content").and_then(serde_json::Value::as_str) {
        return content.to_string();
    }
    message
        .get("content")
        .and_then(serde_json::Value::as_array)
        .map(|blocks| {
            let has_tool_call = blocks.iter().any(|block| {
                block.get("type").and_then(serde_json::Value::as_str) == Some("toolCall")
            });
            blocks
                .iter()
                .filter(|block| {
                    block.get("type").and_then(serde_json::Value::as_str) == Some("text")
                        && !has_tool_call
                        && !is_commentary_text_block(block)
                })
                .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

fn is_commentary_text_block(block: &serde_json::Value) -> bool {
    let Some(signature) = block
        .get("textSignature")
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    let Ok(signature) = serde_json::from_str::<serde_json::Value>(signature) else {
        return false;
    };
    signature.get("phase").and_then(serde_json::Value::as_str) == Some("commentary")
}

fn extract_session_message_thinking(message: &serde_json::Value) -> String {
    message
        .get("content")
        .and_then(serde_json::Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| {
                    block.get("type").and_then(serde_json::Value::as_str) == Some("thinking")
                })
                .filter_map(|block| block.get("thinking").and_then(serde_json::Value::as_str))
                .filter(|thinking| !thinking.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        })
        .unwrap_or_default()
}

fn migrate_data_layout(app: &AppHandle, root: &Path) -> Result<(), String> {
    let marker = root.join(".migration-v2");
    let legacy_root = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("无法定位旧 Tao 数据目录：{error}"))?;
    let legacy_marker = legacy_root.join(".migrated-to-tao-v2");
    if marker.exists() {
        mark_legacy_migrated(&legacy_root, &legacy_marker)?;
        cleanup_migration_artifacts(root)?;
        return Ok(());
    }

    let conversations_root = root.join("conversations");
    if legacy_root != root && legacy_root.is_dir() && !legacy_marker.exists() {
        let legacy_conversations = legacy_root.join("conversations");
        if legacy_conversations.exists() && !conversations_root.exists() {
            copy_path(&legacy_conversations, &conversations_root)?;
        }
        let legacy_settings = legacy_root.join("settings.json");
        let tao_settings = root.join("tao.json");
        if legacy_settings.is_file() && !tao_settings.exists() {
            fs::copy(&legacy_settings, &tao_settings)
                .map_err(|error| format!("无法迁移 Tao 设置：{error}"))?;
        }
        migrate_pi_agent(&legacy_root.join("pi-agent"), root)?;
    }

    let old_root_settings = root.join("settings.json");
    let tao_settings = root.join("tao.json");
    if is_tao_settings(&old_root_settings)? {
        if !tao_settings.exists() {
            fs::copy(&old_root_settings, &tao_settings)
                .map_err(|error| format!("无法迁移 Tao 设置：{error}"))?;
        }
        let backup = root.join("tao-settings-v1.json");
        if backup.exists() {
            fs::remove_file(&old_root_settings)
                .map_err(|error| format!("无法清理旧 Tao 设置：{error}"))?;
        } else {
            fs::rename(&old_root_settings, &backup)
                .map_err(|error| format!("无法备份旧 Tao 设置：{error}"))?;
        }
    }

    migrate_pi_agent(&root.join("pi-agent"), root)?;
    migrate_pi_sessions(&conversations_root, &root.join("sessions"))?;

    fs::write(marker, "Tao data root migration v2\n")
        .map_err(|error| format!("无法写入 Tao 数据迁移标记：{error}"))?;
    mark_legacy_migrated(&legacy_root, &legacy_marker)?;
    cleanup_migration_artifacts(root)
}

fn mark_legacy_migrated(legacy_root: &Path, marker: &Path) -> Result<(), String> {
    if !legacy_root.is_dir() || marker.exists() {
        return Ok(());
    }
    fs::write(marker, "Migrated to %USERPROFILE%\\.tao\n")
        .map_err(|error| format!("无法标记旧 Tao 数据已迁移：{error}"))
}

fn cleanup_migration_artifacts(root: &Path) -> Result<(), String> {
    let old_pi_agent = root.join("pi-agent");
    if old_pi_agent.exists() {
        fs::remove_dir_all(&old_pi_agent)
            .map_err(|error| format!("无法清理旧 Pi 配置目录：{error}"))?;
    }
    for name in [".migration-v1", "tao-settings-v1.json"] {
        let path = root.join(name);
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|error| format!("无法清理旧迁移文件（{}）：{error}", path.display()))?;
        }
    }
    Ok(())
}

fn migrate_pi_agent(source: &Path, target_root: &Path) -> Result<(), String> {
    if !source.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(source).map_err(|error| format!("无法读取旧 Pi 配置：{error}"))? {
        let entry = entry.map_err(|error| format!("无法读取旧 Pi 配置项：{error}"))?;
        let target = target_root.join(entry.file_name());
        if !target.exists() {
            copy_path(&entry.path(), &target)?;
        }
    }
    Ok(())
}

fn migrate_pi_sessions(conversations_root: &Path, sessions_root: &Path) -> Result<(), String> {
    fs::create_dir_all(sessions_root)
        .map_err(|error| format!("无法创建 Pi 会话目录：{error}"))?;
    if !conversations_root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(conversations_root)
        .map_err(|error| format!("无法读取旧会话目录：{error}"))?
    {
        let entry = entry.map_err(|error| format!("无法读取旧会话：{error}"))?;
        if !entry.path().is_dir() {
            continue;
        }
        let source = entry.path().join("pi-session.jsonl");
        let target = sessions_root.join(format!("{}.jsonl", entry.file_name().to_string_lossy()));
        if source.is_file() && !target.exists() {
            fs::copy(&source, &target)
                .map_err(|error| format!("无法迁移 Pi 会话：{error}"))?;
        }
    }
    Ok(())
}

fn is_tao_settings(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let content = fs::read_to_string(path)
        .map_err(|error| format!("无法读取旧 Tao 设置：{error}"))?;
    let value: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| format!("旧 Tao 设置格式错误：{error}"))?;
    Ok(value.get("provider").is_some()
        && value.get("model").is_some()
        && value.get("baseUrl").is_some()
        && value.get("api").is_some())
}

fn copy_path(source: &Path, target: &Path) -> Result<(), String> {
    if source.is_dir() {
        fs::create_dir_all(target).map_err(|error| format!("无法创建迁移目录：{error}"))?;
        for entry in fs::read_dir(source).map_err(|error| format!("无法读取迁移目录：{error}"))? {
            let entry = entry.map_err(|error| format!("无法读取迁移文件：{error}"))?;
            copy_path(&entry.path(), &target.join(entry.file_name()))?;
        }
    } else {
        fs::copy(source, target).map_err(|error| format!("无法迁移 Tao 数据：{error}"))?;
    }
    Ok(())
}

fn validate_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-' || character == '_')
    {
        return Err("对话 ID 无效".to_string());
    }
    Ok(())
}

pub(crate) fn write_json<T: serde::Serialize>(path: &Path, value: &T, label: &str) -> Result<(), String> {
    let content = serde_json::to_string_pretty(value)
        .map_err(|error| format!("无法序列化{label}：{error}"))?;
    let parent = path.parent().ok_or_else(|| format!("{label}路径无效"))?;
    fs::create_dir_all(parent).map_err(|e| format!("无法创建{label}目录：{e}"))?;
    let temporary = parent.join(format!(".{}.tmp", new_id("save")));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() { let _ = fs::remove_file(&temporary); }
    result.map_err(|error| format!("无法安全保存{label}：{error}"))
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    #[test]
    fn empty_install_and_appearance_save_do_not_configure_openai() {
        let root = std::env::temp_dir().join(new_id("tao-provider-test"));
        let mut fresh = load_settings_at(&root).unwrap();
        assert_eq!(fresh.provider, "openai");
        assert!(fresh.providers.is_empty());
        fresh.theme = "dark".into();
        fresh = normalize_settings(fresh, false).unwrap();
        assert!(fresh.providers.is_empty());
        write_json(&root.join("tao.json"), &fresh, "测试").unwrap();
        write_json(&root.join("auth.json"), &serde_json::json!({"openai":{"type":"api_key","key":"fixture-only"}}), "测试").unwrap();
        assert!(load_settings_at(&root).unwrap().providers.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unsupported_protocol_in_an_old_secondary_profile_does_not_block_startup() {
        let root = std::env::temp_dir().join(new_id("tao-old-protocol-test"));
        let raw = serde_json::json!({
            "provider":"selected","model":"one","providers":[
                {"id":"selected","name":"Selected","api":"openai-responses","baseUrl":"https://example.org/v1",
                 "models":[{"id":"one","name":"One","reasoning":false}]},
                {"id":"old","name":"Old","api":"legacy-unknown","baseUrl":"https://example.org/v2","models":[]},
                {"id":"native","name":"Native","api":"anthropic-messages","baseUrl":"https://example.org","models":[]}
            ]
        });
        let path = root.join("tao.json");
        write_json(&path, &raw, "测试").unwrap();
        let settings = load_settings_at(&root).unwrap();
        assert_eq!(settings.provider, "selected");
        assert_eq!(settings.providers[1].api, "openai-completions");
        assert_eq!(settings.providers[2].api, "anthropic-messages");
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap(), raw);
        let submitted: AppSettings = serde_json::from_value(raw).unwrap();
        assert!(normalize_settings(submitted, false).unwrap_err().contains("legacy-unknown"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_defaults_with_a_credential_or_explicit_endpoint_are_preserved() {
        let root = std::env::temp_dir().join(new_id("tao-legacy-provider-test"));
        let settings = root.join("tao.json");
        write_json(&settings, &serde_json::json!({"provider":"openai","model":"gpt-4o-mini"}), "测试").unwrap();
        assert!(load_settings_at(&root).unwrap().providers.is_empty());
        write_json(&root.join("auth.json"), &serde_json::json!({"openai":{"type":"api_key","key":"fixture-only"}}), "测试").unwrap();
        assert_eq!(load_settings_at(&root).unwrap().providers[0].models[0].id, "gpt-4o-mini");
        write_json(&settings, &serde_json::json!({"provider":"local","model":"local-model","baseUrl":"http://127.0.0.1:8000/v1"}), "测试").unwrap();
        let local = load_settings_at(&root).unwrap();
        assert_eq!(local.providers[0].base_url, "http://127.0.0.1:8000/v1");
        assert_eq!(local.providers[0].models[0].id, "local-model");
        write_json(&settings, &serde_json::json!({"providers":[{
            "id":"openai","name":"OpenAI","api":"openai-responses","baseUrl":"https://example.org",
            "models":[{"id":"selected","name":"Selected","reasoning":false}]
        }]}), "测试").unwrap();
        let configured = load_settings_at(&root).unwrap();
        assert_eq!(configured.model, "selected");
        assert_eq!(configured.providers[0].models.len(), 1);
        let mut stale = configured;
        stale.provider = "removed".into();
        stale.model = "old-id".into();
        stale.base_url = "https://old.example/v1".into();
        let repaired = normalize_settings(stale.clone(), false).unwrap();
        assert_eq!(repaired.providers.len(), 1);
        assert_eq!(repaired.provider, "openai");
        assert_eq!(repaired.model, "selected");
        assert_eq!(repaired.base_url, "https://example.org");
        assert_eq!(repaired.api, "openai-responses");
        stale.providers.clear();
        write_json(&settings, &stale, "测试").unwrap();
        let empty = load_settings_at(&root).unwrap();
        assert!(empty.providers.is_empty() && empty.base_url.is_empty());
        assert_eq!(empty.model, AppSettings::default().model);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_model_lists_survive_old_selections_and_empty_refreshes() {
        let root = std::env::temp_dir().join(new_id("tao-model-directory"));
        let path = root.join("tao.json");
        let models = ["new", "global", "other"].map(default_provider_model);
        write_json(&path, &serde_json::json!({
            "provider":"gateway", "model":"global", "providers":[
                {"id":"gateway", "name":"Gateway", "baseUrl":"", "api":"openai-completions",
                 "models":models, "enabledModelIds":[]},
                {"id":"another", "name":"Another", "baseUrl":"", "api":"openai-completions",
                 "models":[default_provider_model("custom")], "enabledModelIds":["obsolete"]}
            ]
        }), "测试").unwrap();
        let mut settings = load_settings_at(&root).unwrap();
        let ids: Vec<_> = settings.providers[0].models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["new", "global", "other"]);
        assert_eq!(settings.model, "global");
        settings.providers[0].models.clear();
        write_json(&path, &settings, "测试").unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("enabledModelIds"));
        let restored = load_settings_at(&root).unwrap();
        assert!(restored.providers[0].models.is_empty());
        assert_eq!((restored.provider.as_str(), restored.model.as_str()), ("another","custom"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn atomic_replace_and_failed_save_preserve_existing_data() {
        let root = std::env::temp_dir().join(new_id("tao-storage-test"));
        let path = root.join("data.json");
        write_json(&path, &vec!["old"], "测试").unwrap();
        write_json(&path, &vec!["new"], "测试").unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&fs::read_to_string(&path).unwrap()).unwrap(), vec!["new"]);
        let directory_target = root.join("existing-directory");
        fs::create_dir(&directory_target).unwrap();
        assert!(write_json(&directory_target, &vec!["bad"], "测试").is_err());
        assert!(directory_target.is_dir());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupt_conversation_is_reported_without_altering_file() {
        let root = std::env::temp_dir().join(new_id("tao-corrupt-test"));
        fs::create_dir_all(root.join("chat-1")).unwrap();
        let path = root.join("chat-1/conversation.json");
        fs::write(&path, "{broken").unwrap();
        assert!(read_conversation_file(&path).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{broken");
        fs::remove_dir_all(root).unwrap();
    }
}
