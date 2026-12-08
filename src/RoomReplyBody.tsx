import { memo, useState } from "react";
import Markdown from "react-markdown";
import type { Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { MarkdownContent } from "./MarkdownContent";
import type { RoomMember, RoomMessage } from "./chat-rooms";

// Keep returning members recognizable, even when a new room reuses their profiles.
const hues = [155, 215, 292, 34, 186, 348, 241, 82, 8, 265, 108, 195, 55, 324, 132, 228];

export function roomSpeakerHues(members: RoomMember[]) {
  const assigned = new Map<string, number>();
  const used = new Set<number>();
  for (const member of members) {
    const identity = member.profileId ? [member.profileId, member.name].join("/")
      : [member.kind, member.provider, member.model, member.name].join("/");
    let hash = 0;
    for (let index = 0; index < identity.length; index++) hash = (Math.imul(31, hash) + identity.charCodeAt(index)) >>> 0;
    let slot = hash % hues.length;
    if (used.size < hues.length) {
      while (used.has(slot)) slot = (slot + 1) % hues.length;
      used.add(slot);
    }
    assigned.set(member.id, hues[slot]);
  }
  return assigned;
}

export function RoomAvatar({ name, isUser }: { name: string; isUser: boolean }) {
  if (isUser) return <span className="room-avatar" aria-hidden="true"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7">
    <circle cx="12" cy="8.5" r="3.2" /><path d="M5.5 19c.4-3.8 3.2-5.6 6.5-5.6s6.1 1.8 6.5 5.6" strokeLinecap="round" />
  </svg></span>;
  const words = name.trim().split(/\s+/);
  const initials = (Array.from(words[0])[0] || "·") + (words.length > 1 ? Array.from(words[words.length - 1])[0] : "");
  return <span className="room-avatar" aria-hidden="true">{initials.toUpperCase()}</span>;
}

const previewParts: Components = {
  a: ({ children }) => <span>{children}</span>,
  img: ({ alt }) => <span>{alt || "图片"}</span>,
};

export const RoomReplyBody = memo(function RoomReplyBody({ message, copiedKey, onCopy, onRead }: {
  message: RoomMessage;
  copiedKey?: string;
  onCopy: (text: string, key: string) => void;
  onRead: () => void;
}) {
  // Preserve the reading position when a streamed answer finishes in this view.
  const [open, setOpen] = useState(message.status === "pending");
  const { content, id, status } = message;
  const full = <MarkdownContent content={content} messageId={id} copiedKey={copiedKey} onCopy={onCopy} />;
  if (status === "pending" || (content.length < 1000 && content.split("\n", 19).length < 19)) return full;
  const preview = content.slice(0, 400).split(/\r?\n/).slice(0, 8).join("\n").trimEnd();
  return <div className="room-fold">
    <details className="room-long-reply" open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary onClick={onRead}><span className="room-expand-label">展开全文</span><span className="room-collapse-label">收起全文</span></summary>
      {full}
    </details>
    {!open && <div className="room-fold-preview markdown-content">
      <Markdown remarkPlugins={[remarkGfm]} components={previewParts} skipHtml>{preview}</Markdown>
    </div>}
  </div>;
});
