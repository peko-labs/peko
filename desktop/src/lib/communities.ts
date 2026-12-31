import type { CardLook } from "../types";

export interface Community {
  id: string;
  slug: string;
  name: string;
  /** ADR-159 D2a. An invite-only community lists its channels to members only. */
  access?: "public" | "invite_only";
  /** ADR-159 D1b: what anyone sees of it, invite-only or not. */
  description?: string | null;
  /** A URL on the Hub, or null until the owner sets one. */
  picture?: string | null;
  members?: number;
  /** How its owner made it look (hub ADR-025 D10); null for outsiders of an invite-only one. */
  card?: CardLook | null;
}

export interface CommunityChannel extends Community {
  announcementOnly: boolean;
}

export interface CommunityDetail extends Community {
  channels: CommunityChannel[];
  pekosAllowed?: boolean;
}

export type Standing = "admin" | "moderator" | "owner" | "member" | "visitor" | "timedOut" | "banned";

export interface CommunityMessage {
  id: string;
  sequence: number;
  revision: number;
  text: string | null;
  author: string;
  badges?: string[];
  createdAt: string;
  /** The message this one answers, when it is a reply. */
  replyTo?: string;
  /** Written by a peko (its author is `owner/name`). */
  peko?: boolean;
}

/** A peko in a community, written there as `@owner/name`. */
export interface CommunityPeko {
  pekoId: string;
  owner: string;
  name: string | null;
  displayName: string | null;
  online: boolean;
}

export interface FeedPage {
  messages: CommunityMessage[];
  revision: number;
  more: boolean;
}

type Target = { community: string; channel: string };
export type CommunityOperation =
  | { kind: "directory" | "joined" }
  | { kind: "detail"; slug: string; signed?: boolean }
  | { kind: "membership" | "leave" | "reads" | "pekos"; community: string }
  | { kind: "join"; community: string; invite?: string }
  | ({ kind: "markRead"; sequence: number } & Target)
  | ({ kind: "messages"; before?: number; after?: number; signed?: boolean } & Target)
  | ({ kind: "post"; text: string; clientId: string; replyTo?: string } & Target)
  | ({ kind: "delete" | "hide"; message: string } & Target)
  | ({ kind: "report"; message: string; reason: string } & Target)
  | { kind: "describe"; community: string; description: string }
  | { kind: "setPicture"; community: string; image: string; contentType: "image/png" | "image/jpeg" }
  | { kind: "clearPicture"; community: string };

export interface CommunityResults {
  directory: { communities: Community[] };
  joined: { communities: Community[] };
  detail: CommunityDetail;
  membership: { role: Standing };
  join: void;
  leave: void;
  reads: { channels: { channelId: string; latest: number; sequence: number }[] };
  markRead: void;
  messages: FeedPage;
  pekos: { pekos: CommunityPeko[] };
  /** `offline`: pekos it calls whose computer is off. */
  post: { id: string; sequence: number; duplicate: boolean; offline?: string[] };
  delete: void;
  hide: void;
  report: void;
  describe: void;
  setPicture: { picture: string };
  clearPicture: void;
}

// A hide can arrive before a slower history request. Merge by revision,
// but display in the original posting order even after moderation.
export function mergeMessages(current: CommunityMessage[], incoming: CommunityMessage[]) {
  if (!incoming.length) return current;
  const rows = new Map(current.map((row) => [row.id, row]));
  for (const row of incoming) {
    if ((rows.get(row.id)?.revision ?? -1) < row.revision) rows.set(row.id, row);
  }
  return [...rows.values()].sort((a, b) => a.sequence - b.sequence);
}

/** The code of an invite link: the link itself or just the code (ADR-159 D2a). */
export function inviteCode(text: string): string | null {
  const value = text.trim();
  let code = value;
  try {
    code = new URL(value).searchParams.get("invite") ?? "";
  } catch {
    // Not a link: the code itself.
  }
  return /^[A-Za-z0-9_-]{16,64}$/.test(code) ? code : null;
}

/** The `@owner/name` or `@handle` being typed at `caret`, if any. */
export function handleQuery(text: string, caret: number): { start: number; query: string } | null {
  const match = /(?:^|\s)@([\w./-]*)$/.exec(text.slice(0, caret));
  return match && { start: caret - match[1].length - 1, query: match[1] };
}

/** Handles that start with `query`, by either half of `owner/name`; at most eight. */
export function handleCandidates(handles: string[], query: string): string[] {
  const q = query.toLowerCase();
  return handles
    .filter((h) => {
      const handle = h.toLowerCase();
      return handle !== q && (handle.startsWith(q) || (handle.split("/")[1]?.startsWith(q) ?? false));
    })
    .slice(0, 8);
}
