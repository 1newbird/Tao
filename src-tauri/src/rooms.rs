//! Local room transcripts. Only the desktop host writes public messages.
use crate::{agents, models::{AgentCatalog, AgentModelDefaults, AgentSnapshot, AppSettings}, storage};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager};

const MAX_MEMBERS: usize = 16;
const MAX_MESSAGE: usize = 1_048_576;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomMemberDirectory {
    catalog: AgentCatalog,
    settings: AppSettings,
    reasoning_levels: Option<serde_json::Value>,
    manual_reasoning_models: std::collections::BTreeMap<String, Vec<String>>,
}

#[tauri::command]
pub async fn get_room_member_directory(app: AppHandle) -> Result<RoomMemberDirectory, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let catalog = agents::load(&app)?;
        let settings = storage::load_settings(&app)?;
        let manual_reasoning_models = crate::pi::room_manual_reasoning_models(&app, &settings)?;
        let models: Vec<_> = settings.providers.iter().flat_map(|p| p.models.iter().map(|m| (&p.id, &m.id))).collect();
        // The saved roster remains usable when the optional runtime catalog is unavailable.
        let reasoning_levels = if models.is_empty() { None } else {
            app.state::<crate::runtime::TaoRuntimeManager>().request(&app,
                serde_json::json!({"type":"room_model_levels","models":models}), std::time::Duration::from_secs(15)).ok()
        };
        Ok(RoomMemberDirectory { catalog, settings, reasoning_levels, manual_reasoning_models })
    }).await.map_err(|e| e.to_string())?
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomMember {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    pub profile_id: Option<String>,
    pub history_from: usize,
    pub active: bool,
    pub snapshot: Option<AgentSnapshot>,
}

impl RoomMember {
    pub(crate) fn effective_thinking_level(&self) -> Option<&str> {
        self.thinking_level.as_deref().or_else(|| {
            self.snapshot.as_ref()?.default_model.as_ref().map(|m| m.thinking_level.as_str())
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RoomSource {
    pub title: String,
    pub url: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReplyModel {
    pub actual_model: Option<String>,
    pub actual_provider: Option<String>,
    pub actual_thinking_level: Option<String>,
    pub requested_thinking_level: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoomAttachment {
    pub name: String,
    pub extension: String,
    pub size: u64,
    pub text: String,
    pub note: String,
}

pub(crate) fn validate_attachments(files: &[RoomAttachment]) -> Result<(), String> {
    if files.len() > 8 { return Err("每条消息最多附加 8 个文件".into()); }
    let mut total = 0;
    for file in files {
        label(&file.name, "附件名称", 255)?;
        let count = file.text.chars().count();
        if file.name.contains(['/', '\\']) || !crate::MESSAGE_FILE_EXTENSIONS.contains(&file.extension.as_str())
            || file.size > 20 * 1024 * 1024 || file.text.trim().is_empty() || count > 12_000 || file.note.len() > 2000 {
            return Err(format!("附件 {} 的格式、大小或文字摘录无效", file.name));
        }
        total += count;
    }
    if total > 24_000 { return Err("每条消息最多分享 24,000 个附件字符，请分条发送".into()); }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomMessage {
    pub id: String,
    pub round_id: String,
    pub role: String,
    pub member_id: Option<String>,
    pub content: String,
    pub created_at: u64,
    pub status: String,
    #[serde(default)]
    pub speaking: bool,
    #[serde(default)]
    pub actual_model: Option<String>,
    #[serde(default)]
    pub actual_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_thinking_level: Option<String>,
    pub quote_id: Option<String>,
    pub target_ids: Vec<String>,
    pub error: Option<String>,
    pub sources: Vec<RoomSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<RoomAttachment>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRoom {
    pub id: String,
    pub title: String,
    pub pinned: bool,
    #[serde(default)]
    pub workspace_path: String,
    pub revision: u64,
    pub created_at: u64,
    pub updated_at: u64,
    pub members: Vec<RoomMember>,
    pub messages: Vec<RoomMessage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemberInput {
    name: String,
    kind: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    thinking_level: Option<String>,
    profile_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum RoomChange {
    Rename { title: String },
    Pin { pinned: bool },
    Workspace { #[serde(rename = "workspacePath")] workspace_path: String },
    Add { members: Vec<MemberInput>, history: HistoryScope },
    Remove { #[serde(rename = "memberId")] member_id: String },
    Configure {
        #[serde(rename = "memberId")] member_id: String,
        provider: String, model: String,
        #[serde(rename = "thinkingLevel")] thinking_level: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryScope { All, New }

fn checked_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 160 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return Err("聊天室标识无效".into());
    }
    Ok(())
}

fn label(value: &str, name: &str, limit: usize) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > limit || value.chars().any(char::is_control) {
        return Err(format!("{name}须为 1–{limit} 个字符的单行文字"));
    }
    Ok(value.to_owned())
}

fn resolve_members(app: &AppHandle, inputs: Vec<MemberInput>, history_from: usize) -> Result<Vec<RoomMember>, String> {
    if inputs.is_empty() || inputs.len() > MAX_MEMBERS {
        return Err(format!("请选择 1–{MAX_MEMBERS} 位成员"));
    }
    let catalog = if inputs.iter().any(|m| m.kind == "tao") {
        Some(agents::load(app)?)
    } else {
        None
    };
    let settings = storage::load_settings(app)?;
    inputs.into_iter().map(|input| resolve_room_member(input, catalog.as_ref(), &settings, history_from)).collect()
}

fn tao_room_route(settings: &AppSettings, provider: &str, model: &str) -> Result<(String, String), String> {
    let provider = label(provider, "Provider", 180)?;
    let model = label(model, "模型", 180)?;
    if !settings.providers.iter().any(|p| p.id == provider && p.models.iter().any(|m| m.id == model)) {
        return Err(format!("已保存的 {provider} 模型列表中没有 {model}，请刷新该服务的模型列表或重新选择"));
    }
    Ok((provider, model))
}

fn codex_room_model(model: &str) -> Result<String, String> {
    if model.trim().is_empty() { Ok(String::new()) } else { label(model, "Codex 模型", 180) }
}

fn room_thinking_level(kind: &str, level: Option<&str>) -> Result<Option<String>, String> {
    let Some(level) = level.map(str::trim).filter(|s| !s.is_empty()) else { return Ok(None) };
    let valid = match kind {
        "tao" => storage::valid_thinking_level(level),
        "codex" => level.len() <= 40 && level.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        _ => false,
    };
    if !valid { return Err("成员思考强度无效，请重新选择".into()); }
    Ok(Some(level.to_owned()))
}

fn resolve_room_member(
    input: MemberInput,
    catalog: Option<&AgentCatalog>,
    settings: &AppSettings,
    history_from: usize,
) -> Result<RoomMember, String> {
    let name = label(&input.name, "成员名称", 80)?;
    let (provider, model, snapshot) = match input.kind.as_str() {
        "tao" => {
            let catalog = catalog.ok_or("找不到组合目录")?;
            let source_id = input.profile_id.as_deref().unwrap_or(&catalog.default_profile_id);
            let mut snapshot = agents::snapshot(catalog, source_id)?;
            let defaults = snapshot.default_model.as_ref();
            let provider = if input.provider.trim().is_empty() {
                defaults.map_or(settings.provider.as_str(), |d| &d.provider)
            } else {
                &input.provider
            };
            let model = if input.model.trim().is_empty() {
                defaults.map_or(settings.model.as_str(), |d| &d.model)
            } else {
                &input.model
            };
            let (provider, model) = tao_room_route(settings, provider, model)?;
            let thinking_level = defaults.map_or(&settings.thinking_level, |d| &d.thinking_level).clone();
            snapshot.default_model = Some(AgentModelDefaults {
                provider: provider.clone(),
                model: model.clone(),
                thinking_level,
            });
            (provider, model, Some(snapshot))
        }
        "codex" if input.profile_id.is_none() => {
            ("codex".into(), codex_room_model(&input.model)?, None)
        }
        _ => return Err("成员类型或组合无效".into()),
    };
    let thinking_level = room_thinking_level(&input.kind, input.thinking_level.as_deref())?;
    Ok(RoomMember {
        id: storage::new_id("member"),
        name,
        kind: input.kind,
        provider,
        model,
        thinking_level,
        profile_id: input.profile_id,
        history_from,
        active: true,
        snapshot,
    })
}

// An OS-held lock prevents a second Tao process from recovering a still-running turn.
// File handles are released by the OS even when the desktop process crashes.
struct RoomFiles {
    dir: PathBuf,
    _owner: File,
    checked: HashSet<String>,
}

impl RoomFiles {
    fn open(dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&dir).map_err(|e| format!("无法创建聊天室目录：{e}"))?;
        let owner = OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(dir.join(".owner")).map_err(|e| format!("无法打开聊天室目录：{e}"))?;
        owner.try_lock().map_err(|e| format!("无法取得聊天室存储锁，请检查是否有另一个 Tao 窗口正在运行：{e}"))?;
        Ok(Self { dir, _owner: owner, checked: HashSet::new() })
    }

    fn path(&self, id: &str) -> Result<PathBuf, String> {
        checked_id(id)?;
        if !id.starts_with("room-") { return Err("聊天室 ID 无效".into()); }
        Ok(self.dir.join(format!("{id}.json")))
    }

    fn save(&self, room: &ChatRoom) -> Result<(), String> {
        storage::write_json(&self.path(&room.id)?, room, "聊天室")
    }

    fn read(&mut self, id: &str) -> Result<ChatRoom, String> {
        let path = self.path(id)?;
        let file = File::open(&path).map_err(|e| format!("无法打开聊天室 {id}：{e}"))?;
        let mut room: ChatRoom = serde_json::from_reader(std::io::BufReader::new(file)).map_err(|e| format!("无法读取聊天室 {id}：{e}"))?;
        if room.id != id { return Err("聊天室 ID 与文件名不一致".into()); }
        if !self.checked.contains(id) {
            let mut upgraded = false;
            for member in room.members.iter_mut().filter(|member| member.kind == "tao") {
                upgraded |= member.snapshot.as_mut().is_some_and(AgentSnapshot::upgrade_default_web);
            }
            let interrupted = room.interrupt(None, "上次运行已中断");
            if interrupted {
                room.touch()?;
            } else if upgraded {
                // A configuration migration must not move an old discussion to the top of the sidebar.
                room.revision = room.revision.checked_add(1).ok_or("聊天室版本号溢出")?;
            }
            if interrupted || upgraded {
                self.save(&room)?;
            }
            self.checked.insert(id.to_owned());
        }
        Ok(room)
    }

    fn list(&mut self) -> Result<Vec<ChatRoom>, String> {
        let mut rooms = Vec::new();
        for item in fs::read_dir(&self.dir).map_err(|e| format!("无法打开聊天室目录：{e}"))? {
            let path = item.map_err(|e| e.to_string())?.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") { continue; }
            let id = path.file_stem().and_then(|x| x.to_str()).ok_or("聊天室文件名无效")?;
            rooms.push(self.read(id)?);
        }
        rooms.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| b.updated_at.cmp(&a.updated_at)).then_with(|| a.id.cmp(&b.id)));
        Ok(rooms)
    }

    fn create(&mut self, title: Option<&str>, members: Vec<RoomMember>) -> Result<ChatRoom, String> {
        if members.is_empty() || members.len() > MAX_MEMBERS { return Err("聊天室成员数量无效".into()); }
        let now = storage::now_millis();
        let title = match title.map(str::trim).filter(|s| !s.is_empty()) { Some(s) => label(s, "房间名称", 120)?, None => "新聊天室".into() };
        validate_roster(&[], &members)?;
        let room = ChatRoom { id: storage::new_id("room"), title, pinned: false, workspace_path: String::new(), revision: 1, created_at: now, updated_at: now, members, messages: vec![] };
        self.save(&room)?;
        self.checked.insert(room.id.clone());
        Ok(room)
    }

    fn mutate(&mut self, id: &str, f: impl FnOnce(&mut ChatRoom) -> Result<bool, String>) -> Result<ChatRoom, String> {
        let mut room = self.read(id)?;
        if f(&mut room)? {
            room.touch()?;
            self.save(&room)?;
        }
        Ok(room)
    }

    fn partial(&mut self, room_id: &str, message_id: &str, content: &str) -> Result<(), String> {
        let mut room = self.read(room_id)?;
        let message = room.messages.iter_mut().find(|m| m.id == message_id).ok_or("找不到成员发言")?;
        if message.status == "pending" && content.len() > message.content.len() && content.starts_with(&message.content) {
            message.content = content.to_owned();
            self.save(&room)?;
        }
        Ok(())
    }

    fn remove(&mut self, id: &str) -> Result<(), String> {
        self.read(id)?.idle()?;
        fs::remove_file(self.path(id)?).map_err(|e| format!("无法删除聊天室：{e}"))?;
        self.checked.remove(id);
        Ok(())
    }
}

#[derive(Default)]
pub struct RoomStore(Mutex<Option<RoomFiles>>);

impl RoomStore {
    fn with<R>(&self, home: &Path, f: impl FnOnce(&mut RoomFiles) -> Result<R, String>) -> Result<R, String> {
        let mut state = self.0.lock().map_err(|_| "聊天室存储不可用")?;
        if state.is_none() { *state = Some(RoomFiles::open(home.join("rooms"))?); }
        f(state.as_mut().ok_or("聊天室存储未初始化")?)
    }
}

fn with_rooms<R>(app: &AppHandle, f: impl FnOnce(&mut RoomFiles) -> Result<R, String>) -> Result<R, String> {
    let home = storage::app_data_root(app)?;
    app.state::<RoomStore>().with(&home, f)
}

impl ChatRoom {
    pub fn public_view(&self) -> Self {
        let mut room = self.clone();
        for member in &mut room.members {
            member.snapshot = None;
        }
        room
    }

    fn touch(&mut self) -> Result<(), String> {
        self.revision = self.revision.checked_add(1).ok_or("聊天室版本溢出")?;
        self.updated_at = storage::now_millis();
        Ok(())
    }

    fn idle(&self) -> Result<(), String> {
        if self.messages.iter().any(|m| m.status == "pending") { return Err("请先停止或等候本轮讨论结束".into()); }
        Ok(())
    }

    fn interrupt(&mut self, round_id: Option<&str>, reason: &str) -> bool {
        let mut changed = false;
        for message in &mut self.messages {
            if message.status == "pending" && round_id.is_none_or(|id| id == message.round_id) {
                message.status = "interrupted".into();
                message.speaking = false;
                message.error = Some(reason.into());
                changed = true;
            }
        }
        changed
    }

    fn begin(&mut self, round_id: &str, text: &str, target_ids: &[String], quote_id: Option<&str>, discussion: bool, attachments: &[RoomAttachment]) -> Result<bool, String> {
        checked_id(round_id)?;
        self.idle()?;
        if self.messages.iter().any(|m| m.round_id == round_id) { return Err("该轮次已提交".into()); }
        let text = text.trim();
        validate_attachments(attachments)?;
        if discussion && !attachments.is_empty() { return Err("请将附件作为用户消息发送".into()); }
        if (!discussion && text.is_empty() && attachments.is_empty()) || text.len() > MAX_MESSAGE { return Err("消息为空或超过 1 MiB".into()); }
        let active: Vec<_> = self.members.iter().filter(|m| m.active).map(|m| m.id.clone()).collect();
        let targets = if target_ids.is_empty() { active.clone() } else { target_ids.to_vec() };
        let mut seen = HashSet::new();
        if targets.is_empty() || targets.iter().any(|id| !active.contains(id) || !seen.insert(id)) { return Err("所选成员已移出或重复".into()); }
        if let Some(id) = quote_id {
            if !self.messages.iter().any(|m| m.id == id && (!m.content.is_empty() || !m.attachments.is_empty()) && m.status != "pending") {
                return Err("找不到可引用的房间消息".into());
            }
        }
        let now = storage::now_millis();
        let message = |member: Option<String>| RoomMessage {
            id: storage::new_id("post"), round_id: round_id.into(),
            role: if member.is_some() { "assistant" } else { "user" }.into(),
            status: if member.is_some() { "pending" } else { "complete" }.into(),
            speaking: member.is_some() && !discussion,
            actual_model: None,
            actual_provider: None,
            actual_thinking_level: None,
            requested_thinking_level: None,
            content: if member.is_some() { String::new() } else { text.into() },
            attachments: if member.is_some() { vec![] } else { attachments.to_vec() },
            member_id: member, created_at: now, quote_id: quote_id.map(str::to_owned),
            target_ids: targets.clone(), sources: vec![], error: None,
        };
        if !text.is_empty() || !attachments.is_empty() {
            if self.messages.is_empty() && self.title == "新聊天室" {
                self.title = if text.is_empty() { attachments[0].name.chars().take(32).collect() }
                    else { text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(32).collect() };
            }
            self.messages.push(message(None));
        }
        for target in &targets { self.messages.push(message(Some(target.clone()))); }
        Ok(true)
    }

    fn start_speaker(&mut self, msg_id: &str) -> Result<bool, String> {
        let index = self.messages.iter().position(|m| m.id == msg_id && m.status == "pending")
            .ok_or("该发言已结束或不存在")?;
        let round = &self.messages[index].round_id;
        let first = self.messages[..index].iter().position(|m| m.round_id == *round && m.status == "pending").unwrap_or(index);
        if self.messages[index].speaking && first == index {
            return Ok(false);
        }
        if self.messages.iter().any(|m| m.round_id == *round && m.id != msg_id && m.speaking && m.status == "pending") {
            return Err("本轮已有成员正在发言".into());
        }
        self.messages[index].speaking = true;
        self.messages[first..=index].rotate_right(1);
        Ok(true)
    }

    fn finish(&mut self, msg_id: &str, status: &str, content: &str, error: Option<&str>, sources: Vec<RoomSource>, model: ReplyModel) -> Result<bool, String> {
        if !matches!(status, "complete" | "failed" | "interrupted") { return Err("无效的成员发言状态".into()); }
        let reply = self.messages.iter_mut().find(|m| m.id == msg_id && m.role == "assistant").ok_or("找不到成员发言")?;
        if reply.status != "pending" { return Err("成员发言已结束".into()); }
        if status == "complete" && content.trim().is_empty() { return Err("成员回复为空".into()); }
        if status == "complete" || (!content.is_empty() && !reply.content.starts_with(content)) {
            reply.content = content.to_owned();
        }
        reply.status = status.into();
        reply.speaking = false;
        reply.error = error.map(str::to_owned);
        reply.actual_model = model.actual_model.and_then(|id| label(&id, "实际模型", 256).ok());
        reply.actual_provider = model.actual_provider.and_then(|id| label(&id, "实际 Provider", 256).ok());
        reply.actual_thinking_level = model.actual_thinking_level.and_then(|level| label(&level, "实际思考强度", 40).ok());
        reply.requested_thinking_level = model.requested_thinking_level.and_then(|level| label(&level, "请求的思考强度", 40).ok());
        let mut seen = HashSet::new();
        reply.sources = sources.into_iter().filter(|s| {
            url::Url::parse(&s.url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host() && u.username().is_empty() && u.password().is_none())
                && seen.insert(s.url.clone())
        }).collect();
        Ok(true)
    }

    fn copied_roster(&self) -> Vec<RoomMember> {
        self.members.iter().filter(|m| m.active).cloned().map(|mut member| {
            member.id = storage::new_id("member");
            member.history_from = 0;
            member
        }).collect()
    }

    fn add(&mut self, members: Vec<RoomMember>) -> Result<bool, String> {
        self.idle()?;
        validate_roster(&self.members, &members)?;
        self.members.extend(members);
        Ok(true)
    }

    fn remove(&mut self, member_id: &str) -> Result<bool, String> {
        self.idle()?;
        let member = self.members.iter_mut().find(|m| m.active && m.id == member_id).ok_or("成员已移出或不存在")?;
        member.active = false;
        Ok(true)
    }

    fn configure_member(&mut self, id: &str, provider: &str, model: &str, level: Option<&str>, settings: &AppSettings) -> Result<bool, String> {
        self.idle()?;
        let member = self.members.iter_mut().find(|m| m.active && m.id == id).ok_or("成员已移出或不存在")?;
        let (provider, model) = match member.kind.as_str() {
            "tao" => tao_room_route(settings, provider, model)?,
            "codex" => ("codex".to_owned(), codex_room_model(model)?),
            _ => return Err("该成员类型不支持修改模型".into()),
        };
        let level = room_thinking_level(&member.kind, level)?;
        let changed = member.provider != provider || member.model != model || member.thinking_level != level;
        member.provider = provider;
        member.model = model;
        member.thinking_level = level;
        Ok(changed)
    }
}

fn validate_roster(existing: &[RoomMember], additions: &[RoomMember]) -> Result<(), String> {
    let mut names: HashSet<_> = existing.iter().filter(|m| m.active).map(|m| m.name.to_lowercase()).collect();
    if additions.is_empty() || names.len() + additions.len() > MAX_MEMBERS {
        return Err(format!("聊天室可包含 1–{MAX_MEMBERS} 位在场成员"));
    }
    if additions.iter().any(|m| !names.insert(m.name.to_lowercase())) {
        return Err("房间内每位成员需使用不同的称呼".into());
    }
    Ok(())
}

pub fn get_room(app: &AppHandle, room_id: &str) -> Result<ChatRoom, String> {
    with_rooms(app, |files| files.read(room_id))
}

pub fn begin_turn(app: &AppHandle, room_id: &str, round_id: &str, text: &str, target_ids: &[String], quote_id: Option<&str>, discussion: bool, attachments: &[RoomAttachment]) -> Result<ChatRoom, String> {
    with_rooms(app, |files| files.mutate(room_id, |room| room.begin(round_id, text, target_ids, quote_id, discussion, attachments)))
}

pub fn start_speaker(app: &AppHandle, room_id: &str, msg_id: &str) -> Result<ChatRoom, String> {
    with_rooms(app, |files| files.mutate(room_id, |room| room.start_speaker(msg_id)))
}

pub fn save_partial(app: &AppHandle, room_id: &str, msg_id: &str, content: &str) -> Result<(), String> {
    with_rooms(app, |files| files.partial(room_id, msg_id, content))
}

pub(crate) fn finish_reply(app: &AppHandle, room_id: &str, msg_id: &str, status: &str, content: &str, error: Option<&str>, sources: Vec<RoomSource>, model: ReplyModel) -> Result<ChatRoom, String> {
    with_rooms(app, |files| files.mutate(room_id, |room| room.finish(msg_id, status, content, error, sources, model)))
}

pub fn interrupt_turn(app: &AppHandle, room_id: &str, round_id: &str) -> Result<ChatRoom, String> {
    checked_id(round_id)?;
    with_rooms(app, |files| files.mutate(room_id, |room| {
        if !room.messages.iter().any(|m| m.round_id == round_id) { return Err("找不到该轮讨论".into()); }
        Ok(room.interrupt(Some(round_id), "用户已停止本轮讨论"))
    }))
}

#[tauri::command]
pub fn get_chat_room(app: AppHandle, room_id: String) -> Result<ChatRoom, String> {
    Ok(get_room(&app, &room_id)?.public_view())
}

#[tauri::command]
pub fn list_rooms(app: AppHandle) -> Result<Vec<ChatRoom>, String> {
    with_rooms(&app, |files| Ok(files.list()?.iter().map(ChatRoom::public_view).collect()))
}

#[tauri::command]
pub fn create_room(app: AppHandle, title: Option<String>, members: Vec<MemberInput>, source_room_id: Option<String>) -> Result<ChatRoom, String> {
    with_rooms(&app, |files| {
        let members = if let Some(source_id) = source_room_id {
            if !members.is_empty() { return Err("复用房间阵容时无需再次传入成员".into()); }
            files.read(&source_id)?.copied_roster()
        } else {
            resolve_members(&app, members, 0)?
        };
        Ok(files.create(title.as_deref(), members)?.public_view())
    })
}

#[tauri::command]
pub fn modify_room(app: AppHandle, room_id: String, change: RoomChange) -> Result<ChatRoom, String> {
    with_rooms(&app, |files| Ok(files.mutate(&room_id, |room| match change {
        RoomChange::Rename { title } => {
            let title = label(&title, "房间名称", 120)?;
            let changed = room.title != title;
            room.title = title;
            Ok(changed)
        }
        RoomChange::Pin { pinned } => { let changed = room.pinned != pinned; room.pinned = pinned; Ok(changed) }
        RoomChange::Workspace { workspace_path } => {
            let path = storage::normalize_workspace_path(&workspace_path)?;
            let changed = room.workspace_path != path;
            room.workspace_path = path;
            Ok(changed)
        }
        RoomChange::Add { members, history } => {
            room.idle()?;
            let from = match history { HistoryScope::All => 0, HistoryScope::New => room.messages.len() };
            room.add(resolve_members(&app, members, from)?)
        }
        RoomChange::Remove { member_id } => room.remove(&member_id),
        RoomChange::Configure { member_id, provider, model, thinking_level } =>
            room.configure_member(&member_id, &provider, &model, thinking_level.as_deref(), &storage::load_settings(&app)?),
    })?.public_view()))
}

#[tauri::command]
pub fn delete_room(app: AppHandle, room_id: String) -> Result<(), String> {
    with_rooms(&app, |files| files.remove(&room_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    struct TempHome(PathBuf);

    impl TempHome {
        fn new() -> Self { Self(std::env::temp_dir().join(storage::new_id("tao-room-test"))) }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            if self.0.exists() { fs::remove_dir_all(&self.0).unwrap(); }
        }
    }

    fn member(id: &str, history_from: usize) -> RoomMember {
        RoomMember {
            id: id.into(), name: id.into(), kind: "tao".into(), provider: "provider".into(),
            model: "model".into(), thinking_level: None, profile_id: None, history_from, active: true, snapshot: None,
        }
    }

    #[test]
    fn reopen_and_reuse_upgrade_default_derived_room_members_without_changing_their_routes() {
        let home = TempHome::new();
        let catalog = agents::migrate(Default::default());
        let mut temporary = member("temporary", 0);
        let mut saved = agents::snapshot(&catalog, "default").unwrap();
        saved.default_model = Some(AgentModelDefaults { provider: "provider".into(), model: "other-model".into(), thinking_level: "high".into() });
        temporary.model = "other-model".into();
        temporary.snapshot = Some(saved.clone());
        let mut named = member("named", 0);
        named.profile_id = Some("default".into());
        let mut shipped = saved.clone();
        shipped.configuration = crate::models::RuntimeConfiguration::new_profile();
        shipped.configuration.web.defaults_version = 1;
        shipped.configuration.web.search_enabled = true;
        let allow = shipped.configuration.tool_permissions["web_fetch"].clone();
        shipped.configuration.tool_permissions.insert("web_search".into(), allow);
        named.snapshot = Some(shipped.clone());
        let mut opted_in = member("explicit", 0);
        shipped.configuration.web.defaults_version = crate::models::WebConfiguration::DEFAULTS_VERSION;
        opted_in.snapshot = Some(shipped);
        let mut custom = member("custom",0);
        saved.profile_id = "research".into();
        custom.snapshot = Some(saved);
        let original = RoomFiles::open(home.0.clone()).unwrap()
            .create(Some("旧讨论"), vec![temporary, named, custom, opted_in]).unwrap();
        let path = home.0.join(format!("{}.json", original.id));
        let mut raw = serde_json::to_value(&original).unwrap();
        raw["members"][0]["snapshot"]["configuration"]["web"].as_object_mut().unwrap().remove("defaultsVersion");
        storage::write_json(&path, &raw, "旧聊天室").unwrap();
        let mut files = RoomFiles::open(home.0.clone()).unwrap();
        let upgraded = files.read(&original.id).unwrap();
        assert_eq!(upgraded.updated_at, original.updated_at);
        assert_eq!(upgraded.revision, original.revision + 1);
        for member in &upgraded.members[..2] {
            let snapshot = member.snapshot.as_ref().unwrap();
            assert_eq!(snapshot.configuration.web.provider, "mwmbl");
            assert!(snapshot.configuration.web.fetch_enabled && !snapshot.configuration.web.search_enabled);
            assert_eq!(snapshot.configuration.tool_permissions["web_fetch"].mode, "allow");
            assert_eq!(snapshot.default_model.as_ref().unwrap().thinking_level, "high");
        }
        assert_eq!(upgraded.members[0].model, "other-model");
        assert!(upgraded.members[0].profile_id.is_none());
        assert_eq!(upgraded.members[2].snapshot, original.members[2].snapshot);
        assert_eq!(upgraded.members[3].snapshot, original.members[3].snapshot);
        assert!(upgraded.members[3].snapshot.as_ref().unwrap().configuration.web.search_enabled);
        let reused = files.create(None, upgraded.copied_roster()).unwrap();
        assert!(reused.messages.is_empty());
        assert_eq!(reused.members[0].snapshot, upgraded.members[0].snapshot);
        assert_eq!(reused.members[3].snapshot, upgraded.members[3].snapshot);
        drop(files);
        let reopened = RoomFiles::open(home.0.clone()).unwrap().read(&original.id).unwrap();
        assert_eq!(reopened.revision, upgraded.revision);
        assert_eq!(reopened.members[0].snapshot, upgraded.members[0].snapshot);
    }

    #[test]
    fn temporary_members_freeze_the_selected_model_and_the_global_default_assistant() {
        let mut catalog = agents::migrate(Default::default());
        let mut second = catalog.profiles[0].clone();
        second.id = "research".into();
        second.name = "研究助手".into();
        second.revision = 8;
        second.configuration.system_prompt = "复核来源".into();
        second.configuration.conversation_prompt = "标明证据".into();
        second.configuration.web.fetch_enabled = true;
        second.configuration.tool_permissions.insert("web_fetch".into(), crate::models::ToolPermissionConfiguration {
            mode: "allow".into(), ..Default::default()
        });
        second.custom_tool_ids.push("library".into());
        second.default_model = Some(AgentModelDefaults { provider: "p".into(), model: "base".into(), thinking_level: "high".into() });
        catalog.tools.push(crate::models::CustomToolConfiguration {
            id: "library".into(), name: "library".into(), label: "资料库".into(), command: "echo example".into(), ..Default::default()
        });
        catalog.default_profile_id = second.id.clone();
        catalog.profiles.push(second);
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "provider":"p", "model":"base", "thinkingLevel":"low",
            "providers":[{"id":"p","name":"P","baseUrl":"https://example.org","api":"openai-responses",
                "models":[{"id":"base","name":"Base","reasoning":true},{"id":"swapped","name":"Other","reasoning":true},
                    {"id":"also-returned","name":"Also returned","reasoning":false}],"enabledModelIds":["base","swapped"]}]
        })).unwrap();
        let input = |profile_id: Option<&str>, model: &str| MemberInput {
            name: "席位".into(), kind: "tao".into(), profile_id: profile_id.map(str::to_owned), provider: "p".into(), model: model.into(), thinking_level: None,
        };
        let saved = resolve_room_member(input(None, "swapped"), Some(&catalog), &settings, 3).unwrap();
        assert!(saved.profile_id.is_none());
        assert_eq!(saved.model, "swapped");
        assert_eq!(saved.history_from, 3);
        let snapshot = saved.snapshot.as_ref().unwrap();
        assert_eq!(snapshot.profile_id, "research");
        assert_eq!(snapshot.revision, 8);
        assert_eq!(snapshot.configuration, agents::snapshot(&catalog, "research").unwrap().configuration);
        assert_eq!(snapshot.configuration.custom_tools[0].name, "library");
        assert_eq!(snapshot.configuration.tool_permissions["web_fetch"].mode, "allow");
        let effective = snapshot.default_model.as_ref().unwrap();
        assert_eq!((effective.provider.as_str(), effective.model.as_str(), effective.thinking_level.as_str()), ("p","swapped","high"));
        let named_input = MemberInput { thinking_level: Some("high".into()), ..input(Some("default"), "base") };
        let named = resolve_room_member(named_input, Some(&catalog), &settings, 0).unwrap();
        assert_eq!(named.effective_thinking_level(), Some("high"));
        assert_eq!(named.snapshot.as_ref().unwrap().profile_id, "default");
        assert_eq!(named.snapshot.as_ref().unwrap().default_model.as_ref().unwrap().thinking_level, "low");
        assert!(resolve_room_member(input(None,"also-returned"), Some(&catalog), &settings, 0).is_ok());
        assert!(resolve_room_member(input(None,"missing"), Some(&catalog), &settings, 0).is_err());
        let other_provider = MemberInput { provider: "other".into(), ..input(None, "swapped") };
        assert!(resolve_room_member(other_provider, Some(&catalog), &settings, 0).is_err());

        let home = TempHome::new();
        let dir = home.0.join("rooms");
        let mut files = RoomFiles::open(dir.clone()).unwrap();
        let named_room = files.create(None, vec![named.clone()]).unwrap();
        files.mutate(&named_room.id, |r| r.configure_member(&named.id, "p", "base", None, &settings)).unwrap();
        assert_eq!(files.read(&named_room.id).unwrap().members[0].effective_thinking_level(), Some("low"));
        let room = files.create(None, vec![saved.clone(), member("legacy",0)]).unwrap();
        let round = files.mutate(&room.id, |r| r.begin("round","旧记录", &[saved.id.clone()],None,false, &[])).unwrap();
        assert!(files.mutate(&room.id, |r| r.configure_member(&saved.id, "p", "base", Some("low"), &settings)).is_err());
        files.mutate(&room.id, |r| r.finish(&round.messages[1].id,"complete","旧回答",None,vec![],ReplyModel {
            actual_model:Some("swapped".into()),actual_provider:Some("p".into()),actual_thinking_level:Some("high".into()),..Default::default()
        })).unwrap();
        assert!(files.mutate(&room.id, |r| r.configure_member(&saved.id, "p", "unknown", Some("low"), &settings)).is_err());
        files.mutate(&room.id, |r| r.configure_member(&saved.id, "p", "base", Some("low"), &settings)).unwrap();
        drop(files);

        catalog.default_profile_id = "default".into();
        catalog.profiles[1].configuration.system_prompt = "后来的偏好".into();
        let mut reopened = RoomFiles::open(dir).unwrap();
        let restored = reopened.read(&room.id).unwrap();
        assert_eq!(restored.members[0].snapshot, saved.snapshot);
        assert_eq!(restored.members[0].model, "base");
        assert_eq!(restored.members[0].thinking_level.as_deref(), Some("low"));
        assert!(restored.members[1].snapshot.is_none());
        assert_eq!(restored.messages[1].actual_model.as_deref(), Some("swapped"));
        assert_eq!(restored.messages[1].actual_thinking_level.as_deref(), Some("high"));
        assert!(restored.public_view().members.iter().all(|m| m.snapshot.is_none()));
        let clone = reopened.create(None, restored.copied_roster()).unwrap();
        assert_eq!(clone.members[0].snapshot, saved.snapshot);
        assert_eq!(clone.members[0].history_from, 0);
        assert_eq!(clone.members[0].thinking_level.as_deref(), Some("low"));
        assert!(clone.messages.is_empty());
        let cleared = reopened.mutate(&room.id, |r| r.configure_member(&saved.id, "p", "base", None, &settings)).unwrap();
        assert!(cleared.members[0].thinking_level.is_none());
        assert_eq!(cleared.members[0].effective_thinking_level(), Some("high"));
        assert_eq!(cleared.members[0].snapshot, saved.snapshot);
        assert_eq!(reopened.read(&room.id).unwrap().members[0].effective_thinking_level(), Some("high"));
        let mut joined = resolve_room_member(input(None, "swapped"), Some(&catalog), &settings, restored.messages.len()).unwrap();
        joined.name = "新席位".into();
        let updated = reopened.mutate(&room.id, |r| r.add(vec![joined])).unwrap();
        assert_eq!(updated.members[2].snapshot.as_ref().unwrap().profile_id, "default");
        assert_eq!(updated.members[2].history_from, 2);
    }

    #[test]
    fn attachment_only_round_persists_one_snapshot_and_can_be_quoted_after_restart() {
        let home = TempHome::new();
        let dir = home.0.join("rooms");
        let mut files = RoomFiles::open(dir.clone()).unwrap();
        let room = files.create(None, vec![member("a",0),member("b",0)]).unwrap();
        let file = RoomAttachment { name:"简报.md".into(),extension:"md".into(),size:30,text:"只共享的原文".into(),note:"".into() };
        let attachments = vec![file.clone()];
        let started = files.mutate(&room.id,|r| r.begin("r","",&["b".into()],None,false,&attachments)).unwrap();
        assert_eq!(started.messages.len(), 2);
        assert_eq!(started.title, file.name);
        assert_eq!(started.messages[0].attachments, attachments);
        assert!(started.messages[1].attachments.is_empty());
        assert_eq!(started.messages[1].member_id.as_deref(), Some("b"));
        drop(files);
        let mut reopened = RoomFiles::open(dir).unwrap();
        let loaded = reopened.read(&room.id).unwrap();
        assert_eq!(loaded.messages[0].attachments, attachments);
        assert_eq!(loaded.messages[1].status, "interrupted");
        assert!(reopened.mutate(&room.id,|r| r.begin("r","",&[],None,false,&attachments)).is_err());
        let quoted = reopened.mutate(&room.id,|r| r.begin("next","请核对",&["a".into()],Some(&loaded.messages[0].id),false,&[])).unwrap();
        assert_eq!(quoted.messages.len(),4);
        assert!(validate_attachments(&vec![file.clone();9]).is_err());
        let large = RoomAttachment {text:"文".repeat(12000), ..file.clone()};
        assert!(validate_attachments(&vec![large;3]).is_err());
        assert!(validate_attachments(&[RoomAttachment {name:"C:/local/secret.md".into(),..file}]).is_err());
    }

    #[test]
    fn concurrent_replies_merge_into_the_same_round() {
        let home = TempHome::new();
        let store = RoomStore::default();
        let room = store.with(&home.0, |files| files.create(None, vec![member("a",0),member("b",0)])).unwrap();
        let started = store.with(&home.0, |files| files.mutate(&room.id, |room| room.begin("r", "同一个问题", &[], None, false, &[]))).unwrap();
        assert_eq!(started.title, "同一个问题");
        assert_eq!(started.messages.len(), 3);
        assert!(store.with(&home.0, |files| files.remove(&room.id)).is_err());
        assert!(store.with(&home.0, |files| files.mutate(&room.id, |room| room.remove("a"))).is_err());
        let both = Barrier::new(2);
        std::thread::scope(|scope| {
            for reply in &started.messages[1..] {
                let store = &store;
                let home = &home.0;
                let room_id = &room.id;
                let both = &both;
                scope.spawn(move || {
                    both.wait();
                    store.with(home, |files| files.mutate(room_id, |room|
                        room.finish(&reply.id, "complete", reply.member_id.as_deref().unwrap(), None, vec![], ReplyModel::default())
                    )).unwrap();
                });
            }
        });
        let done = store.with(&home.0, |files| files.read(&room.id)).unwrap();
        assert_eq!(done.revision, started.revision + 2);
        assert_eq!((&done.messages[1].content, &done.messages[2].content), (&"a".to_owned(), &"b".to_owned()));
        assert!(store.with(&home.0, |files| files.mutate(&room.id, |room| room.begin("r", "重试", &[], None, false, &[]))).is_err());
        assert!(store.with(&home.0, |files| files.mutate(&room.id, |room|
            room.finish(&done.messages[1].id, "complete", "迟到", None, vec![], ReplyModel::default())
        )).is_err());
    }

    #[test]
    fn recovery_preserves_partial_and_final_text_and_is_idempotent() {
        let home = TempHome::new();
        let store = RoomStore::default();
        let room = store.with(&home.0, |files| files.create(None,vec![member("a",0),member("b",0)])).unwrap();
        let started = store.with(&home.0, |files| files.mutate(&room.id, |room| room.begin("r", "主题", &[], None, false, &[]))).unwrap();
        let first = &started.messages[1].id;
        let second = &started.messages[2].id;
        let saved = store.with(&home.0, |files| {
            files.partial(&room.id, first, "第一段，第二段")?;
            files.partial(&room.id, first, "第一段")?;
            files.partial(&room.id, first, "另一条不同的回复。")?;
            assert_eq!(files.read(&room.id)?.revision, started.revision);
            files.mutate(&room.id, |room| room.finish(second,"complete","完整答复",None,vec![],ReplyModel {actual_model:Some("observed-model".into()),actual_provider:Some("observed-provider".into()),..Default::default()}))
        }).unwrap();
        assert!(RoomStore::default().with(&home.0, |files| files.list()).is_err());
        drop(store);
        let reopened = RoomStore::default();
        let recovered = reopened.with(&home.0, |files| files.list()).unwrap().pop().unwrap();
        assert_eq!(recovered.revision,saved.revision + 1);
        assert_eq!(recovered.messages[1].status, "interrupted");
        assert_eq!(recovered.messages[1].content, "第一段，第二段");
        assert_eq!(recovered.messages[2].status, "complete");
        assert_eq!(recovered.messages[2].actual_model.as_deref(), Some("observed-model"));
        assert_eq!(recovered.messages[2].actual_provider.as_deref(), Some("observed-provider"));
        reopened.with(&home.0, |files| files.partial(&room.id, first, "第一段，第二段，第三段")).unwrap();
        drop(reopened);
        let stable = RoomStore::default().with(&home.0, |files| files.read(&room.id)).unwrap();
        assert_eq!(stable.revision, recovered.revision);
        assert_eq!(stable.messages[1].content, recovered.messages[1].content);
    }

    #[test]
    fn explicit_stop_and_failed_reply_keep_output_and_reject_late_completion() {
        let home = TempHome::new();
        let mut files = RoomFiles::open(home.0.join("rooms")).unwrap();
        let room = files.create(None,vec![member("a",0),member("b",0)]).unwrap();
        let started = files.mutate(&room.id, |room| room.begin("r", "主题", &[], None, false, &[])).unwrap();
        let first = &started.messages[1].id;
        let second = &started.messages[2].id;
        files.partial(&room.id, first, "停止前的文字").unwrap();
        files.partial(&room.id, second, "错误前的文字").unwrap();
        files.mutate(&room.id, |room| room.finish(second,"failed","", Some("外部程序退出"), vec![], ReplyModel::default())).unwrap();
        let stopped = files.mutate(&room.id, |room| Ok(room.interrupt(Some("r"),"用户已停止本轮讨论"))).unwrap();
        assert_eq!(stopped.messages[1].content, "停止前的文字");
        assert_eq!(stopped.messages[1].status, "interrupted");
        assert_eq!(stopped.messages[2].content, "错误前的文字");
        assert_eq!(stopped.messages[2].status, "failed");
        assert!(files.mutate(&room.id, |room| room.finish(first,"complete","后到的终稿", None, vec![], ReplyModel::default())).is_err());
        assert_eq!(files.read(&room.id).unwrap().revision,stopped.revision);
    }

    #[test]
    fn discussion_follows_the_actual_speaking_order() {
        let home = TempHome::new();
        let mut files = RoomFiles::open(home.0.join("rooms")).unwrap();
        let mut room = files.create(None,vec![member("a",0),member("b",0),member("c",0)]).unwrap();
        room.begin("independent", "首问", &["a".into()], None, false, &[]).unwrap();
        assert!(room.messages[1].speaking);
        let original_answer = room.messages[1].id.clone();
        room.finish(&original_answer, "complete", "独立答复", None, vec![], ReplyModel::default()).unwrap();
        room.begin("discussion", "", &[], None, true, &[]).unwrap();
        assert!(room.messages[2..].iter().all(|m| !m.speaking));
        let c_id = room.messages[4].id.clone();
        assert!(room.start_speaker(&c_id).unwrap());
        assert_eq!(room.messages[2].id, c_id);
        assert!(room.messages[2].speaking);
        assert!(!room.start_speaker(&c_id).unwrap());
        let a_id = room.messages[3].id.clone();
        assert!(room.start_speaker(&a_id).is_err());
        let references = vec![
            RoomSource { title: "研究".into(), url: "https://example.org/paper".into() },
            RoomSource { title: "重复".into(), url: "https://example.org/paper".into() },
            RoomSource { title: "无效".into(), url: "file:///tmp/source".into() },
        ];
        room.finish(&c_id, "complete", "已回应，@a 请核对。", None, references, ReplyModel::default()).unwrap();
        assert_eq!(room.messages[2].sources.len(), 1);
        assert!(room.start_speaker(&a_id).unwrap());
        assert_eq!(room.messages[2].id, c_id);
        assert!(!room.messages[2].speaking);
        assert!(room.messages[3].speaking);
        assert!(room.interrupt(Some("discussion"), "停止"));
        assert!(room.messages.iter().all(|m| !m.speaking));
        assert!(room.start_speaker(&a_id).is_err());
    }

    #[test]
    fn room_clone_resets_identity_history_and_workspace_and_preserves_configuration() {
        let home = TempHome::new();
        let mut files = RoomFiles::open(home.0.join("rooms")).unwrap();
        let mut a = member("a",0);
        a.profile_id = Some("saved".into());
        a.snapshot = Some(AgentSnapshot{profile_id:"saved".into(),name:"旧配置".into(),revision:9,configuration:Default::default(),default_model:None});
        let room = files.create(Some("原房间"), vec![a, member("old",0)]).unwrap();
        let updated = files.mutate(&room.id, |room| {
            room.workspace_path = storage::normalize_workspace_path(home.0.to_str().unwrap())?;
            room.pinned = true;
            room.begin("r", "问题", &["a".into()], None, false, &[])
        }).unwrap();
        let answer_id = updated.messages[1].id.clone();
        let source = files.mutate(&room.id,|room| {
            room.finish(&answer_id, "complete", "答复", None, vec![], ReplyModel::default())?;
            room.remove("old")?;
            room.add(vec![member("joined",room.messages.len())])
        }).unwrap();
        assert_eq!(source.members.last().unwrap().history_from, 2);
        assert!(source.public_view().members.iter().all(|m| m.snapshot.is_none()));
        let cloned = files.create(None, source.copied_roster()).unwrap();
        assert_eq!(cloned.members.len(), 2);
        assert_eq!(cloned.members[0].snapshot,source.members[0].snapshot);
        assert_ne!(cloned.members[0].id,source.members[0].id);
        assert!(cloned.members.iter().all(|m| m.history_from == 0 && m.active));
        assert!(cloned.messages.is_empty() && cloned.workspace_path.is_empty() && !cloned.pinned);
        assert!(files.mutate(&cloned.id, |r| r.begin("r", "新题", &[], Some(&answer_id), false, &[])).is_err());
        assert!(files.mutate(&room.id, |r| r.begin("bad", "问旧成员", &["old".into()], None, false, &[])).is_err());
        assert!(files.mutate(&room.id, |r| r.add(vec![member("A", 0)])).is_err());
        let continued = files.mutate(&room.id, |r| r.begin("next", "", &["joined".into()], Some(&answer_id), true, &[])).unwrap();
        assert_eq!(continued.messages.len(),3);
        assert_eq!(continued.messages[2].quote_id.as_deref(), Some(answer_id.as_str()));
        assert!(files.read("../escape").is_err());
        files.remove(&cloned.id).unwrap();
        assert_eq!(files.list().unwrap().len(), 1);
    }
}
