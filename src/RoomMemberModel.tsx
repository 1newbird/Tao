import { useEffect, useId, useState } from "react";
import { roomModelOptions, memberModelValid, type RoomCodexStatus, type RoomMember, type RoomMemberDirectory, type RoomMemberModel, type RoomModelSelection } from "./chat-rooms";
import { thinkingLevelLabel } from "./provider-models";

interface FieldProps {
  member: RoomModelSelection;
  directory: RoomMemberDirectory;
  codex: RoomCodexStatus;
  disabled: boolean;
  onChange: (value: RoomMemberModel) => void;
}

export function RoomMemberModelFields({ member, directory, codex, disabled, onChange }: FieldProps) {
  const external = member.kind === "codex";
  const { available, levels, inherited, manual } = roomModelOptions(member, directory, codex);
  const level = member.thinkingLevel || "";
  const hintId = useId();
  const staleLevel = !!level && !levels.includes(level);
  const inheritedLabel = external ? "CLI 默认" + (inherited ? " · " + thinkingLevelLabel(inherited) : "") : "继承成员默认";
  const value = external ? member.model : JSON.stringify([member.provider, member.model]);
  const locked = disabled || (external && (!codex.available || !!codex.checking));
  const missing = external ? !!member.model && !codex.models?.some((m) => m.id === member.model) : !available;
  return <div className="room-member-model-fields">
    <label className="room-field"><span>模型</span>
      <select value={value} disabled={locked || (external && !codex.models?.length && !member.model)}
        onChange={(event) => {
          const route = event.currentTarget.value;
          const [provider, model] = external ? [member.provider, route] : JSON.parse(route) as [string, string];
          onChange({ provider, model, thinkingLevel: null });
        }}>
        {external && <option value="">CLI 自动选择{codex.defaultModel ? " · " + codex.defaultModel : ""}</option>}
        {missing && member.model && <option disabled value={value}>{member.model}（当前目录未列出）</option>}
        {external ? codex.models?.map((m) => <option key={m.id} value={m.id}>{m.name || m.id}</option>) :
          directory.settings.providers.filter((p) => p.models.length).map((p) =>
            <optgroup key={p.id} label={p.name || p.id}>{p.models.map((m) =>
              <option key={m.id} value={JSON.stringify([p.id, m.id])}>{p.name || p.id} / {m.name || m.id}</option>)}</optgroup>)}
      </select>
    </label>
    <label className="room-field"><span>思考强度</span>
      <select value={level} disabled={locked || (!levels.length && !staleLevel)} aria-describedby={manual ? hintId : undefined}
        onChange={(event) => onChange({ provider: member.provider, model: member.model, thinkingLevel: event.currentTarget.value || null })}>
        <option value="">{!levels.length && !external ? "继承成员默认 · 无可选档位" : inheritedLabel}</option>
        {staleLevel && <option disabled value={level}>{thinkingLevelLabel(level)}（已不可选）</option>}
        {levels.map((item) => <option key={item} value={item}>{manual && item === "off" ? "不指定强度" : thinkingLevelLabel(item)}</option>)}
      </select>
    </label>
    {manual && <p id={hintId} className="room-reasoning-hint">网关未声明支持的档位。选择低、中或高会发送兼容请求，网关可能忽略或拒绝。</p>}
  </div>;
}

export function useCodexDirectory(onRefresh: () => void, active = true) {
  useEffect(() => {
    if (!active) return;
    onRefresh();
    window.addEventListener("focus", onRefresh);
    window.addEventListener("online", onRefresh);
    return () => {
      window.removeEventListener("focus", onRefresh);
      window.removeEventListener("online", onRefresh);
    };
  }, [active, onRefresh]);
}

export function CodexDirectoryStatus({ codex, onRefresh }: { codex: RoomCodexStatus; onRefresh: () => void }) {
  const count = codex.models?.length ?? 0;
  const source = ["本机 CLI" + (codex.cliVersion ? " " + codex.cliVersion : ""), count + " 个可选模型"].join(" · ");
  return <div className="room-codex-catalog"><div role="status">
    {codex.checking ? "正在读取本机 Codex CLI 目录…" : <>
      {codex.available && <span>{source}</span>}
      <span>{codex.reason}{codex.available && !count ? " · 使用 CLI 配置的模型" : ""}</span>
      {codex.previousCatalog && <span>上次读取的 {count} 个模型仅供查看。</span>}
    </>}
  </div><button type="button" className="room-text-action" disabled={codex.checking}
    onClick={onRefresh} aria-label="刷新 Codex 模型目录">刷新目录</button></div>;
}

export function RoomMemberEditor({ member, directory, codex, busy, onSave, onCancel, onRefreshCodex }: {
  member: RoomMember; directory: RoomMemberDirectory; codex: RoomCodexStatus; busy: boolean;
  onSave: (value: RoomMemberModel) => void; onCancel: () => void; onRefreshCodex: () => void;
}) {
  useCodexDirectory(onRefreshCodex, member.kind === "codex");
  const [draft, setDraft] = useState<RoomMemberModel>({ provider: member.provider, model: member.model, thinkingLevel: member.thinkingLevel ?? null });
  const value = { ...draft, kind: member.kind };
  const valid = memberModelValid(value, directory, codex);
  const changed = draft.provider !== member.provider || draft.model !== member.model || draft.thinkingLevel !== (member.thinkingLevel ?? null);
  return <form className="room-member-edit" onSubmit={(event) => { event.preventDefault(); if (!busy && changed && valid) onSave(draft); }}>
    <p className="room-muted">设置从 {member.name} 的下一次发言生效。</p>
    <RoomMemberModelFields member={value} directory={directory} codex={codex} disabled={busy} onChange={setDraft}/>
    {member.kind === "codex" && <CodexDirectoryStatus codex={codex} onRefresh={onRefreshCodex}/>}
    <div className="room-form-actions"><button className="room-text-action" type="button" onClick={onCancel}>返回成员</button>
      <button className="room-primary" disabled={busy || !changed || !valid}>保存设置</button></div>
  </form>;
}
