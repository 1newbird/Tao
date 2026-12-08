import { useEffect, useId, useRef, useState } from "react";
import type { ChatRoom } from "./chat-rooms";
import { ProfileActionMenu } from "./ProfileMenu";

export function RoomIcon() {
  return <svg aria-hidden="true" width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round"><path d="M3 4.5h13v9H8l-4.5 3v-3H3z"/><path d="M18.5 8H21v10h-2v2.5L15 18H9v-2"/></svg>;
}

function RenameRoomDialog({ initialTitle, onRename, onClose }: {
  initialTitle: string; onRename: (title: string) => Promise<void>; onClose: () => void;
}) {
  const [draft, setDraft] = useState(initialTitle);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const inFlight = useRef(false);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const headingId = useId();
  const title = draft.trim();
  const invalid = Array.from(title).length > 120 ? "名称最多可输入 120 个字符。" : "";
  useEffect(() => {
    const dialog = dialogRef.current;
    dialog?.showModal();
    inputRef.current?.select();
    return () => { dialog?.close(); };
  }, []);

  async function submit() {
    if (inFlight.current || !title || invalid) return;
    if (title === initialTitle) { onClose(); return; }
    inFlight.current = true;
    setSaving(true);
    setError("");
    try { await onRename(title); onClose(); }
    catch (reason) { setError("重命名失败：" + String(reason)); }
    finally { inFlight.current = false; setSaving(false); }
  }
  return <dialog className="room-rename-dialog" ref={dialogRef} aria-labelledby={headingId}
    onCancel={(event) => { event.preventDefault(); if (!inFlight.current) onClose(); }}
    onKeyDown={(event) => {
      if (event.key === "Escape") event.stopPropagation();
      if (event.key === "Enter" && (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229)) event.preventDefault();
    }}>
    <form onSubmit={(event) => { event.preventDefault(); void submit(); }}>
      <h2 id={headingId}>重命名聊天室</h2>
      <label className="setting-field"><span>聊天室名称</span><input ref={inputRef} autoFocus value={draft} disabled={saving}
        aria-invalid={!!invalid} onChange={(event) => { setDraft(event.currentTarget.value); setError(""); }} /></label>
      {(invalid || error) && <p className="room-rename-error" role="alert">{invalid || error}</p>}
      <div className="delete-confirm-actions"><button type="button" className="secondary-button" disabled={saving} onClick={onClose}>取消</button>
        <button type="submit" className="primary-button" disabled={!title || !!invalid || saving}>{saving ? "保存中…" : "保存"}</button></div>
    </form>
  </dialog>;
}

const shortDate = new Intl.DateTimeFormat("zh-CN", { month: "numeric", day: "numeric" });

export function RoomHistoryItem({ room, active, onOpen, onRename, onPin, onDelete }: {
  room: ChatRoom; active: boolean; onOpen: () => void; onRename: (title: string) => Promise<void>;
  onPin: () => void; onDelete: () => void;
}) {
  const [renaming, setRenaming] = useState(false);
  const row = useRef<HTMLDivElement>(null);
  const title = room.title || "新聊天室";
  return <div ref={row} className="conversation-row room-history-row">
    <button type="button" className={"conversation-item" + (active ? " active" : "")} onClick={onOpen} title={title}>
      <span className="conversation-title"><RoomIcon/><span className="conversation-title-text">{title}</span>
        {room.pinned && <svg className="room-history-pin" role="img" aria-label="已置顶" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8"><path d="M12 17v5M5 3h14M7 3l1 7-3 4h14l-3-4 1-7"/></svg>}</span>
      <time>{shortDate.format(room.updatedAt)}</time>
    </button>
    <div className="conversation-actions">
      <ProfileActionMenu label={title + " 的聊天室操作"} triggerClassName="conversation-action room-history-more" actions={[
        {label:"重命名", onSelect:() => setRenaming(true)},
        {label:room.pinned ? "取消置顶" : "置顶", onSelect:onPin},
        {label:"删除聊天室", danger:true, disabled:room.messages.some((m) => m.status === "pending"), onSelect:onDelete},
      ]}><svg aria-hidden="true" viewBox="0 0 20 20"><circle cx="4" cy="10" r="1"/><circle cx="10" cy="10" r="1"/><circle cx="16" cy="10" r="1"/></svg></ProfileActionMenu>
    </div>
    {renaming && <RenameRoomDialog initialTitle={title} onRename={onRename} onClose={() => {
      setRenaming(false);
      requestAnimationFrame(() => row.current?.querySelector<HTMLButtonElement>(".room-history-more")?.focus());
    }} />}
  </div>;
}
