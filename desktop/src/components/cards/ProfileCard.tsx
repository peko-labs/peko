import { useEffect, useState, type ReactNode } from "react";
import { ExternalLink } from "lucide-react";
import { openUrl } from "@tauri-apps/plugin-opener";

import { useCardPicture, useLessMotion } from "../../hooks/useCards";
import { cardLink, groundOf, nameFont, readable } from "../../lib/cards";
import type { CardLook } from "../../types";

/** How long the longest effect plays, and a little (hub ADR-025 D3). */
const EFFECT_MS = 3300;

/** The app's own card surfaces (`--surface-card`), for a name's colour. */
const surface = () => (document.documentElement.classList.contains("dark") ? "#1d1e22" : "#ffffff");

/** A name in its colour and lettering. */
export function CardName({ look, ground, name, size }: { look: CardLook | null; ground?: string; name: string; size: number }) {
  const font = nameFont(look?.nameFont ?? null);
  return (
    <span
      data-testid="card-name"
      style={{
        color: readable(look?.nameColor ?? null, ground ?? surface()) ?? undefined,
        fontFamily: font ? `"${font.family}", var(--font-sans)` : undefined,
        fontWeight: font ? (font.weight ?? 700) : undefined,
        fontSize: size * (font?.scale ?? 1),
      }}
    >
      {name}
    </span>
  );
}

/** A status. */
export function CardStatus({ look }: { look: CardLook | null }) {
  if (!look?.status) return null;
  return (
    <p className="mt-2 inline-block max-w-full break-words rounded-xl bg-fg/10 px-2.5 py-1 text-xs text-fg-soft" data-testid="card-status">
      {look.status}
    </p>
  );
}

/** A card's links, each by its whole address. */
export function CardLinks({ look }: { look: CardLook | null }) {
  const links = (look?.links ?? []).flatMap((link) => cardLink(link) ?? []);
  if (links.length === 0) return null;
  return (
    <ul className="mt-2 space-y-1" data-testid="card-links">
      {links.map(({ url, shown }) => (
        <li key={url}>
          <button
            type="button"
            onClick={() => void openUrl(url)}
            className="inline-flex max-w-full items-start gap-1.5 text-left text-xs text-brand-text underline underline-offset-2"
          >
            <ExternalLink className="mt-0.5 h-3 w-3 shrink-0" aria-hidden="true" />
            <span className="min-w-0 break-all">{shown}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

/** Plays once over the card as it opens. */
function Effect({ address }: { address: string | undefined }) {
  const less = useLessMotion();
  const picture = useCardPicture(less ? undefined : address);
  // A picture already shown would stand at its end: another address plays it again.
  const [run] = useState(() => Date.now());
  const [over, setOver] = useState(false);
  useEffect(() => {
    if (!picture) return;
    const end = setTimeout(() => setOver(true), EFFECT_MS);
    return () => clearTimeout(end);
  }, [picture]);
  if (!picture || over) return null;
  return (
    <img
      src={`${picture}#${run}`}
      alt=""
      aria-hidden="true"
      data-testid="card-effect"
      className="pointer-events-none absolute inset-0 z-10 h-full w-full object-cover"
    />
  );
}

/** The frame around a face: moving on an open card, else still. */
export function useCardFrame(look: CardLook | null, moving: boolean): string | null {
  const less = useLessMotion();
  const { frame, frameMoving } = look?.pictures ?? {};
  return useCardPicture(moving && !less ? (frameMoving ?? frame) : frame);
}

/** The card has pictures, so it is drawn as [`ProfileCard`]. */
export const hasPictures = (look: CardLook | null): look is CardLook =>
  !!look && Object.keys(look.pictures).some((part) => part !== "nameplate");

/**
 * A profile card with its owner's decorations: banner, background, a frame
 * around the face, and an effect as it opens. What has none is drawn as the
 * basic card. The words stay on a ground they can be read on, whatever the
 * picture under them.
 */
export default function ProfileCard({
  look,
  face,
  name,
  handle,
  bio,
  corner,
  children,
  testId,
}: {
  look: CardLook;
  /** The face at this card's size (`card`), in `frame`. */
  face: (frame: string | null) => ReactNode;
  name: string;
  handle?: string | null;
  bio?: string | null;
  /** At its top right. */
  corner?: ReactNode;
  children?: ReactNode;
  testId?: string;
}) {
  const banner = useCardPicture(look.pictures.banner);
  const background = useCardPicture(look.pictures.background);
  const frame = useCardFrame(look, true);
  const ground = background ? groundOf(look.bases.background) : null;
  return (
    <div
      data-testid={testId}
      className={`relative overflow-hidden rounded-[inherit] bg-surface-card text-fg ${ground?.theme ?? ""}`}
      style={ground ? { backgroundColor: ground.color } : undefined}
    >
      {background && (
        <img src={background} alt="" aria-hidden="true" className="absolute inset-0 h-full w-full object-cover" />
      )}
      <div className="relative">
        {banner ? (
          <img src={banner} alt="" aria-hidden="true" className="block aspect-[5/2] w-full object-cover" data-testid="card-banner" />
        ) : (
          <div className={look.pictures.banner ? "aspect-[5/2]" : `h-14 ${background ? "" : "bg-brand-soft"}`} />
        )}
        {corner && <div className="absolute right-2 top-2 flex items-center gap-1 rounded-lg bg-surface-card/85">{corner}</div>}
        <div className="px-4 pb-4">
          <div className="-mt-11 mb-3 flex p-1.5">{face(frame)}</div>
          <div
            className={background ? "rounded-xl p-3 backdrop-blur-md" : ""}
            style={
              background
                ? { backgroundColor: `color-mix(in srgb, ${ground?.color ?? "var(--surface-card)"} 72%, transparent)` }
                : undefined
            }
          >
            <p className="break-words font-semibold leading-tight">
              <CardName look={look} ground={ground?.color} name={name} size={20} />
            </p>
            {handle && <p className="mt-0.5 truncate text-xs text-fg-muted">@{handle}</p>}
            <CardStatus look={look} />
            {bio && <p className="mt-2 whitespace-pre-line break-words text-xs text-fg-soft">{bio}</p>}
            <CardLinks look={look} />
            {children}
          </div>
        </div>
      </div>
      <Effect address={look.pictures.effect} />
    </div>
  );
}
