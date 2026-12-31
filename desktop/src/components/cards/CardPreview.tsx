import type { ReactNode } from "react";

import type { CardLook } from "../../types";
import { useNameplate } from "./Nameplate";
import ProfileCard, { CardLinks, CardName, CardStatus, hasPictures, useCardFrame } from "./ProfileCard";

/**
 * A card as others would see it, with every decoration, also while this
 * window shows basic cards only: whole, and as a row in a list.
 */
export default function CardPreview({
  look,
  face,
  name,
  handle,
  bio,
  inList,
}: {
  look: CardLook;
  face: (size: "md" | "lg" | "card", frame: string | null) => ReactNode;
  name: string;
  handle?: string | null;
  bio?: string | null;
  /** Said above the row. */
  inList: string;
}) {
  const still = useCardFrame(look, false);
  const plate = useNameplate(look, false);
  return (
    <>
      <div className="w-full max-w-80 rounded-xl border border-line bg-surface-card">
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
          <p className="mt-3 text-xs text-fg-muted">{inList}</p>
          <div
            className={`mt-1.5 flex w-full max-w-80 items-center gap-3 rounded-lg border border-line px-2.5 py-2.5 ${plate?.className ?? "bg-surface-card text-fg"}`}
            style={plate?.style}
            data-testid="card-preview-row"
          >
            {face("md", still)}
            <span className="truncate font-medium">{name}</span>
          </div>
        </>
      )}
    </>
  );
}
