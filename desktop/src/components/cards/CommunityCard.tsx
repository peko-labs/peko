import { useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import AnchoredCard from "../AnchoredCard";
import { CommunityPicture } from "../CommunityProfile";
import { useLook } from "../../hooks/useCards";
import { isDecorated } from "../../lib/cards";
import type { Community } from "../../lib/communities";
import CardTools from "./CardTools";
import { useNameplate } from "./Nameplate";
import ProfileCard, { CardLinks, CardName, CardStatus, hasPictures, useCardFrame } from "./ProfileCard";

/**
 * A community at the head of its channels (hub ADR-025 D10): its picture in
 * its frame and its name on its nameplate, both standing still, as in a list
 * of chats. A click opens its whole card beside it.
 */
export default function CommunityHeader({
  community,
  hub,
  signedIn,
  isOwner,
  facts,
  children,
}: {
  community: Community;
  hub: string;
  /** Someone signed in may report it. */
  signedIn: boolean;
  isOwner: boolean;
  /** Under its name. */
  facts: ReactNode;
  /** At the right of its name. */
  children?: ReactNode;
}) {
  const { t } = useTranslation();
  const [anchor, setAnchor] = useState<HTMLElement | null>(null);
  const [reported, setReported] = useState(false);
  const { look, basic, plain } = useLook("communities", community.id, community.card);
  const plate = useNameplate(look, false);
  const frame = useCardFrame(look, false);
  const { name } = community;
  const tools = (
    <>
      <div className="mt-2">{facts}</div>
      <CardTools
        kind="communities"
        id={community.id}
        target={signedIn && !isOwner ? `community:${community.slug}` : null}
        hub={hub}
        plain={plain}
        canBePlain={!basic && !plain && !!community.card && isDecorated(community.card)}
        sent={reported}
        onSent={() => setReported(true)}
      />
    </>
  );
  return (
    <div
      className={`flex items-start gap-3 ${plate ? `-mx-2 rounded-lg px-2 py-2.5 ${plate.className}` : ""}`}
      style={plate?.style}
      data-testid="community-header"
    >
      <button
        type="button"
        onClick={(e) => {
          const at = e.currentTarget;
          setAnchor((was) => (was ? null : at));
        }}
        aria-expanded={!!anchor}
        aria-label={t("hub.profile.of", { name })}
        className="shrink-0 transition-opacity hover:opacity-80"
      >
        <CommunityPicture community={community} frame={frame} />
      </button>
      <div className="min-w-0 flex-1">
        <h1 className="truncate font-semibold" title={name}>
          <CardName look={look} ground={look?.bases.nameplate} name={name} size={16} />
        </h1>
        {facts}
      </div>
      {children}
      {anchor && (
        <AnchoredCard
          anchor={anchor}
          onClose={() => setAnchor(null)}
          label={t("hub.profile.of", { name })}
          testId="community-card"
        >
          <CommunityCard look={look} community={community}>
            {tools}
          </CommunityCard>
        </AnchoredCard>
      )}
    </div>
  );
}

/** A community's card as it opens, in `look`. */
export function CommunityCard({
  community,
  look,
  children,
}: {
  community: Pick<Community, "name" | "picture" | "description">;
  look: Community["card"];
  children?: ReactNode;
}) {
  const { name, description } = community;
  if (look && hasPictures(look)) {
    return (
      <ProfileCard
        look={look}
        face={(frame) => <CommunityPicture community={community} size="card" frame={frame} />}
        name={name}
        bio={description}
      >
        {children}
      </ProfileCard>
    );
  }
  return (
    <div className="flex items-start gap-3 p-5 text-fg">
      <CommunityPicture community={community} />
      <div className="min-w-0 flex-1">
        <p className="break-words text-sm font-semibold">
          <CardName look={look ?? null} name={name} size={14} />
        </p>
        <CardStatus look={look ?? null} />
        {description && <p className="mt-1.5 whitespace-pre-line break-words text-xs text-fg-soft">{description}</p>}
        <CardLinks look={look ?? null} name={name} />
        {children}
      </div>
    </div>
  );
}
