import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { memberModelValid, type RoomChoice, type RoomCodexStatus, type RoomMemberDirectory, type RoomMemberInput, type RoomMemberModel } from "./chat-rooms";
import { CodexDirectoryStatus, RoomMemberModelFields } from "./RoomMemberModel";

type Selection = RoomMemberModel & { id: number; key: string; name: string };

interface PickerProps {
  choices: RoomChoice[];
  directory: RoomMemberDirectory;
  codex: RoomCodexStatus;
  onRefreshCodex: () => void;
  existingNames?: string[];
  creating?: boolean;
  busy: boolean;
  onSubmit: (members: RoomMemberInput[], title: string, history: "all" | "new") => void;
}

export function memberBackend(member: Pick<RoomMemberInput, "kind" | "provider" | "model">) {
  if (member.kind === "codex") return ["Codex CLI", member.provider && member.provider !== "codex" ? member.provider : "", member.model || "由 CLI 按账号与供应商配置选择模型"].filter(Boolean).join(" · ");
  return ["Tao", member.provider, member.model].filter(Boolean).join(" · ");
}

function freshName(base: string, used: Set<string>) {
  const letters = Array.from(base.trim());
  let result = letters.slice(0, 80).join("");
  let suffix = 1;
  while (used.has(result.toLowerCase())) {
    const number = " " + ++suffix;
    result = letters.slice(0, 80 - number.length).join("") + number;
  }
  return result;
}

export function RoomMemberPicker({ choices, directory, codex, onRefreshCodex, existingNames = [], creating = false, busy, onSubmit }: PickerProps) {
  const [selected, setSelected] = useState<Selection[]>([]);
  const nextId = useRef(0);
  const [title, setTitle] = useState("");
  const [history, setHistory] = useState<"all" | "new">("all");
  const [query, setQuery] = useState("");
  const [showModels, setShowModels] = useState(false);
  const [openProviders, setOpenProviders] = useState<Set<string>>(() => new Set());
  const modelListId = useId();
  const choiceByKey = useMemo(() => new Map(choices.map((choice) => [choice.key, choice])), [choices]);
  const validSelection = selected.filter(({ key }) => choiceByKey.has(key));
  useEffect(() => {
    setSelected((entries) => entries.every(({ key }) => choiceByKey.has(key))
      ? entries : entries.filter(({ key }) => choiceByKey.has(key)));
  }, [choiceByKey]);
  const reserved = new Set(existingNames.map((name) => name.trim().toLowerCase()));
  const normalized = validSelection.map((entry) => entry.name.trim().toLowerCase());
  const invalidNames = normalized.some((name, index) => !name || reserved.has(name) || normalized.indexOf(name) !== index
    || Array.from(validSelection[index].name.trim()).length > 80);
  const memberCount = existingNames.length + validSelection.length;
  const filter = query.trim().toLowerCase();
  const visible = choices.filter((choice) =>
    [choice.name, choice.providerName, choice.provider, choice.model].join(" ").toLowerCase().includes(filter));
  const assistants = visible.filter((choice) => choice.kind === "tao" && choice.profileId);
  const external = visible.filter((choice) => choice.kind === "codex");
  const byProvider = new Map<string, RoomChoice[]>();
  for (const choice of visible) {
    if (choice.kind !== "tao" || choice.profileId) continue;
    const group = byProvider.get(choice.provider);
    if (group) group.push(choice);
    else byProvider.set(choice.provider, [choice]);
  }
  const validModels = validSelection.every((entry) => {
    const choice = choiceByKey.get(entry.key)!;
    return choice.available && memberModelValid({ ...entry, kind: choice.kind }, directory, codex);
  });
  const canSubmit = !busy && !invalidNames && validModels && validSelection.length > 0 && memberCount <= 16;

  function add(choice: RoomChoice, from?: Selection) {
    if (!choice.available || busy || memberCount >= 16) return;
    const name = freshName(from?.name.trim() || choice.name || choice.model || "成员", new Set([...reserved, ...normalized]));
    setSelected([...validSelection, { provider: choice.provider, model: choice.model, thinkingLevel: null, ...from,
      key: choice.key, id: ++nextId.current, name }]);
  }

  function toggle(choice: RoomChoice) {
    if (validSelection.some((entry) => entry.key === choice.key)) {
      setSelected(validSelection.filter((entry) => entry.key !== choice.key));
      return;
    }
    add(choice);
  }

  function update(id: number, change: Partial<Selection>) {
    setSelected((entries) => entries.map((entry) => entry.id === id ? { ...entry, ...change } : entry));
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    const members = validSelection.map(({ key, name, model, provider, thinkingLevel }) => {
      const { kind, profileId } = choiceByKey.get(key)!;
      return { name: name.trim(), kind, model, provider, profileId, thinkingLevel: thinkingLevel ?? null };
    });
    onSubmit(members, title.trim(), history);
  }

  function choiceRow(choice: RoomChoice) {
    const picked = validSelection.some((entry) => entry.key === choice.key);
    const modelOnly = choice.kind === "tao" && !choice.profileId;
    const detail = modelOnly ? (choice.model !== choice.name ? choice.model : "")
      : choice.kind === "codex" ? ""
      : memberBackend({ ...choice, provider: choice.providerName || choice.provider });
    return <label key={choice.key} className={`room-choice${picked ? " picked" : ""}${choice.available ? "" : " unavailable"}`}>
      <input type="checkbox" checked={picked} disabled={busy || (!picked && (!choice.available || memberCount >= 16))} onChange={() => toggle(choice)} />
      <span className="room-choice-info"><strong>{choice.name}</strong>{detail && <small>{detail}</small>}</span>
      {!choice.available && choice.kind !== "codex" && <small className="room-availability">{choice.reason || "不可用"}</small>}
    </label>;
  }

  function toggleProvider(provider: string) {
    setOpenProviders((open) => {
      const next = new Set(open);
      if (next.has(provider)) next.delete(provider);
      else next.add(provider);
      return next;
    });
  }

  return <form className="room-picker" onSubmit={submit}>
    {creating && <label className="room-field">房间名称 <span className="room-muted">（选填）</span>
      <input value={title} onChange={(event) => setTitle(event.target.value)} placeholder="默认使用第一个问题命名" />
    </label>}
    <input className="room-filter" type="search" aria-label="筛选可选成员" value={query}
      onChange={(event) => setQuery(event.target.value)} placeholder="搜索助手、服务商或模型" />
    <div className="room-choice-groups">
      {assistants.length > 0 && <fieldset className="room-choice-group"><legend>已定制的助手</legend>{assistants.map(choiceRow)}</fieldset>}
      {(!filter || byProvider.size > 0) && <section className="room-model-picker">
        {filter ? <div className="room-model-search-title"><h3>按模型创建临时助手</h3><small>继承默认助手配置</small></div> :
          <button type="button" className="room-model-toggle" aria-expanded={showModels} aria-controls={showModels ? modelListId : undefined} onClick={() => setShowModels(!showModels)}>
            <span><strong>按模型创建临时助手</strong><small>继承默认助手配置</small></span>
            <span className="room-chevron" aria-hidden="true" />
          </button>}
        {(showModels || !!filter) && <div className="room-model-groups" id={modelListId}>
          {[...byProvider].map(([provider, models], index) => {
            const label = models[0].providerName || provider;
            const expanded = openProviders.has(provider);
            const picked = models.filter((model) => validSelection.some((entry) => entry.key === model.key)).length;
            const groupId = modelListId + "-" + index;
            return <section className="room-provider-group" key={provider} aria-label={label}>
              {filter ? <h4>{label}</h4> :
                <button type="button" className="room-provider-toggle" aria-expanded={expanded} aria-controls={expanded ? groupId : undefined} onClick={() => toggleProvider(provider)}>
                  <strong>{label}</strong><small>{picked ? `已选 ${picked} / ${models.length}` : `${models.length} 个模型`}</small>
                  <span className="room-chevron" aria-hidden="true" />
                </button>}
              {(filter || expanded) && <div className="room-provider-models" id={groupId}>{models.map(choiceRow)}</div>}
            </section>;
          })}
          {!byProvider.size && <p className="room-muted">请先在设置中连接模型服务，获取模型列表并保存。</p>}
        </div>}
      </section>}
      {external.length > 0 && <fieldset className="room-choice-group"><legend>外部成员</legend>{external.map(choiceRow)}
        <CodexDirectoryStatus codex={codex} onRefresh={onRefreshCodex}/></fieldset>}
      {!visible.length && filter && <p className="room-muted" role="status">没有匹配的助手或模型。</p>}
    </div>
    {memberCount >= 16 && <small className="room-muted">房间最多可有 16 位在场成员。</small>}
    {!!validSelection.length && <section className="room-selected-members" aria-label="已选成员">
      <h3>已选成员（{validSelection.length}）</h3>
      {validSelection.map((entry) => {
        const choice = choiceByKey.get(entry.key)!;
        return <div className="room-picked-entry" role="group" aria-label={entry.name || choice.name} key={entry.id}>
          <div className="room-picked-head"><strong>{choice.name}</strong>
            <button type="button" className="room-text-action" disabled={busy || memberCount >= 16}
              aria-label={`再添加一位 ${entry.name || choice.name}`} onClick={() => add(choice, entry)}>再加一位</button>
            <button type="button" className="room-text-action" disabled={busy} aria-label={`移除 ${entry.name || choice.name}`}
              onClick={() => setSelected(validSelection.filter((item) => item.id !== entry.id))}>移除</button>
          </div>
          <label className="room-field">成员称呼
            <input required value={entry.name} disabled={busy} onChange={(event) => update(entry.id, {name: event.currentTarget.value})}/>
          </label>
          <RoomMemberModelFields member={{...entry, kind: choice.kind}} directory={directory} codex={codex}
            disabled={busy} onChange={(value) => update(entry.id, value)} />
        </div>;
      })}
    </section>}
    {invalidNames && <p className="room-error" role="alert">每位成员的称呼须为 1–80 个字，且不能与房间内其他成员重复。</p>}
    {!creating && <label className="room-field">新成员可见的历史
      <select value={history} onChange={(event) => setHistory(event.target.value as "all" | "new")}>
        <option value="all">共享本题已有记录</option><option value="new">从加入时开始</option>
      </select>
    </label>}
    <div className="room-form-actions"><button className="room-primary" type="submit" disabled={!canSubmit}>
      {creating ? "创建聊天室" : "邀请加入"}{validSelection.length > 0 ? `（${validSelection.length}）` : ""}
    </button></div>
  </form>;
}
