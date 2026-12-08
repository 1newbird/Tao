import type { AgentCatalog } from "./agent-profiles";
import type { ProviderProfile } from "./provider-models";

export interface RoomMemberInput {
  name: string;
  kind: "tao" | "codex";
  provider: string;
  model: string;
  profileId?: string | null;
  thinkingLevel?: string | null;
}
export type RoomMemberModel = Pick<RoomMemberInput, "provider" | "model" | "thinkingLevel">;
export interface RoomCodexStatus {
  available: boolean;
  reason: string;
  catalogSource?: "cli";
  cliVersion?: string;
  checking?: boolean;
  previousCatalog?: boolean;
  defaultModel?: string;
  defaultReasoningLevel?: string;
  models?: { id: string; name: string; reasoningLevels: string[]; defaultReasoningLevel?: string }[];
}
export interface RoomMember extends RoomMemberInput {
  id: string;
  historyFrom: number;
  active: boolean;
}
export interface RoomChoice extends RoomMemberInput {
  key: string;
  providerName?: string;
  available: boolean;
  reason?: string;
}
export interface RoomAttachment {
  name: string;
  extension: string;
  size: number;
  text: string;
  note: string;
}
export interface RoomMessage {
  id: string;
  roundId: string;
  role: "user" | "assistant";
  memberId?: string | null;
  content: string;
  createdAt: number;
  status: "pending" | "complete" | "failed" | "interrupted";
  speaking?: boolean;
  actualProvider?: string | null;
  actualModel?: string | null;
  actualThinkingLevel?: string | null;
  requestedThinkingLevel?: string | null;
  quoteId?: string | null;
  targetIds: string[];
  error?: string | null;
  sources?: { title: string; url: string }[];
  attachments?: RoomAttachment[];
}
export interface ChatRoom {
  id: string;
  title: string;
  revision: number;
  pinned: boolean;
  workspacePath: string;
  createdAt: number;
  updatedAt: number;
  members: RoomMember[];
  messages: RoomMessage[];
}

export interface RoomMemberDirectory {
  catalog: AgentCatalog;
  settings: { provider: string; model: string; providers: ProviderProfile[] };
  reasoningLevels?: Record<string, Record<string, string[]>>;
  manualReasoningModels?: Record<string, string[]>;
}

export type RoomModelSelection = RoomMemberModel & Pick<RoomMemberInput, "kind">;
function distinctReasoningLevels(reported: unknown): string[] {
  return Array.isArray(reported) ? [...new Set(reported.filter((level): level is string => typeof level === "string" && !!level.trim()))] : [];
}

export function roomModelOptions(member: RoomModelSelection, directory: RoomMemberDirectory, codex: RoomCodexStatus) {
  if (member.kind === "codex") {
    const chosen = codex.models?.find((item) => item.id === (member.model || codex.defaultModel));
    return { available: codex.available && !codex.checking && (!member.model || !!chosen), levels: distinctReasoningLevels(chosen?.reasoningLevels), manual: false,
      inherited: member.model ? chosen?.defaultReasoningLevel : codex.defaultReasoningLevel ?? chosen?.defaultReasoningLevel };
  }
  const provider = directory.settings.providers.find((p) => p.id === member.provider);
  const levels = distinctReasoningLevels(directory.reasoningLevels?.[member.provider]?.[member.model]);
  const compatible = directory.manualReasoningModels?.[member.provider];
  const manual = Array.isArray(compatible) && compatible.includes(member.model) && levels.every((level) => level === "off");
  return { available: !!provider?.models.some((m) => m.id === member.model), levels: manual ? ["off", "low", "medium", "high"] : levels, manual, inherited: undefined };
}

export function memberModelValid(member: RoomModelSelection, directory: RoomMemberDirectory, codex: RoomCodexStatus) {
  const { available, levels } = roomModelOptions(member, directory, codex);
  return available && (!member.thinkingLevel || levels.includes(member.thinkingLevel));
}

export function roomChoices(
  catalog: RoomMemberDirectory["catalog"],
  settings: RoomMemberDirectory["settings"],
  codex: RoomCodexStatus,
): RoomChoice[] {
  const choices: RoomChoice[] = catalog.profiles.map((profile) => {
    const provider = profile.defaultModel?.provider || settings.provider;
    const model = profile.defaultModel?.model || settings.model;
    const route = settings.providers.find((p) => p.id === provider);
    const available = !!route && route.models.some((m) => m.id === model);
    return { key: "profile:" + profile.id, kind: "tao", profileId: profile.id, name: profile.name,
      provider, providerName: route?.name, model, available, reason: available ? undefined : "该助手的模型不在已保存的服务目录中" };
  });
  for (const route of settings.providers) {
    for (const model of route.models) {
      choices.push({ key: JSON.stringify([route.id, model.id]), kind: "tao", provider: route.id,
        providerName: route.name, model: model.id, name: model.name || model.id, available: true });
    }
  }
  choices.push({ key: "external:codex", kind: "codex", name: "Codex CLI", provider: "", model: "",
    available: codex.available && !codex.checking, reason: codex.reason });
  return choices;
}

// A delayed receipt must not replace a completed answer or erase a newer stream.
export function mergeRoom(current: ChatRoom[], incoming: ChatRoom): ChatRoom[] {
  const previous = current.find((room) => room.id === incoming.id);
  if (!previous) return [...current, incoming];
  if (previous.revision > incoming.revision) return current;
  const pending = new Map(previous.messages.filter((m) => m.status === "pending").map((m) => [m.id, m.content]));
  const messages = incoming.messages.map((m) => {
    const live = pending.get(m.id);
    return m.status === "pending" && live && live.startsWith(m.content) ? { ...m, content: live } : m;
  });
  return current.map((room) => room.id === incoming.id ? { ...incoming, messages } : room);
}
