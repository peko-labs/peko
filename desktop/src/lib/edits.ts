/**
 * Edited messages.
 *
 * A peko's edit is a post whose notice is `edit`: its text is the whole new
 * text of the message `args.to` names. It is never a message itself. The
 * newest edit by the message's own author stands, by `at`, ties by `msg_id`,
 * as the runtime decides it (`peko_channel::edits`).
 */
import type { ChannelEvent, PostNotice } from "../types";

/** The message a post edits, by `msg_id`. */
export function editOf(notice: PostNotice | null | undefined): string | undefined {
  return notice?.code === "edit" ? String(notice.args?.to ?? "") : undefined;
}

type Posted = Extract<ChannelEvent, { kind: "posted" }>;

/** `events` without the edits, each message with its newest text and when it got it. */
export function foldEdits(events: ChannelEvent[]): ChannelEvent[] {
  const edits = new Map<string, Posted[]>();
  for (const e of events) {
    const to = e.kind === "posted" ? editOf(e.notice) : undefined;
    if (to !== undefined) edits.set(to, [...(edits.get(to) ?? []), e as Posted]);
  }
  if (edits.size === 0) return events;
  const time = (e: Posted) => Date.parse(e.at) || 0;
  return events.flatMap((e): ChannelEvent[] => {
    if (e.kind !== "posted") return [e];
    if (editOf(e.notice) !== undefined) return [];
    const newest = (edits.get(e.msg_id ?? "") ?? [])
      .filter((edit) => edit.author === e.author)
      .sort((a, b) => time(a) - time(b) || (a.msg_id ?? "").localeCompare(b.msg_id ?? ""))
      .pop();
    return newest ? [{ ...e, text: newest.text, edited_at: newest.at }] : [e];
  });
}
