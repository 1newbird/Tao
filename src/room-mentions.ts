import type { RoomMember } from "./chat-rooms";

// Match the longest name first so @Alice Chen does not also address @Alice.
// An @ in an email, URL or package path is ordinary text.
export function findRoomMentions(text: string, members: RoomMember[]) {
  const names = members.filter((member) => member.active && member.name).slice().sort((a, b) => b.name.length - a.name.length);
  const result: string[] = [];
  const folded = text.toLowerCase();
  for (let offset = folded.indexOf("@"); offset >= 0; offset = folded.indexOf("@", offset + 1)) {
    if (/[\w.%+/@-]/.test(text[offset - 1] || "")) continue;
    const member = names.find(({ name }) => folded.startsWith(name.toLowerCase(), offset + 1)
      && !/[\w/-]/.test(text[offset + 1 + name.length] || ""));
    if (member && !result.includes(member.id)) result.push(member.id);
  }
  return result;
}
