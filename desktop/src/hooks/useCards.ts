import { useSyncExternalStore } from "react";
import { useQuery } from "@tanstack/react-query";

import { configuredHubUrl, hubCardPicture, hubCards } from "../lib/api";
import { CARDS_KEY, plainLook, useCardChoices, type CardKind, type LookKind } from "../lib/cards";
import type { CardLook } from "../types";
import { usePekohubBundle } from "./useRuntimes";
import { useSettings } from "./useSettings";

type Waiting = {
  kind: CardKind;
  id: string;
  done: (look: CardLook | null) => void;
  failed: (error: unknown) => void;
};

/** What PekoHub answers in one ask, of people and of pekos. */
const PER_ASK = 200;
const waiting = new Map<string, Waiting[]>();

/** One card, asked together with the others wanted at the same moment: a list of chats is one ask. */
function cardOf(hub: string, kind: CardKind, id: string): Promise<CardLook | null> {
  return new Promise((done, failed) => {
    const all = waiting.get(hub);
    if (all) {
      all.push({ kind, id, done, failed });
      return;
    }
    waiting.set(hub, [{ kind, id, done, failed }]);
    setTimeout(() => void ask(hub), 20);
  });
}

async function ask(hub: string) {
  const all = waiting.get(hub) ?? [];
  waiting.delete(hub);
  for (let at = 0; at < all.length; at += PER_ASK) {
    const some = all.slice(at, at + PER_ASK);
    const ids = (kind: CardKind) => [...new Set(some.filter((w) => w.kind === kind).map((w) => w.id))];
    try {
      const cards = await hubCards(hub, ids("people"), ids("pekos"));
      for (const w of some) w.done(cards[w.kind][w.id] ?? null);
    } catch (error) {
      for (const w of some) w.failed(error);
    }
  }
}

/** `full` as this window shows it: without decorations when you asked for basic cards, or for this one plain. */
export function useLook(kind: LookKind, id: string | null | undefined, full: CardLook | null | undefined) {
  const { basic, plain } = useCardChoices();
  const isPlain = !!id && plain.includes(`${kind}:${id}`);
  return { full: full ?? null, look: full ? (basic || isPlain ? plainLook(full) : full) : null, basic, plain: isPlain };
}

/**
 * How a person (by account ID) or a peko (by Hub ID) chose to look, as this
 * window shows it: without decorations when you asked for basic cards, or
 * for this one plain. `null` without a card, or not signed in.
 */
export function useCard(kind: CardKind, id: string | null | undefined) {
  const { data: settings } = useSettings();
  const hub = configuredHubUrl(settings);
  const { data: bundle } = usePekohubBundle();
  const { data } = useQuery({
    queryKey: [...CARDS_KEY, hub, kind, id],
    queryFn: () => cardOf(hub, kind, id as string),
    enabled: !!id && !!bundle,
    staleTime: 5 * 60_000,
    retry: false,
  });
  return useLook(kind, id, data);
}

/**
 * A card's picture, from PekoHub as a `data:` URL. It never changes under its
 * address, so it is kept for the session. One of the app's own, or picked and
 * not saved yet (`lib/cardDraft.ts`), is there already.
 */
export function useCardPicture(address: string | undefined): string | null {
  const { data: settings } = useSettings();
  const hub = configuredHubUrl(settings);
  const onHub = !!address && /^https?:/.test(address);
  const { data } = useQuery({
    queryKey: ["card-picture", address],
    queryFn: () => hubCardPicture(hub, address as string),
    enabled: onHub,
    staleTime: Infinity,
    gcTime: 30 * 60_000,
    retry: false,
  });
  if (address && !onHub) return address;
  return data ?? null;
}

const LESS = "(prefers-reduced-motion: reduce)";

/** The person asked their computer for less motion. */
export function useLessMotion(): boolean {
  return useSyncExternalStore(
    (changed) => {
      const query = window.matchMedia?.(LESS);
      query?.addEventListener?.("change", changed);
      return () => query?.removeEventListener?.("change", changed);
    },
    () => window.matchMedia?.(LESS)?.matches ?? false,
  );
}
