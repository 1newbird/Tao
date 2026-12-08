import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { mergeRoom, type ChatRoom, type RoomAttachment, type RoomCodexStatus, type RoomMemberInput } from "./chat-rooms";

export function useChatRooms() {
  const [rooms, setRooms] = useState<ChatRoom[]>([]);
  const [id, setId] = useState("");
  const [error, setError] = useState("");
  const [codex, setCodex] = useState<RoomCodexStatus>({ available: false, reason: "尚未读取本机 Codex CLI 目录" });
  const deleted = useRef(new Set<string>());
  const codexCheckPending = useRef(false);
  const room = useMemo(() => rooms.find((item) => item.id === id) ?? null, [rooms, id]);
  const accept = useCallback((item: ChatRoom) => {
    if (!deleted.current.has(item.id)) setRooms((list) => mergeRoom(list, item));
  }, []);

  useEffect(() => {
    let mounted = true;
    const cleanups: UnlistenFn[] = [];
    async function subscribe<T>(event: string, apply: (data: T) => void) {
      const off = await listen<T>(event, ({ payload }) => { if (mounted) apply(payload); });
      if (mounted) cleanups.push(off); else off();
    }
    async function load() {
      await Promise.all([
        subscribe<ChatRoom>("tao-room-updated", accept),
        subscribe<{ roomId: string; messageId: string; text: string }>("tao-room-text", (data) => {
          setRooms((list) => list.map((item) => item.id !== data.roomId ? item : {
            ...item, messages: item.messages.map((m) => m.id === data.messageId && m.status === "pending" && data.text.length > m.content.length
              ? { ...m, content: data.text } : m),
          }));
        }),
        subscribe<{ error: string }>("tao-room-error", (data) => setError(data.error)),
      ]);
      if (!mounted) return;
      const saved = await invoke<ChatRoom[]>("list_rooms");
      if (mounted) setRooms((live) => saved.filter((r) => !deleted.current.has(r.id)).reduce(mergeRoom, live));
    }
    void load().catch((e) => { if (mounted) setError(String(e)); });
    return () => { mounted = false; for (const off of cleanups) off(); };
  }, [accept]);

  const checkCodex = useCallback(() => {
    if (codexCheckPending.current) return;
    codexCheckPending.current = true;
    setCodex((previous) => ({ ...previous, checking: true }));
    function finish(result: RoomCodexStatus) {
      setCodex((previous) => {
        if (result.available || !previous.models?.length) return result;
        return { ...previous, available: false, reason: result.reason, previousCatalog: true, checking: false };
      });
    }
    void invoke<RoomCodexStatus>("room_codex_status").then(finish)
      .catch((e) => finish({ available: false, reason: String(e) }))
      .finally(() => { codexCheckPending.current = false; });
  }, []);
  async function create(members: RoomMemberInput[], title: string, sourceRoomId?: string) {
    const newRoom = await invoke<ChatRoom>("create_room", { title, members, sourceRoomId });
    accept(newRoom);
    setId(newRoom.id);
  }
  async function change(roomId: string, update: Record<string, unknown>) {
    accept(await invoke<ChatRoom>("modify_room", { roomId, change: update }));
  }
  async function remove(roomId: string) {
    await invoke("delete_room", { roomId });
    deleted.current.add(roomId);
    setRooms((list) => list.filter((item) => item.id !== roomId));
    setId((current) => current === roomId ? "" : current);
  }
  async function send(text: string, targetIds: string[], quoteId?: string, attachments: RoomAttachment[] = [], discussion = false) {
    const roundId = crypto.randomUUID();
    try {
      accept(await invoke<ChatRoom>("send_room_turn", { roomId: id, roundId, text, targetIds, quoteId, attachments, discussion }));
    } catch (error) {
      const saved = await invoke<ChatRoom>("get_chat_room", { roomId:id }).catch(() => null);
      if (!saved?.messages.some((message) => message.roundId === roundId)) throw error;
      accept(saved);
    }
  }
  async function stop() {
    const pending = room?.messages.find((m) => m.status === "pending");
    if (pending) accept(await invoke<ChatRoom>("stop_room_turn", { roomId:id, roundId:pending.roundId }));
  }
  async function workspace(clear: boolean) {
    const path = clear ? "" : await invoke<string | null>("choose_workspace_directory");
    if (path !== null) await change(id, { kind: "workspace", workspacePath: path });
  }
  return { rooms, room, id, setId, error, setError, codex, checkCodex, create, change, remove, send, stop, workspace };
}
