/** A card while its owner edits it by hand (runtime ADR-167): what they changed, and how it would look. */
import type { CardLook } from "../types";

/** What on a card is a picture. A frame that moves is one picture here; the engine makes the one that stands still. */
export const CARD_PICTURES = ["banner", "background", "frame", "effect", "nameplate"] as const;
export type CardPicture = (typeof CARD_PICTURES)[number];

/** The size each is drawn at, for those a picture fills. The engine fits a frame and an effect whole. */
export const CARD_CROPS: Partial<Record<CardPicture, { width: number; height: number }>> = {
  banner: { width: 1200, height: 480 },
  background: { width: 720, height: 960 },
  nameplate: { width: 600, height: 112 },
};

/** The most characters of a status, and the most links (PekoHub's limits). */
export const STATUS_MAX = 60;
export const LINKS_MAX = 3;

/** The ready-made pictures, by part, in the order they are offered. */
const READY = {
  banner: ["seaside", "forest", "night"],
  background: ["stars"],
  frame: ["kitten", "sakura", "sprout", "wreath", "orbit", "neon"],
  effect: ["petals", "confetti", "fireflies", "meteors"],
  nameplate: ["kitten", "sakura", "leaves", "sea", "orbit", "neon"],
} as const satisfies Record<CardPicture, readonly string[]>;
export type ReadyName = (typeof READY)[CardPicture][number];

const files = import.meta.glob<string>("../components/cards/starter/*.webp", { eager: true, import: "default" });
const file = (name: string): string | undefined => files[`../components/cards/starter/${name}.webp`];

/** A picture put on the card and not saved yet. */
export interface PickedPicture {
  /** Its address in the app: a file of the app's own, or a `data:` URL. */
  src: string;
  /** The same standing still, of a ready-made one that moves. */
  still?: string;
  /** The average colour under the words on it, `#rrggbb`. */
  base?: string | null;
  /** Which of the ready-made ones it is. */
  name?: ReadyName;
}

export function readyPictures(part: CardPicture): (PickedPicture & { name: ReadyName })[] {
  return READY[part].map((name) => ({
    name,
    src: file(`${part}-${name}`) ?? "",
    still: file(`${part}-${name}-still`),
  }));
}

export type CardWords = Pick<CardLook, "nameColor" | "nameFont" | "status" | "links" | "page" | "widget">;

/** Only what changed. A picture that is `null` is taken off. */
export interface CardDraft {
  words: Partial<CardWords>;
  pictures: Partial<Record<CardPicture, PickedPicture | null>>;
}

export const NO_CHANGE: CardDraft = { words: {}, pictures: {} };

const EMPTY: CardLook = {
  nameColor: null,
  nameFont: null,
  status: null,
  links: [],
  page: null,
  widget: null,
  pictures: {},
  bases: {},
};

const same = (a: unknown, b: unknown) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null);

/** `draft` with other words; one that is as saved is no change. */
export function withWords(saved: CardLook | null, draft: CardDraft, words: Partial<CardWords>): CardDraft {
  const all = { ...draft.words, ...words };
  for (const key of Object.keys(all) as (keyof CardWords)[]) {
    if (same(all[key], (saved ?? EMPTY)[key])) delete all[key];
  }
  return { ...draft, words: all };
}

/** `draft` with another picture for `part`: `null` for none, `undefined` for the saved one. */
export function withPicture(
  saved: CardLook | null,
  draft: CardDraft,
  part: CardPicture,
  picture: PickedPicture | null | undefined,
): CardDraft {
  const pictures = { ...draft.pictures, [part]: picture };
  if (picture === undefined || (picture === null && !saved?.pictures[part])) delete pictures[part];
  return { ...draft, pictures };
}

export const isChanged = ({ words, pictures }: CardDraft) =>
  Object.keys(words).length > 0 || Object.keys(pictures).length > 0;

/** The card as it would be. */
export function lookOf(saved: CardLook | null, draft: CardDraft): CardLook {
  const look: CardLook = { ...EMPTY, ...saved, ...draft.words };
  look.pictures = { ...look.pictures };
  look.bases = { ...look.bases };
  for (const part of CARD_PICTURES) {
    const picture = draft.pictures[part];
    if (picture === undefined) continue;
    delete look.pictures[part];
    delete look.bases[part];
    if (part === "frame") delete look.pictures.frameMoving;
    if (!picture) continue;
    look.pictures[part] = (part === "frame" && picture.still) || picture.src;
    if (part === "frame") look.pictures.frameMoving = picture.src;
    if (picture.base) look.bases[part] = picture.base;
  }
  return look;
}

/** A link as it was typed, made whole: `example.com` is `https://example.com`. */
export function wholeLink(typed: string): string {
  const link = typed.trim();
  return !link || /^[a-z][a-z0-9+.-]*:/i.test(link) ? link : `https://${link}`;
}

/** The change as PekoHub names it, and the files of its pictures in base64. */
export async function changeOf(draft: CardDraft): Promise<{
  fields: Record<string, unknown>;
  files: Partial<Record<CardPicture, string>>;
}> {
  const fields: Record<string, unknown> = { ...draft.words };
  if (draft.words.links) fields.links = draft.words.links.map(wholeLink).filter(Boolean);
  for (const key of ["status", "page", "widget"] as const) {
    const typed = draft.words[key];
    if (typed !== undefined) fields[key] = (key === "status" ? typed?.trim() : wholeLink(typed ?? "")) || null;
  }
  const files: Partial<Record<CardPicture, string>> = {};
  for (const part of CARD_PICTURES) {
    const picture = draft.pictures[part];
    if (picture === null) fields[part] = null;
    else if (picture) files[part] = await base64Of(picture.src);
  }
  return { fields, files };
}

/** `file` as a `data:` URL. The webview shows no `blob:` images. */
export function dataUrlOf(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error ?? new Error("unreadable"));
    reader.readAsDataURL(blob);
  });
}

/** The bytes at `src` in base64. The policy allows no `fetch` of a `data:` URL, and needs none. */
async function base64Of(src: string): Promise<string> {
  const url = src.startsWith("data:") ? src : await dataUrlOf(await (await fetch(src)).blob());
  return url.slice(url.indexOf(",") + 1);
}

/** The average of `pixels` where words lie, as PekoHub works it out; `null` where they are mostly clear. */
export function averageOf(part: CardPicture, width: number, height: number, pixels: Uint8ClampedArray): string | null {
  // The name is at the left of a plate; the words of a card are under its banner.
  const right = part === "nameplate" ? (width * 2) / 3 : width;
  const top = part === "background" ? Math.ceil(height * 0.4) : 0;
  const sum = [0, 0, 0];
  let alpha = 0;
  let count = 0;
  for (let y = top; y < height; y++) {
    for (let x = 0; x < right; x++) {
      const at = (y * width + x) * 4;
      for (let c = 0; c < 3; c++) sum[c] += pixels[at + c] * pixels[at + 3];
      alpha += pixels[at + 3];
      count++;
    }
  }
  if (alpha < count * 128) return null;
  return `#${sum.map((all) => Math.round(all / alpha).toString(16).padStart(2, "0")).join("")}`;
}

/** `picture` with the colour under the words on it, for the parts that lie under words. */
export async function withBase(part: CardPicture, picture: PickedPicture): Promise<PickedPicture> {
  const crop = part === "background" || part === "nameplate" ? CARD_CROPS[part] : undefined;
  if (!crop) return picture;
  const image = new Image();
  image.src = picture.src;
  await image.decode();
  const canvas = document.createElement("canvas");
  canvas.width = crop.width / 6;
  canvas.height = Math.round(crop.height / 6);
  const ctx = canvas.getContext("2d");
  if (!ctx) return picture;
  ctx.drawImage(image, 0, 0, canvas.width, canvas.height);
  const { data } = ctx.getImageData(0, 0, canvas.width, canvas.height);
  return { ...picture, base: averageOf(part, canvas.width, canvas.height, data) };
}
