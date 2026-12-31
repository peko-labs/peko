import { useTranslation } from "react-i18next";

import ProfileCard, { CardLinks, CardName, CardStatus, hasPictures, useCardFrame } from "../cards/ProfileCard";
import { useNameplate } from "../cards/Nameplate";
import { useJoinedCommunities } from "../../hooks/useCommunity";
import { usePekoDirectory } from "../../hooks/usePekoDirectory";
import { usePrincipals } from "../../hooks/usePrincipals";
import { useYourProfile } from "../../hooks/useYourProfile";
import type { CardChange } from "../../types";
import { CommunityPicture } from "../CommunityProfile";
import PekoAvatar from "../peko/PekoAvatar";
import { YourFace } from "../YourProfile";

const FIELDS = [
  "nameColor",
  "nameFont",
  "status",
  "links",
  "page",
  "widget",
  "banner",
  "background",
  "frame",
  "effect",
  "nameplate",
] as const;
type Field = (typeof FIELDS)[number];

/**
 * A change a peko wants to make to your profile card, to its own or to a
 * community's of yours (runtime ADR-167): the card as others would see it, with every
 * decoration, also while this window shows basic cards only. PekoHub
 * changes nothing until you allow it.
 */
export default function CardApproval({
  peko,
  change,
  busy,
  onDecide,
}: {
  peko: string;
  change: CardChange;
  busy: boolean;
  onDecide: (approve: boolean) => void;
}) {
  const { t } = useTranslation();
  const directory = usePekoDirectory();
  const { data: pekos } = usePrincipals();
  const { profile } = useYourProfile();
  const look = change.after;
  const still = useCardFrame(look, false);
  const plate = useNameplate(look, false);

  const asker = directory.resolve(peko).label;
  const yours = change.whose === "owner";
  const space = change.community ?? null;
  const joined = useJoinedCommunities(!!space).data?.find((c) => c.id === space?.id);
  const community = space && { picture: null, description: null, ...joined, name: space.name };
  const title = space
    ? t("chat.card.titleCommunity", { peko: asker, community: space.name })
    : t(yours ? "chat.card.titleOwner" : "chat.card.titlePeko", { peko: asker });
  const name = space ? space.name : yours ? (profile?.name ?? directory.yourName) : asker;
  const handle = space ? null : yours ? (profile?.handle ?? directory.yourHandle) : peko;
  const bio = space ? community?.description : yours ? profile?.bio : pekos?.find((p) => p.name === peko)?.description;
  const face = (size: "md" | "lg" | "card", frame: string | null) =>
    community ? (
      <CommunityPicture community={community} size={size === "card" ? "card" : "sm"} frame={frame} />
    ) : yours && profile ? (
      <YourFace profile={profile} size={size} frame={frame} />
    ) : (
      <PekoAvatar peko={directory.identityOf(yours ? name : peko)} size={size} frame={frame} />
    );
  // The moving frame is the frame, to whoever reads the list. A field this
  // version does not know is shown by PekoHub's own name.
  const changed = [...new Set(change.changed.map((f) => (f === "frameMoving" ? "frame" : f)))].map((f) =>
    (FIELDS as readonly string[]).includes(f) ? t(`chat.card.fields.${f as Field}`) : f,
  );

  return (
    <section
      aria-label={title}
      data-testid="card-approval"
      className="rounded-xl border border-line-strong bg-surface-raised p-3.5 text-sm"
    >
      <p className="flex items-center gap-1.5 text-fg">
        <PekoAvatar peko={directory.identityOf(peko)} size="xs" />
        <span>{title}</span>
      </p>
      <p className="mt-1 text-xs text-fg-muted">
        {t("chat.card.what")} {t("chat.card.changes", { fields: changed.join(", ") })}
      </p>
      <div className="mt-3 w-full max-w-80 rounded-xl border border-line bg-surface-card">
        {hasPictures(look) ? (
          <ProfileCard look={look} face={(frame) => face("card", frame)} name={name} handle={handle} bio={bio} />
        ) : (
          <div className="flex items-start gap-3 p-4">
            {face("lg", null)}
            <div className="min-w-0 flex-1">
              <p className="break-words font-semibold text-fg">
                <CardName look={look} name={name} size={14} />
              </p>
              {handle && <p className="truncate text-xs text-fg-muted">@{handle}</p>}
              <CardStatus look={look} />
              {bio && <p className="mt-1.5 whitespace-pre-line break-words text-xs text-fg-soft">{bio}</p>}
              <CardLinks look={look} name={name} />
            </div>
          </div>
        )}
      </div>
      {(look.pictures.nameplate || look.pictures.frame) && (
        <>
          <p className="mt-3 text-xs text-fg-muted">{t(space ? "chat.card.inCommunity" : "chat.card.inList")}</p>
          <div
            className={`mt-1.5 flex w-full max-w-80 items-center gap-3 rounded-lg border border-line px-2.5 py-2.5 ${plate?.className ?? "bg-surface-card text-fg"}`}
            style={plate?.style}
            data-testid="card-approval-row"
          >
            {face("md", still)}
            <span className="truncate font-medium">{name}</span>
          </div>
        </>
      )}
      <div className="mt-3 flex flex-wrap gap-2">
        <button type="button" disabled={busy} onClick={() => onDecide(true)} className="btn-primary btn-sm">
          {t("chat.card.allow")}
        </button>
        <button type="button" disabled={busy} onClick={() => onDecide(false)} className="btn-secondary btn-sm">
          {t("chat.publish.refuseEdit")}
        </button>
      </div>
    </section>
  );
}
