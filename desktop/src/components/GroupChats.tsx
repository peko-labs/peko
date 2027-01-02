import { useEffect, useMemo, useRef, useState } from "react";
import { useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { Loader2, Mail, Users } from "lucide-react";
import ContextMenu, { MenuDivider, MenuItem } from "./ContextMenu";

import { requestGroupAction, type GroupAction } from "../lib/groupActions";
import { useTranslation } from "react-i18next";
import { channelInfoQuery, hasLeftGroup, useChannels } from "../hooks/useChannels";
import { usePrincipals } from "../hooks/usePrincipals";
import {
  groupInvitationAnswer,
  groupInvitations,
  personGroups,
  type GroupInvitation,
} from "../lib/api";
import GroupFace from "./GroupFace";
import { markSeen } from "../lib/unread";
import { usePekoBeside } from "../hooks/usePekoBeside";
import { pekoTitle } from "../lib/pekoIdentity";
import { RailPopover } from "./rail/RailItem";
import ChatLabel from "./ChatLabel";
import TypingPreview from "./TypingPreview";

export function useGroupDirectory() {
  const navigate = useNavigate();
  const { data: principals } = usePrincipals();
  const principalNames = useMemo(() => (principals ?? []).map((p) => p.name), [principals]);
  const { data: pekoChannels, isLoading } = useChannels(principalNames);

  const { data: joined, isLoading: loadingJoined } = useQuery({
    queryKey: ["person-groups"],
    queryFn: personGroups,
    refetchInterval: 30_000,
  });

  const channels = useMemo(() => {
    const rows = [...(pekoChannels ?? [])];
    for (const g of joined ?? []) {
      if (!rows.some((r) => r.channelId === g.channelId)) {
        rows.push({ channelId: g.channelId, runtimeId: "local", memberPrincipals: [] });
      }
    }
    return rows;
  }, [pekoChannels, joined]);

  // Groups you left are hidden.
  const infos = useQueries({ queries: channels.map((c) => channelInfoQuery(c.channelId)) });
  const visible = channels.flatMap((channel, i) =>
    hasLeftGroup(infos[i]?.data, infos[i]?.error)
      ? []
      : [{ ...channel, canInvite: infos[i]?.data?.group?.homeHere, name: infos[i]?.data?.name, members: infos[i]?.data?.members?.length }],
  );

  function open(selectedId: string, runtimeId: string, memberPrincipals: string[]) {
    // Post as the first of your pekos in the group until you pick another.
    const sender = memberPrincipals[0];
    navigate({
      to: "/channels/$channelId",
      params: { channelId: selectedId },
      search: sender ? { runtimeId, sender } : { runtimeId },
    });
  }

  return { visible, isLoading: isLoading || loadingJoined, open };
}

/** How often to look for a group just asked to join. */
export const JOIN_POLL_MS = 1_500;

export function GroupInvitations() {
  const { data: invitations } = useQuery({
    queryKey: ["group-invitations"],
    queryFn: groupInvitations,
    refetchInterval: 30_000,
  });
  return invitations?.map((i) => <InvitationRow key={i.channelId} invitation={i} />);
}

export function GroupRow({
  group,
  active,
  at,
  unread,
  rowClass,
  onSelect,
}: {
  group: ReturnType<typeof useGroupDirectory>["visible"][number];
  active: boolean;
  at?: string;
  unread: number;
  rowClass: string;
  onSelect: () => void;
}) {
  const { t } = useTranslation();
  const { channelId } = group;
  const name = group.name ?? channelId;
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  // Your peko for this group, to open beside it.
  const { peko } = usePekoBeside(channelId);
  // Open the group, then ask its page for what was chosen.
  function ask(action: GroupAction) {
    setMenu(null);
    onSelect();
    requestGroupAction(channelId, action);
  }
  function pick(run: () => void) {
    setMenu(null);
    run();
  }
  return (
    <>
      {menu && (
        <ContextMenu at={menu} label={name} onClose={() => setMenu(null)} testId={`group-menu-${channelId}`}>
          <MenuItem disabled={!unread} onClick={() => pick(() => markSeen(channelId))}>
            {t("sidebar.context.markRead")}
          </MenuItem>
          {(group.canInvite || peko) && <MenuDivider />}
          {group.canInvite && <MenuItem onClick={() => ask("invite")}>{t("sidebar.context.invite")}</MenuItem>}
          {peko && (
            <MenuItem onClick={() => ask("peko")}>{t("chat.panel.beside", { name: pekoTitle(peko) })}</MenuItem>
          )}
          <MenuDivider />
          <MenuItem onClick={() => ask("profile")}>{t("sidebar.context.groupProfile")}</MenuItem>
          <MenuItem onClick={() => ask("settings")}>{t("channel.settings.title")}</MenuItem>
          <MenuDivider />
          <MenuItem danger onClick={() => ask("leave")}>
            {t("channel.header.leaveTitle")}
          </MenuItem>
        </ContextMenu>
      )}
      <button
        type="button"
        className={rowClass}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY });
        }}
        aria-current={active ? "page" : undefined}
        data-unread={unread && !active ? "true" : undefined}
        onClick={onSelect}
        data-testid={`channel-row-${channelId}`}
      >
        <GroupFace channelId={channelId} name={name} />
        <ChatLabel
          name={name}
          at={at}
          unread={active ? 0 : unread}
          detail={
            <TypingPreview channel={channelId}>
              {t("channel.header.group")}
              {group.members != null && (
                <span className="ml-2 inline-flex items-center gap-1 align-middle">
                  <Users aria-label={t("channel.card.members")} className="size-3" />
                  {group.members}
                </span>
              )}
            </TypingPreview>
          }
        />
        {unread > 0 && !active && (
          <span className="count-badge shrink-0" aria-label={t("sidebar.unread", { n: unread })}>
            {unread > 99 ? "99+" : unread}
          </span>
        )}
      </button>
    </>
  );
}

/** A group on another computer inviting you: Join or Decline beside it. */
function InvitationRow({ invitation: i }: { invitation: GroupInvitation }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const navigate = useNavigate();
  const anchor = useRef<HTMLButtonElement | null>(null);
  const [open, setOpen] = useState(false);
  const answer = useMutation({
    mutationFn: (accept: boolean) => groupInvitationAnswer(i.channelId, accept),
    onSuccess: (_, accept) => {
      void qc.invalidateQueries({ queryKey: ["group-invitations"] });
      void qc.invalidateQueries({ queryKey: ["person-groups"] });
      if (!accept) setOpen(false);
    },
  });
  // An accepted invitation becomes a group once admitted: look
  // often until it is listed, then open it.
  const accepted = answer.isSuccess && answer.variables === true;
  const { data: joined } = useQuery({
    queryKey: ["person-groups"],
    queryFn: personGroups,
    enabled: accepted,
    refetchInterval: accepted ? JOIN_POLL_MS : false,
  });
  const arrived = accepted && (joined ?? []).some((g) => g.channelId === i.channelId);
  useEffect(() => {
    if (!arrived) return;
    setOpen(false);
    navigate({ to: "/channels/$channelId", params: { channelId: i.channelId }, search: { runtimeId: "local" } });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [arrived]);

  return (
    <div data-testid="group-invitations" className="contents">
      <button
        type="button"
        className="mb-1 flex w-full items-center gap-2 rounded-lg bg-brand-soft px-2.5 py-2 text-left text-sm text-brand-text"
        ref={anchor}
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        data-testid={`invitation-tile-${i.channelId}`}
      >
        <Mail className="size-4 shrink-0" />
        <span className="truncate">{t("layout.rail.invitationLabel", { name: i.name })}</span>
      </button>
      {open && (
        <RailPopover anchor={anchor.current} onClose={() => setOpen(false)}>
          <div data-testid={`invitation-${i.channelId}`}>
            <div className="eyebrow">{t("layout.rail.invitation")}</div>
            <div className="mt-1.5 truncate text-sm font-semibold text-fg">{i.name}</div>
            <div className="mt-0.5 truncate text-xs text-fg-muted">
              {t("layout.rail.invitationSummary", { count: i.members, inviter: i.inviter })}
            </div>
            {accepted && !arrived && (
              <div className="mt-2 flex items-center gap-1.5 text-xs text-fg-muted">
                <Loader2 className="h-3 w-3 animate-spin" /> {t("layout.rail.joining")}
              </div>
            )}
            {answer.error && (
              <div className="mt-2 text-xs text-danger">
                {String(answer.error instanceof Error ? answer.error.message : answer.error)}
              </div>
            )}
            <div className="mt-3 flex gap-2">
              <button
                type="button"
                disabled={answer.isPending || accepted}
                onClick={() => answer.mutate(true)}
                className="btn-primary btn-sm flex-1"
              >
                {t("common.join")}
              </button>
              <button
                type="button"
                disabled={answer.isPending || accepted}
                onClick={() => answer.mutate(false)}
                className="btn-secondary btn-sm flex-1"
              >
                {t("common.decline")}
              </button>
            </div>
          </div>
        </RailPopover>
      )}
    </div>
  );
}
