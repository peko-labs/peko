import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { CornerDownRight, CornerUpLeft, EyeOff, Flag, Globe, Hash, Lock, Megaphone, Send, Trash2, X, type LucideIcon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useCommunityFeed } from "../hooks/useCommunity";
import { useCommunityLive, useCommunityTyping } from "../hooks/useCommunityLive";
import { handleCandidates, handleQuery } from "../lib/communities";
import { insertMention } from "../lib/mentions";
import { useDraft } from "../hooks/useDraft";
import { useTypingSender } from "../hooks/useTypingSender";
import { useTypingSettings } from "../hooks/useTypingSettings";
import TypingLine from "./TypingLine";
import { useHubAccount } from "../hooks/useYourProfile";
import { hubCommunity } from "../lib/api";
import type { CommunityChannel, CommunityMessage, CommunityOperation, CommunityPeko, Standing } from "../lib/communities";
import { messageTime } from "../lib/format";

interface Target {
  hub: string;
  community: string;
  channel: CommunityChannel;
}

/** Same author, a few minutes apart, same day, not a reply: one run. */
function continues(prev: CommunityMessage | undefined, m: CommunityMessage) {
  if (!prev || prev.author !== m.author || m.replyTo) return false;
  const a = new Date(prev.createdAt);
  const b = new Date(m.createdAt);
  return a.toDateString() === b.toDateString() && b.getTime() - a.getTime() < 7 * 60_000;
}

const MENTION = /(@[\w.-]+\/[\w-]+)/g;
function withMentions(text: string) {
  return text.split(MENTION).map((part, i) =>
    i % 2 ? (
      <span key={i} className="font-medium text-brand-text">
        {part}
      </span>
    ) : (
      part
    ),
  );
}

export default function CommunityConversation({
  hub,
  community,
  channel,
  role,
  refresh,
  read,
  mark,
  inviteOnly = false,
  pekos,
  person = null,
}: Target & {
  inviteOnly?: boolean;
  /** The pekos here, which `@` offers. */
  pekos?: CommunityPeko[];
  person?: string | null;
  role?: Standing;
  refresh: () => void;
  read?: number;
  mark: (position: { channel: string; sequence: number }) => void;
}) {
  const { t, i18n } = useTranslation();
  // Signed whenever you are: what you may read can go further back than a stranger's.
  const feed = useCommunityFeed(hub, community, channel.id, !!person, person);
  const handle = useHubAccount(hub, !!person).data?.handle;
  const [replyTo, setReplyTo] = useState<CommunityMessage>();
  // Runtime ADR-161 D5: who is typing here, as PekoHub tells this watch.
  const typing = useCommunityTyping(hub, person, community, channel.id);
  const list = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const [away, setAway] = useState(false);
  // Send the first read immediately, then coalesce bursts in a busy channel.
  const nextRead = useRef(0);
  const latest = feed.messages[feed.messages.length - 1]?.sequence ?? 0;
  const anchor = useRef<{ element: Element; y: number } | null>(null);
  useEffect(() => {
    if (read === undefined || !latest || latest <= read || away || feed.status === "gone") return;
    let timer: ReturnType<typeof setTimeout>;
    function seen() {
      clearTimeout(timer);
      const el = list.current;
      if (
        el &&
        document.visibilityState === "visible" &&
        el.scrollHeight - el.scrollTop - el.clientHeight < 2
      ) {
        const delay = nextRead.current - Date.now();
        if (delay > 0) {
          timer = setTimeout(seen, delay);
          return;
        }
        nextRead.current = Date.now() + 10_000;
        mark({ channel: channel.id, sequence: latest });
      }
    }
    seen();
    document.addEventListener("visibilitychange", seen);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", seen);
    };
  }, [channel.id, latest, read, away, mark, feed.status]);
  function jump() {
    if (list.current) list.current.scrollTop = list.current.scrollHeight;
    follow.current = true;
    setAway(false);
  }
  useLayoutEffect(() => {
    if (list.current && anchor.current && feed.older !== "loading") {
      list.current.scrollTop += anchor.current.element.getBoundingClientRect().top - anchor.current.y;
      anchor.current = null;
    } else if (follow.current) jump();
  }, [latest, feed.older]);
  const member = role === "member" || role === "admin" || role === "moderator";
  const canWrite = role === "owner" || (member && !channel.announcementOnly);
  const moderates = role === "owner" || role === "admin" || role === "moderator";
  // PekoHub takes reports from current members and the owner only.
  const canReport = role === "owner" || member;
  // A refused send must not throw away what was typed: the composer stays,
  // read-only, while the person cannot post.
  const wrote = useRef(false);
  if (canWrite) wrote.current = true;
  const blocked = !canWrite && wrote.current && (role === "timedOut" || role === "banned");
  const Icon = channel.announcementOnly ? Megaphone : Hash;

  return (
    <section className="flex min-w-0 flex-1 flex-col">
      <header className="flex items-center gap-2 border-b border-line px-5 py-4">
        <Icon className="size-5 shrink-0 text-fg-muted" />
        <h2 className="truncate font-semibold">{channel.name}</h2>
      </header>
      {feed.status === "retrying" && (
        <p role="status" className="px-5 pt-2 text-xs">
          {t("community.reconnect")}
        </p>
      )}
      <div
        className="min-h-0 flex-1 select-text overflow-auto px-5 py-4 [overflow-anchor:none]"
        ref={list}
        onScroll={({ currentTarget: el }) => {
          follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 2;
          setAway(!follow.current);
        }}
      >
        {feed.status === "loading" && <p>{t("common.loading")}</p>}
        {feed.status === "gone" ? (
          <p role="alert">{t("community.unavailable")}</p>
        ) : (
          <>
            {feed.hasOlder && (
              <button
                className="btn-ghost btn-sm"
                disabled={feed.older === "loading"}
                onClick={() => {
                  const first = list.current?.querySelector("article");
                  if (first) anchor.current = { element: first, y: first.getBoundingClientRect().top };
                  follow.current = false;
                  void feed.loadOlder();
                }}
              >
                {feed.older === "error" ? t("common.retry") : t("common.loadEarlier")}
              </button>
            )}
            {feed.status === "live" && !latest && (
              <p className="text-sm text-fg-muted">{t("common.noMessagesYet")}</p>
            )}
            {feed.messages.map((m, i) => {
              const run = continues(feed.messages[i - 1], m);
              const mine = !!handle && (m.author === handle || (!!m.peko && m.author.startsWith(handle + "/")));
              const parent = m.replyTo ? feed.messages.find((p) => p.id === m.replyTo) : undefined;
              return (
                <article
                  key={m.id}
                  className={`group relative -mx-2 flex items-start gap-3 rounded-lg px-2 hover:bg-surface-raised ${
                    run ? "py-0.5" : "mt-2 py-1.5"
                  }`}
                >
                  {run ? (
                    <span className="w-8 shrink-0" />
                  ) : (
                    <span
                      aria-hidden
                      className="grid size-8 shrink-0 place-items-center rounded-full bg-surface-sunken text-xs font-medium uppercase text-fg-muted"
                    >
                      {(m.peko ? (m.author.split("/")[1] ?? m.author) : m.author).slice(0, 2)}
                    </span>
                  )}
                  <div className="min-w-0 flex-1">
                    {m.replyTo && (
                      <p className="mb-0.5 flex items-center gap-1 text-xs text-fg-muted">
                        <CornerDownRight className="h-3 w-3 shrink-0" aria-hidden />
                        {parent ? t("community.replyingTo", { name: "@" + parent.author }) : t("community.replyingEarlier")}
                      </p>
                    )}
                    {!run && (
                      <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
                        <bdi className="truncate text-sm font-semibold text-fg">@{m.author}</bdi>
                        {m.peko && <span className="badge-neutral">{t("community.peko")}</span>}
                        {m.badges?.map((b) => (
                          <bdi key={b} className={b.startsWith("#") ? "badge-neutral" : "badge-accent"}>
                            {b}
                          </bdi>
                        ))}
                        <time className="shrink-0 text-xs text-fg-subtle" dateTime={m.createdAt}>
                          {messageTime(m.createdAt, i18n.language)}
                        </time>
                      </div>
                    )}
                    <p
                      dir="auto"
                      className="whitespace-pre-wrap [overflow-wrap:anywhere] text-sm leading-relaxed text-fg-soft"
                    >
                      {m.text === null ? (
                        <span className="text-fg-subtle">{t("community.removed")}</span>
                      ) : (
                        withMentions(m.text)
                      )}
                    </p>
                  </div>
                  {m.text !== null && (
                    <MessageActions
                      target={{ community, channel: channel.id, message: m.id }}
                      hub={hub}
                      reply={canWrite ? () => setReplyTo(m) : undefined}
                      mine={mine}
                      report={canReport && !mine}
                      hide={moderates && !mine}
                    />
                  )}
                </article>
              );
            })}
          </>
        )}
      </div>
      {away && (
        <button className="btn-secondary btn-xs self-center" onClick={jump}>
          {t("common.jumpToLatest")}
        </button>
      )}
      <footer className="space-y-2 px-5 pb-4 pt-2">
        <p className="flex items-center gap-1.5 text-xs text-fg-muted">
          {inviteOnly ? <Lock className="size-3.5" /> : <Globe className="size-3.5" />}
          {role === "timedOut" || role === "banned"
            ? t("community.restricted")
            : channel.announcementOnly && role !== "owner"
              ? t("community.announcements")
              : inviteOnly
                ? t("community.membersRead")
                : t("community.public")}
        </p>
        <TypingLine
          names={(typing?.who ?? []).map((who) => who.name || who.handle)}
          more={typing?.more ?? 0}
        />
        {(canWrite || blocked) && feed.status !== "gone" && (
          <Composer
            hub={hub}
            community={community}
            channel={channel}
            refresh={refresh}
            sent={() => {
              setReplyTo(undefined);
              jump();
            }}
            blocked={blocked}
            person={person}
            placeholder={inviteOnly ? t("community.postMembers") : t("community.post")}
            replyTo={feed.messages.find((m) => m.id === replyTo?.id && m.text !== null)}
            cancelReply={() => setReplyTo(undefined)}
            handles={[
              ...new Set([
                ...(pekos ?? []).map((p) => `${p.owner}/${p.name}`),
                // People are known by what they wrote here; the member list is not shown.
                ...feed.messages.filter((m) => !m.peko && m.author !== handle).map((m) => m.author).reverse(),
              ]),
            ]}
          />
        )}
      </footer>
    </section>
  );
}

/** The longest message PekoHub takes. */
const LONGEST_POST = 4000;

function Composer({
  hub,
  community,
  channel,
  refresh,
  sent,
  blocked,
  person,
  placeholder,
  replyTo,
  cancelReply,
  handles,
}: Target & {
  refresh: () => void;
  sent: () => void;
  blocked: boolean;
  person: string | null;
  placeholder: string;
  replyTo?: CommunityMessage;
  cancelReply: () => void;
  handles: string[];
}) {
  const { t } = useTranslation();
  // What you had begun here is still here when you come back to the channel.
  const [draft, setDraft] = useDraft(JSON.stringify(["community", hub, person, channel.id]));
  const box = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (replyTo) box.current?.focus();
  }, [replyTo?.id]);
  // Runtime ADR-161 D5: PekoHub is told while you write here.
  const live = useCommunityLive(hub, person);
  const shown = useTypingSettings()?.enabled === true;
  const typing = useTypingSender(live ? `${community}/${channel.id}` : null, shown, (now) =>
    live?.sendTyping(now),
  );
  const retry = useRef<{ text: string; clientId: string; replyTo?: string } | null>(null);
  const post = useMutation({
    mutationFn: async (text: string) => {
      const parent = replyTo?.id;
      if (retry.current?.text !== text || retry.current.replyTo !== parent) {
        retry.current = { text, clientId: crypto.randomUUID(), ...(parent && { replyTo: parent }) };
      }
      return hubCommunity(hub, { kind: "post", community, channel: channel.id, ...retry.current });
    },
    onSuccess: () => {
      retry.current = null;
      setDraft("");
      sent();
    },
    onError: () => {
      refresh();
    },
  });
  const over = draft.trim().length - LONGEST_POST;
  const submit = () => {
    if (draft.trim() && over <= 0 && !post.isPending && !blocked) {
      typing?.stop();
      post.mutate(draft.trim());
    }
  };
  // The `@handle` under the caret, and which suggestion is highlighted.
  const [caret, setCaret] = useState(0);
  const [highlight, setHighlight] = useState(0);
  const [dismissed, setDismissed] = useState<number>();
  const query = handleQuery(draft, caret);
  const suggestions = query && query.start !== dismissed && !blocked ? handleCandidates(handles, query.query) : [];
  const choose = (name: string) => {
    if (!query) return;
    const next = insertMention(draft, query.start, caret, name);
    setDraft(next.text);
    setCaret(next.caret);
    setHighlight(0);
    requestAnimationFrame(() => {
      box.current?.focus();
      box.current?.setSelectionRange(next.caret, next.caret);
    });
  };
  const pick = (e: React.KeyboardEvent): boolean => {
    if (!suggestions.length || e.nativeEvent.isComposing) return false;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      const step = e.key === "ArrowDown" ? 1 : -1;
      setHighlight((h) => (h + step + suggestions.length) % suggestions.length);
    } else if ((e.key === "Enter" && !e.shiftKey) || e.key === "Tab") {
      choose(suggestions[Math.min(highlight, suggestions.length - 1)]);
    } else if (e.key === "Escape") setDismissed(query?.start);
    else return false;
    e.preventDefault();
    return true;
  };
  return (
    <div className="relative">
      {!!suggestions.length && (
        <ul
          role="listbox"
          aria-label={t("channel.composer.mentionLabel")}
          className="popover absolute bottom-full left-0 z-20 mb-2 min-w-48"
        >
          {suggestions.map((name, i) => (
            <li
              key={name}
              role="option"
              aria-selected={i === highlight}
              onMouseDown={(e) => {
                e.preventDefault();
                choose(name);
              }}
              className={`cursor-pointer rounded-lg px-2.5 py-1.5 text-sm ${
                i === highlight ? "bg-brand-soft text-fg" : "text-fg-soft hover:bg-surface-sunken"
              }`}
            >
              @{name}
            </li>
          ))}
        </ul>
      )}
      {!!post.data?.offline?.length && !draft && (
        <p role="status" className="mb-1 text-xs text-fg-muted">
          {t("community.willAnswerLater", { names: post.data.offline.join(", ") })}
        </p>
      )}
      {over > 0 && (
        <p role="alert" className="mb-1 text-xs text-fg-muted">
          {t("community.tooLong", { n: over })}
        </p>
      )}
      {post.error && (
        <p className="note-danger" role="alert">
          {post.error.message}
        </p>
      )}
      {replyTo && (
        <p className="mb-1 flex items-center gap-1 text-xs text-fg-muted">
          <CornerDownRight className="h-3 w-3 shrink-0" aria-hidden />
          <span className="min-w-0 flex-1 truncate">
            {t("community.replyingTo", { name: "@" + replyTo.author })}: {replyTo.text}
          </span>
          <button className="btn-ghost btn-xs" aria-label={t("community.cancelReply")} onClick={cancelReply}>
            <X className="size-3.5" />
          </button>
        </p>
      )}
      <div className="flex items-end gap-2 rounded-xl border border-line-strong bg-surface-card p-2 focus-within:border-brand">
        <textarea
          ref={box}
          className="min-w-0 flex-1 resize-none bg-transparent px-2 py-1 text-sm outline-none"
          aria-label={placeholder}
          placeholder={placeholder}
          rows={2}
          value={draft}
          readOnly={post.isPending || blocked}
          onSelect={(e) => setCaret(e.currentTarget.selectionStart)}
          onChange={(e) => {
            setDraft(e.target.value);
            setCaret(e.target.selectionStart);
            setHighlight(0);
            typing?.edit(e.target.value);
          }}
          onKeyDown={(e) => {
            if (pick(e)) return;
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              submit();
            } else if (e.key === "Escape" && replyTo) cancelReply();
          }}
        />
        <button
          className="btn-primary btn-sm"
          aria-label={t("common.send")}
          onClick={submit}
          disabled={post.isPending || blocked || !draft.trim() || over > 0}
        >
          <Send className="size-4" />
        </button>
      </div>
    </div>
  );
}

type Asking = "report" | "delete" | "hide";

/** What you can do with a message, shown over it: answer, take back your own, report or hide another's. */
function MessageActions({
  hub,
  target,
  reply,
  mine,
  report,
  hide,
}: {
  hub: string;
  target: { community: string; channel: string; message: string };
  reply?: () => void;
  mine: boolean;
  report: boolean;
  hide: boolean;
}) {
  const { t } = useTranslation();
  const [asking, setAsking] = useState<Asking>();
  const act = useMutation({
    mutationFn: (operation: CommunityOperation) => hubCommunity(hub, operation),
    onSuccess: () => setAsking(undefined),
  });
  const place = "absolute right-2 top-1.5 z-10";
  const box = "flex min-w-0 flex-wrap items-center gap-1 rounded-lg border border-line bg-surface-card p-1 shadow-pop";
  if (act.isSuccess && act.variables.kind === "report") {
    return (
      <span role="status" className={`${place} rounded-md bg-surface-card px-1.5 py-0.5 text-xs text-fg-muted`}>
        {t("community.reported")}
      </span>
    );
  }
  if (asking) {
    return (
      <form
        className={`${place} ${box}`}
        onSubmit={(e) => {
          e.preventDefault();
          if (asking !== "report") return act.mutate({ kind: asking, ...target });
          const reason = String(new FormData(e.currentTarget).get("reason")).trim();
          if (reason) act.mutate({ kind: "report", ...target, reason });
        }}
      >
        {asking === "report" ? (
          <input
            className="input input-sm"
            name="reason"
            autoFocus
            required
            maxLength={500}
            aria-label={t("community.reason")}
            placeholder={t("community.reason")}
          />
        ) : (
          <span className="px-1.5 text-xs">{t(asking === "delete" ? "community.deleteAsk" : "community.hideAsk")}</span>
        )}
        <button className={asking === "report" ? "btn-secondary btn-xs" : "btn-danger btn-xs"} disabled={act.isPending}>
          {asking === "report" ? t("common.send") : asking === "delete" ? t("common.delete") : t("community.hideMessage")}
        </button>
        <button
          type="button"
          className="btn-ghost btn-xs"
          onClick={() => {
            act.reset();
            setAsking(undefined);
          }}
        >
          {t("common.cancel")}
        </button>
        {act.error && (
          <p role="alert" className="px-1.5 text-xs">
            {act.error.message}
          </p>
        )}
      </form>
    );
  }
  const button = (label: string, Icon: LucideIcon, onClick: () => void) => (
    <button className="btn-ghost btn-xs" aria-label={label} title={label} onClick={onClick}>
      <Icon className="size-3.5" />
    </button>
  );
  return (
    <span
      className={`${place} flex rounded-lg border border-line bg-surface-card opacity-0 focus-within:opacity-100 group-hover:opacity-100 empty:hidden`}
    >
      {reply && button(t("chat.message.reply"), CornerUpLeft, reply)}
      {mine && button(t("community.deleteMessage"), Trash2, () => setAsking("delete"))}
      {hide && button(t("community.hideMessage"), EyeOff, () => setAsking("hide"))}
      {report && button(t("community.report"), Flag, () => setAsking("report"))}
    </span>
  );
}
