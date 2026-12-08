import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ComponentProps, CSSProperties, ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { roomChoices, type ChatRoom as RoomRecord, type RoomAttachment, type RoomCodexStatus, type RoomMemberDirectory, type RoomMemberInput, type RoomMemberModel, type RoomMessage } from "./chat-rooms";
import { safeMarkdownHref } from "./MarkdownContent";
import { RoomAvatar, RoomReplyBody, roomSpeakerHues } from "./RoomReplyBody";
import { memberBackend, RoomMemberPicker } from "./RoomMemberPicker";
import { RoomMemberEditor, useCodexDirectory } from "./RoomMemberModel";
import { thinkingLevelLabel } from "./provider-models";
import { findRoomMentions } from "./room-mentions";
import { useFollowScroll } from "./useFollowScroll";
import "./chat-room.css";

export interface ChatRoomProps {
  room: RoomRecord | null;
  codex: RoomCodexStatus;
  onRefreshCodex: () => void;
  busy: boolean;
  onCreate: (members: RoomMemberInput[], title: string) => Promise<void>;
  onSend: (text: string, memberIds: string[], quoteId?: string, attachments?: RoomAttachment[]) => Promise<void>;
  onDiscuss: () => Promise<void>;
  onStop: () => Promise<void>;
  onAdd: (members: RoomMemberInput[], history: "all" | "new") => Promise<void>;
  onRemove: (id: string) => Promise<void>;
  onConfigure: (id: string, model: RoomMemberModel) => Promise<void>;
  onReuse: () => Promise<void>;
  onRename: (title: string) => Promise<void>;
  onWorkspace: (clear: boolean) => Promise<void>;
  filesOpen: boolean;
  onOpenFiles: () => void;
}

function useRoomActions() {
  const inFlight = useRef(new Set<string>());
  const [pending, setPending] = useState<string[]>([]);
  const [error, setError] = useState("");
  const run = useCallback(async (key: string, action: () => Promise<void>) => {
    if (inFlight.current.has(key)) return;
    inFlight.current.add(key);
    setPending([...inFlight.current]);
    setError("");
    try {
      await action();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      inFlight.current.delete(key);
      setPending([...inFlight.current]);
    }
  }, []);
  return { run, error, pending };
}

function ErrorNotice({ message }: { message: string }) {
  return message ? <p className="room-error" role="alert">{message}</p> : null;
}

function RoomDialog({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  const id = useId();
  useEffect(() => {
    const dialog = ref.current;
    dialog?.showModal();
    return () => dialog?.close();
  }, []);
  return <dialog className="room-dialog" ref={ref} aria-labelledby={id} onCancel={(event) => { event.preventDefault(); onClose(); }}
    onClick={(event) => { if (event.target === event.currentTarget) onClose(); }}>
    <div className="room-dialog-content">
      <header className="room-dialog-head"><h2 id={id}>{title}</h2><button type="button" onClick={onClose} className="room-icon" aria-label="关闭">×</button></header>
      {children}
    </div>
  </dialog>;
}

function SavedMemberDirectory({ children }: { children: (directory: RoomMemberDirectory, stale: boolean) => ReactNode }) {
  const [directory, setDirectory] = useState<RoomMemberDirectory | null>(null);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let latest = 0;
    function refresh() {
      const request = ++latest;
      void invoke<RoomMemberDirectory>("get_room_member_directory").then((saved) => {
        if (request !== latest) return;
        setDirectory(saved);
        setError("");
      }).catch((cause) => {
        if (request === latest) setError("读取已保存的成员名单失败：" + String(cause));
      });
    }
    refresh();
    window.addEventListener("focus", refresh);
    return () => { ++latest; window.removeEventListener("focus", refresh); };
  }, [retry]);
  return <>
    {error && <div role="alert" className="room-error">{error} <button type="button" className="room-text-action" onClick={() => setRetry((n) => n + 1)}>重新读取</button></div>}
    {directory ? children(directory, !!error) :
      !error && <p role="status" className="room-muted">正在读取成员名单…</p>}
  </>;
}

function SavedMemberPicker(props: Omit<ComponentProps<typeof RoomMemberPicker>, "choices" | "directory">) {
  useCodexDirectory(props.onRefreshCodex);
  return <SavedMemberDirectory>{(directory, stale) => <RoomMemberPicker {...props} busy={props.busy || stale} directory={directory}
    choices={roomChoices(directory.catalog, directory.settings, props.codex)} />}</SavedMemberDirectory>;
}

function RoomCreate({ codex, onCreate, onRefreshCodex }: ChatRoomProps) {
  const { run, pending, error } = useRoomActions();
  return <section className="room-view">
    <header className="room-header"><h1>新建聊天室</h1></header>
    <div className="room-create-scroll"><div className="room-create-inner">
      <h2>邀请成员</h2><p className="room-intro">可以同时邀请多位助手，讨论中也能继续加人。</p>
      <SavedMemberPicker codex={codex} onRefreshCodex={onRefreshCodex} creating busy={pending.includes("create")}
        onSubmit={(members, title) => { void run("create", () => onCreate(members, title)); }} />
      <ErrorNotice message={error} />
    </div></div>
  </section>;
}

type SessionProps = Omit<ChatRoomProps, "room"> & { room: RoomRecord };
type Panel = "members" | "invite" | "settings" | "editMember" | null;

function excerpt(message: RoomMessage) {
  return (message.content || message.attachments?.map((f) => f.name).join("、") || message.error || "发言").replace(/\s+/g, " ").trim().slice(0, 140);
}

function RoomSession({ room, codex, busy, onSend, onStop, onDiscuss, onAdd, onRemove, onConfigure, onRefreshCodex, onRename, onReuse, onWorkspace, filesOpen, onOpenFiles }: SessionProps) {
  const [panel, setPanel] = useState<Panel>(null);
  const [editingId, setEditingId] = useState("");
  const editing = room.members.find((member) => member.id === editingId && member.active);
  const [draft, setDraft] = useState("");
  const [attachments, setAttachments] = useState<RoomAttachment[]>([]);
  const [recipients, setRecipients] = useState<string[]>([]);
  const [pickingRecipients, setPickingRecipients] = useState(false);
  const [quoteId, setQuoteId] = useState<string>();
  const [title, setTitle] = useState(room.title);
  const [copied, setCopied] = useState<string>();
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const messageNodes = useRef(new Map<string, HTMLElement>());
  const recipientToggleRef = useRef<HTMLButtonElement>(null);
  const recipientBoxRef = useRef<HTMLDivElement>(null);
  const { error, pending, run } = useRoomActions();
  const { viewportRef, following, scrollToLatest, pauseFollowing, ...scrollEvents } = useFollowScroll(room.id, true);
  const speakerHues = useMemo(() => roomSpeakerHues(room.members), [room.members]);
  const active = room.members.filter((member) => member.active);
  const activeIds = active.map((member) => member.id);
  const typedTargets = findRoomMentions(draft, active);
  const targets = [...new Set([...recipients.filter((id) => activeIds.includes(id)), ...typedTargets])];
  const memberById = new Map(room.members.map((member) => [member.id, member]));
  const messagesById = new Map(room.messages.map((message) => [message.id, message]));
  const questionsByRound = new Map(room.messages.filter((message) => message.role === "user").map((message) => [message.roundId, message]));
  const quoted = quoteId && messagesById.get(quoteId);
  const hasOpinion = room.messages.some((message) => message.role === "assistant" && message.status === "complete" && message.content.trim());
  const starting = pending.includes("send") || pending.includes("discuss");
  const choosing = pending.includes("attachments");
  const remainingCharacters = 24000 - attachments.reduce((sum, file) => sum + Array.from(file.text).length, 0);
  const rosterLocked = busy || starting || pending.some((key) => ["add", "remove", "reuse", "configure"].includes(key));

  useEffect(() => {
    const viewport = viewportRef.current;
    function revealMatch(event: Event) {
      const reply = event.target instanceof Element ? event.target.closest<HTMLDetailsElement>(".room-long-reply") : null;
      if (reply) { pauseFollowing(); reply.open = true; }
    }
    viewport?.addEventListener("beforematch", revealMatch, true);
    return () => viewport?.removeEventListener("beforematch", revealMatch, true);
  }, [viewportRef, pauseFollowing]);

  useLayoutEffect(() => {
    const input = inputRef.current;
    if (input) { input.style.height = "auto"; input.style.height = input.scrollHeight + "px"; }
  }, [draft]);
  useEffect(() => {
    if (!pickingRecipients) return;
    const dismiss = (event: PointerEvent) => {
      if (event.target instanceof Node && !recipientBoxRef.current?.contains(event.target)) setPickingRecipients(false);
    };
    document.addEventListener("pointerdown", dismiss);
    return () => document.removeEventListener("pointerdown", dismiss);
  }, [pickingRecipients]);
  useEffect(() => {
    if (!copied) return;
    const handle = window.setTimeout(() => setCopied(undefined), 1800);
    return () => window.clearTimeout(handle);
  }, [copied]);

  function authorOf(message: RoomMessage) {
    return message.role === "user" ? "你" : memberById.get(message.memberId || "")?.name || "已移出的成员";
  }
  function focusDraft() { inputRef.current?.focus(); }
  function reference(message: RoomMessage, targetId?: string) {
    setQuoteId(message.id);
    if (targetId) setRecipients([targetId]);
    setPickingRecipients(false);
    focusDraft();
  }
  function jumpTo(id: string) {
    const node = messageNodes.current.get(id);
    if (!node) return;
    pauseFollowing();
    const folded = node.querySelector<HTMLDetailsElement>(".room-long-reply");
    if (folded) folded.open = true;
    node.scrollIntoView({ block: "start" });
    node.focus({ preventScroll: true });
  }
  const copyMessageText = useCallback((text: string, key: string) => {
    void run("copy", async () => { await navigator.clipboard.writeText(text); setCopied(key); });
  }, [run]);
  function send() {
    const text = draft.trim();
    if ((!text && !attachments.length) || busy || starting || choosing || !active.length) return;
    void run("send", async () => {
      setDraft("");
      setAttachments([]);
      setQuoteId(undefined);
      setRecipients([]);
      setPickingRecipients(false);
      scrollToLatest();
      try {
        await onSend(text, targets, quoteId, attachments);
      } catch (cause) {
        setDraft((newDraft) => newDraft || text);
        setAttachments(attachments);
        setQuoteId((newQuote) => newQuote || quoteId);
        setRecipients((newRecipients) => newRecipients.length ? newRecipients : recipients);
        throw cause;
      }
    });
  }

  return <section className="room-view" aria-label="聊天室">
    <header className="room-header"><div className="room-heading"><h1 title={room.title}>{room.title || "新聊天室"}</h1>
      {room.workspacePath && <small title={room.workspacePath}>{room.workspacePath.split(/[\\/]/).filter(Boolean).pop() || room.workspacePath}</small>}
    </div>
      <div className="room-header-actions">
        <button type="button" className="room-secondary" aria-expanded={filesOpen} onClick={onOpenFiles} title="浏览聊天室工作区文件">工作区文件</button>
        <button className="room-secondary" onClick={() => setPanel("members")}>成员 · {active.length}</button>
        <button className="room-icon room-more" aria-label="房间选项" title="房间选项" onClick={() => { setTitle(room.title); setPanel("settings"); }}>···</button>
      </div>
    </header>
    <div className="room-viewport" ref={viewportRef} {...scrollEvents} aria-label="公开讨论记录" tabIndex={0}>
      <div className="room-thread">
        {!room.messages.length && <div className="room-empty"><h2>{active.length ? "想和大家讨论什么？" : "邀请成员开始讨论"}</h2>
          <p>{active.length ? active.map(({ name }) => name).join("、") + " 已加入。" : "点开成员列表，选择本题的参与者。"}</p></div>}
        {room.messages.map((message, index) => {
          const member = memberById.get(message.memberId || "");
          const original = message.quoteId && messagesById.get(message.quoteId);
          const isUser = message.role === "user";
          const author = authorOf(message);
          const canQuote = (!!message.content || !!message.attachments?.length) && message.status !== "pending";
          const mentioned = isUser || !canQuote ? [] : findRoomMentions(message.content, active).filter((id) => id !== member?.id);
          const question = questionsByRound.get(message.roundId);
          const canRetry = member?.active && ["failed", "interrupted"].includes(message.status);
          const sources = message.sources?.filter(({ url }) => /^https?:\/\//i.test(url) && safeMarkdownHref(url));
          return <article key={message.id} className={`room-message${isUser ? " by-user" : ""}`} tabIndex={-1} aria-label={`${author}的发言`}
            style={{ "--speaker-hue": speakerHues.get(member?.id || "") ?? 155 } as CSSProperties}
            ref={(node) => { if (node) messageNodes.current.set(message.id, node); else messageNodes.current.delete(message.id); }}>
            {!question && !isUser && room.messages[index - 1]?.roundId !== message.roundId && <p className="room-round-label">成员互评</p>}
            <RoomAvatar name={author} isUser={isUser} />
            <div className="room-message-main">
            <header className="room-author"><strong>{author}</strong>
              {member && <span>{[member.kind === "codex" ? "Codex CLI" : "Tao",
                message.actualProvider && message.actualProvider !== "codex" ? message.actualProvider : "",
                message.actualModel, message.actualThinkingLevel ? "思考 " + thinkingLevelLabel(message.actualThinkingLevel)
                  : message.requestedThinkingLevel ? "请求强度 " + thinkingLevelLabel(message.requestedThinkingLevel) : "",
                member.active ? "" : "已移出"].filter(Boolean).join(" · ")}</span>}
              {isUser && message.targetIds?.length > 0 && <span>发给 {message.targetIds.map((id) => memberById.get(id)?.name || "原成员").join("、")}</span>}
            </header>
            {original && <button className="room-reference" onClick={() => jumpTo(original.id)} title="查看所引用的原话">引用 {authorOf(original)} · {excerpt(original)}</button>}
            {!!message.attachments?.length && <div className="room-shared-files" aria-label="已共享附件">{message.attachments.map((file, index) =>
              <details key={index}><summary>{file.name} · {Array.from(file.text).length.toLocaleString()} 字符</summary>
                {file.note && <small>{file.note}</small>}<pre>{file.text}</pre></details>)}</div>}
            {message.content && (isUser ? <p className="room-user-text">{message.content}</p> :
              <RoomReplyBody message={message} copiedKey={copied} onRead={pauseFollowing} onCopy={copyMessageText} />)}
            {message.status === "pending" && <small className="room-progress" role="status">{message.speaking === false ? "等候发言" : "正在作答…"}</small>}
            {message.status === "interrupted" && <small className="room-progress">已停止</small>}
            {message.status === "failed" && <small className="room-error">回答失败{message.error ? " · " + message.error : ""}</small>}
            {!!sources?.length && <ul className="room-sources" aria-label="本次回答的来源">{sources.map((source, index) =>
              <li key={source.url + index}><a href={source.url} target="_blank" rel="noreferrer">{source.title || source.url}</a></li>)}</ul>}
            {(canQuote || canRetry) && <div className="room-message-actions">
              {canQuote && <button type="button" onClick={() => reference(message)}>引用</button>}
              {canQuote && message.content && <button type="button" onClick={() => copyMessageText(message.content, message.id)}>{copied === message.id ? "已复制" : "复制"}</button>}
              {canRetry && <button type="button" disabled={busy || starting} onClick={() => {
                scrollToLatest();
                void run("send", () => onSend(question?.content ?? "请继续回应大家上一轮的观点。", [member.id], question?.quoteId || undefined, question?.attachments));
              }}>请 {author} 重答</button>}
              {mentioned.map((id) => <button type="button" key={id} onClick={() => {
                reference(message, id);
                setDraft((previous) => previous || "请回应这条发言。");
              }}>请 {memberById.get(id)?.name} 回应</button>)}
            </div>}
            </div>
          </article>;
        })}
      </div>
    </div>
    <div className="room-bottom">
      {!following && <button className="room-latest room-secondary" onClick={scrollToLatest}>回到最新发言 ↓</button>}
      {!panel && <ErrorNotice message={error} />}
      <div className="room-composer">
        {!!attachments.length && <div className="room-draft-files room-shared-files" aria-label="待共享附件">{attachments.map((file, index) =>
          <div className="room-draft-file" key={index}><details><summary>{file.name} · 将共享 {Array.from(file.text).length.toLocaleString()} 字符</summary>
            {file.note && <small>{file.note}</small>}<pre>{file.text}</pre></details>
            <button type="button" className="room-icon" aria-label={`移除附件 ${file.name}`} disabled={choosing}
              onClick={() => setAttachments((files) => files.filter((_, i) => i !== index))}>×</button></div>)}</div>}
        {quoted && <div className="room-quote-preview"><button className="room-reference" onClick={() => jumpTo(quoted.id)}>引用 {authorOf(quoted)} · {excerpt(quoted)}</button>
          <button className="room-icon" aria-label="取消引用" onClick={() => setQuoteId(undefined)}>×</button></div>}
        <textarea ref={inputRef} rows={1} value={draft} onChange={(event) => setDraft(event.target.value)}
          aria-label="讨论消息" placeholder={busy ? "可以先写下追问…" : "向成员提问，或输入 @成员名 点名…"}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing && event.nativeEvent.keyCode !== 229) { event.preventDefault(); send(); }
          }} />
        <div className="room-composer-bar">
          <button type="button" className="room-text-action" aria-label="添加聊天室附件" disabled={choosing || starting || attachments.length >= 8 || remainingCharacters <= 0}
            title="分享文本、代码、PDF 文字层或 DOCX 正文。PDF 最多前 5 页，每条消息合计最多 24,000 字符。"
            onClick={() => { void run("attachments", async () => {
              const files = await invoke<RoomAttachment[]>("choose_room_attachments", { remainingFiles: 8 - attachments.length, remainingCharacters });
              setAttachments((current) => [...current, ...files]);
            }); }}>{choosing ? "读取附件中…" : "添加附件"}</button>
          <div className="room-recipients" ref={recipientBoxRef} onKeyDown={(event) => {
            if (event.key === "Escape" && pickingRecipients) { setPickingRecipients(false); recipientToggleRef.current?.focus(); }
          }}>
            <button className="room-target-button" ref={recipientToggleRef} type="button" aria-expanded={pickingRecipients}
              onClick={() => setPickingRecipients(!pickingRecipients)}>
              {targets.length ? "发给 " + targets.map((id) => memberById.get(id)?.name).join("、") : "发给全体"} ▾
            </button>
            {pickingRecipients && <fieldset className="room-recipient-popover"><legend>本轮由谁回答</legend>
              <button type="button" className="room-text-action" disabled={!!typedTargets.length} onClick={() => { setRecipients([]); setPickingRecipients(false); focusDraft(); }}>发给全体</button>
              {active.map((member) => <label className="room-recipient" key={member.id}>
                <input type="checkbox" checked={targets.includes(member.id)} disabled={typedTargets.includes(member.id)}
                  onChange={() => setRecipients(recipients.includes(member.id) ? recipients.filter((id) => id !== member.id) : [...recipients, member.id])} />
                <span>{member.name}<small>{typedTargets.includes(member.id) ? "正文中已点名" : memberBackend(member)}</small></span>
              </label>)}
            </fieldset>}
          </div>
          <div className="room-send-actions">
            {!busy && hasOpinion && active.length > 1 && <button type="button" className="room-text-action" disabled={starting}
              title="每位成员依次回应一次" onClick={() => { void run("discuss", onDiscuss); }}>继续讨论</button>}
            {busy ? <button className="room-primary" disabled={pending.includes("stop")} onClick={() => { void run("stop", onStop); }}>
              {pending.includes("stop") ? "正在停止" : "停止"}</button> :
              <button className="room-primary" disabled={(!draft.trim() && !attachments.length) || !active.length || starting || choosing} onClick={send}>发送</button>}
          </div>
        </div>
      </div>
    </div>
    {panel && <RoomDialog title={panel === "members" ? "房间成员" : panel === "invite" ? "邀请成员" :
      panel === "editMember" ? (editing?.name || "成员") + " 的模型设置" : "房间选项"} onClose={() => setPanel(null)}>
      {panel === "settings" && <>
        <form onSubmit={(event) => { event.preventDefault(); if (title.trim()) void run("rename", async () => { await onRename(title.trim()); setPanel(null); }); }}>
          <label className="room-field">房间名称<input value={title} required onChange={(event) => setTitle(event.target.value)} /></label>
          <div className="room-form-actions"><button className="room-primary" disabled={!title.trim() || pending.includes("rename")}>保存名称</button></div>
        </form>
        <div className="room-dialog-divider room-workspace"><strong>工作区</strong><small>{room.workspacePath || "未关联项目"}</small>
          <button className="room-secondary" disabled={pending.includes("workspace")}
            onClick={() => { void run("workspace", () => onWorkspace(false)); }}>{room.workspacePath ? "更换工作区" : "关联工作区"}</button>
          {room.workspacePath && <button className="room-text-action" disabled={pending.includes("workspace")}
            onClick={() => { void run("workspace", () => onWorkspace(true)); }}>解除工作区关联</button>}
        </div>
        <div className="room-dialog-divider"><button className="room-secondary" disabled={rosterLocked || !active.length}
          onClick={() => { void run("reuse", onReuse); }}>用同样成员开新房</button></div>
      </>}
      {panel === "members" && <>
        <ul className="room-roster">{room.members.map((member) => <li key={member.id}><div><strong>{member.name}</strong>
          <small>{memberBackend(member)}{member.thinkingLevel ? " · 思考 " + thinkingLevelLabel(member.thinkingLevel) : ""}
            {" · "}{member.active ? member.historyFrom > 0 ? "从加入时开始" : "共享本题已有记录" : "已移出"}</small></div>
          {member.active && <div className="room-roster-actions">
            <button type="button" className="room-text-action" aria-label={`调整 ${member.name} 的模型设置`} disabled={rosterLocked}
              onClick={() => { setEditingId(member.id); setPanel("editMember"); }}>模型设置</button>
            <button type="button" className="room-text-action" aria-label={`移出 ${member.name}`} disabled={rosterLocked}
              onClick={() => { void run("remove", () => onRemove(member.id)); }}>移出</button></div>}</li>)}</ul>
        <div className="room-form-actions"><button className="room-primary" disabled={rosterLocked} onClick={() => setPanel("invite")}>邀请成员</button></div>
      </>}
      {panel === "invite" && <SavedMemberPicker codex={codex} onRefreshCodex={onRefreshCodex} existingNames={active.map(({ name }) => name)} busy={rosterLocked}
        onSubmit={(members, _title, history) => { void run("add", async () => { await onAdd(members, history); setPanel("members"); }); }} />}
      {panel === "editMember" && (editing ? <SavedMemberDirectory>{(directory, stale) =>
        <RoomMemberEditor key={editing.id} member={editing} directory={directory} codex={codex} onRefreshCodex={onRefreshCodex} busy={rosterLocked || stale}
          onCancel={() => setPanel("members")} onSave={(model) => { void run("configure", async () => {
            await onConfigure(editing.id, model); setPanel("members");
          }); }}/>}</SavedMemberDirectory> : <p role="status">这位成员已移出聊天室。</p>)}
      <ErrorNotice message={error}/>
    </RoomDialog>}
  </section>;
}

export default function ChatRoom(props: ChatRoomProps) {
  return props.room ? <RoomSession {...props} room={props.room} key={props.room.id} /> : <RoomCreate {...props} />;
}
