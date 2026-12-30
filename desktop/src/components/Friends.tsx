import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2 } from "lucide-react";
import { useTranslation } from "react-i18next";
import {
  answerFriends,
  friends as readFriends,
  setFriend,
  setOpenToMessages,
  type Friend,
  type FriendsList,
} from "../lib/api";
import ConfirmModal from "./modals/ConfirmModal";
import { ChatSectionLabel } from "./PeopleSection";

const KEY = ["friends"];

const nameOf = (friend: Friend) => friend.name ?? (friend.handle ? `@${friend.handle}` : friend.account);

const said = (error: unknown) => String(error instanceof Error ? error.message : error);

/** Your friends as PekoHub keeps them (Hub ADR-021); null when not signed in. */
export function useFriends(enabled = true) {
  return useQuery({ queryKey: KEY, queryFn: readFriends, enabled, staleTime: 30_000, retry: false });
}

/** Make someone a friend, or end it for both. */
export function useSetFriend() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (v: { account: string; friend: boolean }) => setFriend(v.account, v.friend),
    onSuccess: (now) => {
      qc.setQueryData(KEY, now);
      // It may have closed your chat with them, or opened it again.
      void qc.invalidateQueries({ queryKey: ["person-dms"] });
    },
    // It is kept and sent later, so the list may differ from what is shown.
    onError: () => void qc.invalidateQueries({ queryKey: KEY }),
  });
}

/** Before a friend is removed: it closes your chat, and it takes both of you to undo. */
export function ConfirmRemoveFriend({
  friend,
  onCancel,
  onConfirm,
}: {
  friend: { account: string; name: string } | null;
  onCancel: () => void;
  onConfirm: (account: string) => void;
}) {
  const { t } = useTranslation();
  return (
    <ConfirmModal
      open={!!friend}
      variant="danger"
      title={t("people.friends.removeTitle", { name: friend?.name ?? "" })}
      message={t("people.friends.removeBody")}
      confirmText={t("people.friends.remove")}
      onCancel={onCancel}
      onConfirm={() => friend && onConfirm(friend.account)}
    />
  );
}

/** In place of the composer once your friendship ended: why, and asking again. */
export function ClosedChat({ account, name }: { account: string; name: string }) {
  const { t } = useTranslation();
  const { data } = useFriends();
  const change = useSetFriend();
  const asked = data?.waiting.some((friend) => friend.account === account);
  return (
    <div
      className="m-4 mt-2 rounded-xl border border-line bg-surface-raised px-4 py-3 text-center text-xs text-fg-muted"
      data-testid="chat-closed"
    >
      <p>{t("people.friends.closed", { name })}</p>
      {asked ? (
        <p className="mt-1 text-fg-soft">{t("people.friends.asked", { name })}</p>
      ) : (
        <button
          type="button"
          disabled={change.isPending}
          onClick={() => change.mutate({ account, friend: true })}
          className="btn-secondary btn-sm mt-2"
        >
          {t("people.friends.askAgain")}
        </button>
      )}
      {change.error && <div className="mt-2 text-danger">{said(change.error)}</div>}
    </div>
  );
}

/**
 * Asked once: which of the people you already talk to are friends (Hub
 * ADR-021 D5). PekoHub learns nothing of them before you answer.
 */
export function AskAboutContacts() {
  const { data } = useFriends();
  return data && data.askAbout.length > 0 ? <ContactsCard people={data.askAbout} /> : null;
}

function ContactsCard({ people }: { people: Friend[] }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const [left, setLeft] = useState<string[]>([]);
  const answer = useMutation({
    mutationFn: (accounts: string[]) => answerFriends(accounts),
    onSuccess: (now: FriendsList) => qc.setQueryData(KEY, now),
  });
  const chosen = people.map((p) => p.account).filter((account) => !left.includes(account));
  return (
    <div className="mb-2" data-testid="ask-about-contacts">
      <ChatSectionLabel>{t("people.friends.askTitle")}</ChatSectionLabel>
      <div className="card p-2.5 text-sm">
        <p className="text-xs text-fg-muted">{t("people.friends.askBody")}</p>
        <ul className="mt-2 max-h-48 space-y-1 overflow-y-auto">
          {people.map((person) => (
            <li key={person.account}>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={!left.includes(person.account)}
                  onChange={(e) =>
                    setLeft((now) =>
                      e.target.checked ? now.filter((a) => a !== person.account) : [...now, person.account],
                    )
                  }
                />
                <span className="min-w-0 truncate text-fg">{nameOf(person)}</span>
              </label>
            </li>
          ))}
        </ul>
        <div className="mt-2 flex gap-2">
          <button
            type="button"
            disabled={answer.isPending || chosen.length === 0}
            onClick={() => answer.mutate(chosen)}
            className="btn-primary btn-sm"
          >
            {t("people.friends.askYes")}
          </button>
          <button
            type="button"
            disabled={answer.isPending}
            onClick={() => answer.mutate([])}
            className="btn-ghost btn-xs"
          >
            {t("people.friends.askNo")}
          </button>
        </div>
        {answer.error && <div className="mt-2 text-xs text-danger">{said(answer.error)}</div>}
      </div>
    </div>
  );
}

/** Your friends, and whether everyone may message you, in Settings. */
export default function FriendsSetting({ className }: { className?: string }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const { data, isLoading, error } = useFriends();
  const change = useSetFriend();
  const [removing, setRemoving] = useState<{ account: string; name: string } | null>(null);
  const open = useMutation({
    mutationFn: setOpenToMessages,
    onSuccess: (now) => qc.setQueryData(KEY, now),
  });
  if (!isLoading && !error && !data) return null;
  const row = (friend: Friend, waits: boolean) => (
    <li key={friend.account} className="flex items-center gap-2 px-3 py-2.5" data-testid={`friend-${friend.account}`}>
      <div className="min-w-0 flex-1 truncate text-sm text-fg">
        {nameOf(friend)}
        {friend.name && friend.handle && <span className="text-fg-subtle"> @{friend.handle}</span>}
      </div>
      {waits && <span className="shrink-0 text-xs text-fg-subtle">{t("people.invited")}</span>}
      <button
        type="button"
        disabled={change.isPending}
        aria-label={`${t("common.remove")}: ${nameOf(friend)}`}
        onClick={() =>
          waits
            ? change.mutate({ account: friend.account, friend: false })
            : setRemoving({ account: friend.account, name: nameOf(friend) })
        }
        className="btn-secondary btn-xs shrink-0"
      >
        {t("common.remove")}
      </button>
    </li>
  );
  return (
    <div className={className} data-testid="friends-setting">
      <h3 className="h-section">{t("people.friends.title")}</h3>
      <p className="field-hint mt-0.5">{t("people.friends.hint")}</p>
      {data ? (
        <>
          {data.friends.length + data.waiting.length === 0 ? (
            <div className="mt-3 text-xs text-fg-subtle">{t("people.friends.empty")}</div>
          ) : (
            <ul className="rows mt-3">
              {data.friends.map((friend) => row(friend, false))}
              {data.waiting.map((friend) => row(friend, true))}
            </ul>
          )}
          <label className="mt-4 flex items-start gap-2.5">
            <input
              type="checkbox"
              role="switch"
              className="mt-0.5"
              checked={data.openToMessages}
              disabled={open.isPending}
              onChange={(e) => open.mutate(e.target.checked)}
            />
            <span>
              <span className="block text-sm text-fg">{t("people.friends.open")}</span>
              <span className="field-hint block">{t("people.friends.openHint")}</span>
            </span>
          </label>
        </>
      ) : isLoading ? (
        <Loader2 className="mt-3 h-3.5 w-3.5 animate-spin text-fg-subtle" />
      ) : null}
      <ConfirmRemoveFriend
        friend={removing}
        onCancel={() => setRemoving(null)}
        onConfirm={(account) => {
          change.mutate({ account, friend: false });
          setRemoving(null);
        }}
      />
      {(error ?? change.error ?? open.error) != null && (
        <div className="mt-2 text-xs text-danger">{said(error ?? change.error ?? open.error)}</div>
      )}
    </div>
  );
}
