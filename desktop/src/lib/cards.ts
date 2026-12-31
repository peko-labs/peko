/**
 * How profile cards are drawn here (runtime ADR-167): which of them this
 * window shows with their decorations, and the colours that keep the words
 * on them readable. The choices are this window's own and reach nobody.
 */
import { useSyncExternalStore } from "react";

import type { CardLook } from "../types";

/** What every query about a card starts with, to ask again after one changed. */
export const CARDS_KEY = ["hub-card"];

const BASIC_KEY = "peko.cards.basic";
const PLAIN_KEY = "peko.cards.plain";

/** Whose card: a person by account ID, a peko by Hub ID. */
export type CardKind = "people" | "pekos";
/** A community's comes with the community (hub ADR-025 D10), by its ID there. */
export type LookKind = CardKind | "communities";

export interface CardChoices {
  /** *Show basic cards only*: nobody's decorations are drawn or downloaded. */
  basic: boolean;
  /** Those shown plain, as `people:<id>`, `pekos:<id>` and `communities:<id>`. */
  plain: readonly string[];
}

function read(): CardChoices {
  try {
    const raw = JSON.parse(localStorage.getItem(PLAIN_KEY) ?? "[]") as unknown;
    return {
      basic: localStorage.getItem(BASIC_KEY) === "on",
      plain: Array.isArray(raw) ? raw.filter((id): id is string => typeof id === "string") : [],
    };
  } catch {
    // Private mode, or something else wrote there: start from nothing.
    return { basic: false, plain: [] };
  }
}

let choices = read();
const listeners = new Set<() => void>();

function keep(next: CardChoices) {
  choices = next;
  try {
    localStorage.setItem(BASIC_KEY, next.basic ? "on" : "off");
    localStorage.setItem(PLAIN_KEY, JSON.stringify(next.plain));
  } catch {
    // Not kept: the choice lasts until the app closes.
  }
  for (const listener of listeners) listener();
}

export function useCardChoices(): CardChoices {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => choices,
  );
}

export function setBasicCards(basic: boolean) {
  keep({ ...choices, basic });
}

export function setPlainCard(kind: LookKind, id: string, plain: boolean) {
  const key = `${kind}:${id}`;
  const others = choices.plain.filter((other) => other !== key);
  keep({ ...choices, plain: plain ? [...others, key] : others });
}

/** For tests: forget everything, and read what the test put in storage. */
export function resetCardChoices() {
  choices = read();
  for (const listener of listeners) listener();
}

/** The card without its decorations: its words stay. */
export function plainLook(look: CardLook): CardLook {
  return { ...look, nameColor: null, nameFont: null, page: null, widget: null, pictures: {}, bases: {} };
}

/** It has something that *Show plain profile* would take away. */
export function isDecorated(look: CardLook): boolean {
  return !!look.nameColor || !!look.nameFont || !!look.page || !!look.widget || Object.keys(look.pictures).length > 0;
}

/** The lettering a name may have (`src/styles/card-fonts.css`), and its size beside the app's own. */
const FONTS = new Map<string, { family: string; scale: number; weight?: number }>(Object.entries({
  baloo: { family: "Baloo 2", scale: 1.08 },
  caveat: { family: "Caveat", scale: 1.25 },
  cinzel: { family: "Cinzel", scale: 0.95 },
  comfortaa: { family: "Comfortaa", scale: 0.95 },
  fredoka: { family: "Fredoka", scale: 1.05 },
  lobster: { family: "Lobster", scale: 1.1, weight: 400 },
  marker: { family: "Permanent Marker", scale: 1, weight: 400 },
  mono: { family: "JetBrains Mono Variable", scale: 0.92 },
  orbitron: { family: "Orbitron", scale: 0.88 },
  pacifico: { family: "Pacifico", scale: 1, weight: 400 },
  pixel: { family: "Pixelify Sans", scale: 1.05 },
  playfair: { family: "Playfair Display", scale: 1.05 },
}));

export const NAME_FONTS: readonly string[] = [...FONTS.keys()];

/** A font this version does not have is drawn as usual. */
export function nameFont(name: string | null): { family: string; scale: number; weight?: number } | null {
  return (name && FONTS.get(name)) || null;
}

type Rgb = [number, number, number];

const HEX = /^#[0-9a-f]{6}$/i;
const rgb = (hex: string): Rgb => [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16)) as Rgb;
const hex = (color: Rgb) => `#${color.map((c) => Math.round(c).toString(16).padStart(2, "0")).join("")}`;
const mix = (color: Rgb, into: Rgb, part: number) => color.map((c, i) => c + (into[i] - c) * part) as Rgb;

function luminance(color: Rgb): number {
  const [r, g, b] = color.map((c) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: Rgb, b: Rgb): number {
  const [dark, light] = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (light + 0.05) / (dark + 0.05);
}

const WHITE: Rgb = [255, 255, 255];
const BLACK: Rgb = [0, 0, 0];
/** What words need against what is behind them (WCAG AA). */
const READABLE = 4.5;

/** `color` moved towards white or black until it reads on `behind`. */
function until(color: Rgb, behind: Rgb, into: Rgb): Rgb {
  for (let part = 0; part < 1; part += 0.05) {
    const tried = mix(color, into, part);
    if (contrast(tried, behind) >= READABLE) return tried;
  }
  return into;
}

/** A name's colour, as near to the chosen one as can be read on `ground`; `null` without one. */
export function readable(color: string | null, ground: string): string | null {
  if (!color || !HEX.test(color) || !HEX.test(ground)) return null;
  const behind = rgb(ground);
  const away = contrast(WHITE, behind) >= contrast(BLACK, behind) ? WHITE : BLACK;
  return hex(until(rgb(color), behind, away));
}

/** The app's quietest words, which the ground under them must still carry, by theme. */
const QUIET = { light: rgb("#5f5f5f"), dark: rgb("#a3a3a3") };

/**
 * The theme for words on a picture whose average colour there is `base`,
 * and that colour, moved as little as the words need.
 */
export function groundOf(base: string | undefined): { theme: "light" | "dark"; color: string } | null {
  if (!base || !HEX.test(base)) return null;
  const color = rgb(base);
  const theme = contrast(color, BLACK) >= contrast(color, WHITE) ? "light" : "dark";
  return { theme, color: hex(until(color, QUIET[theme], theme === "light" ? WHITE : BLACK)) };
}

/** A card's link that may be opened: the web only. */
export function cardLink(link: string): { url: string; shown: string } | null {
  try {
    const url = new URL(link);
    if (url.protocol !== "https:" || url.username || url.password) return null;
    // The host as the browser reads it, so letters that look alike show.
    return { url: url.href, shown: `${url.host}${url.pathname === "/" ? "" : url.pathname}${url.search}` };
  } catch {
    return null;
  }
}
