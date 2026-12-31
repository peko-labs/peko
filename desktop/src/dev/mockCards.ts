/** Profile cards for the browser demo (hub ADR-025): Rin's, and one a peko drew for you. */
import type { CardLook } from "../types";
import background from "./cards/background.webp";
import banner from "./cards/banner.webp";
import frame from "./cards/frame.webp";
import nameplate from "./cards/nameplate.webp";

const FILES: Record<string, string> = { background, banner, frame, nameplate };
const at = (part: string) => `https://api.pekohub.ai/v1/cards/pictures/${part}`;

const RIN: CardLook = {
  nameColor: "#e8743b",
  nameFont: "baloo",
  status: "At the seaside until Sunday 🌊",
  links: ["https://example.com/rin/pots"],
  page: "https://pekohub.ai/p/pots-0123456789abcdef",
  widget: "https://wheel-0123456789abcdef.peko.page/",
  pictures: { banner: at("banner"), frame: at("frame"), nameplate: at("nameplate") },
  bases: { nameplate: "#ffe9dd" },
};
/** Peko Community's. */
export const communityLook: CardLook = {
  nameColor: "#ffd27a",
  nameFont: "baloo",
  status: "Show and tell on Fridays",
  links: ["https://example.com/peko/friday"],
  pictures: { banner: at("banner"), background: at("background"), frame: at("frame"), nameplate: at("nameplate") },
  bases: { background: "#1f1d52", nameplate: "#ffe9dd" },
};
const YOURS = {
  name_color: "#ffd27a",
  name_font: "orbitron",
  status: "Looking up",
  links: [],
  pictures: { banner: at("banner"), background: at("background"), frame: at("frame"), nameplate: at("nameplate") },
  bases: { background: "#1f1d52", nameplate: "#ffe9dd" },
};

export const mockCards = (args: { people?: string[]; pekos?: string[] }) => ({
  status: 200,
  body: JSON.stringify({
    people: args.people?.includes("rin-account") ? { "rin-account": RIN } : {},
    pekos: Object.fromEntries((args.pekos ?? []).filter((id) => id.startsWith("1111")).map((id) => [id, { ...RIN, status: null, links: [], pictures: { nameplate: at("nameplate") } }])),
  }),
});

let mine: CardLook = { ...RIN, status: null, links: [], page: null, widget: null, pictures: {}, bases: {} };

/** Your own card in the demo; an effect that stands still is refused, as the engine does. */
export function mockMyCard(change?: { fields?: Record<string, unknown>; files?: Record<string, string> }) {
  const { files = {}, fields = {} } = change ?? {};
  if (files.effect?.startsWith("iVBOR")) return { status: 400, body: JSON.stringify({ error: "`effect`: it has to move" }) };
  const { nameColor, nameFont, status, links, page, widget, ...pictures } = { ...mine, ...fields } as Record<string, unknown>;
  const kept = { ...mine.pictures };
  for (const [part, image] of [...Object.entries(pictures), ...Object.entries(files)]) {
    if (image === null) delete kept[part as keyof typeof kept];
    else if (typeof image === "string") kept[part as keyof typeof kept] = `data:image/webp;base64,${image}`;
  }
  mine = { ...mine, nameColor, nameFont, status, links, page, widget, pictures: kept } as CardLook;
  return { status: 200, body: JSON.stringify({ card: mine, held: false }) };
}

export async function mockCardPicture(address: string): Promise<string | null> {
  const file = FILES[address.split("/").pop() ?? ""];
  if (!file) return null;
  const bytes = new Uint8Array(await (await fetch(file)).arrayBuffer());
  return `data:image/webp;base64,${btoa(String.fromCharCode(...bytes))}`;
}

export const mockCardChange = {
  draft: "0b6c7a4e-0000-4000-8000-000000000000",
  whose: "owner",
  changed: ["nameColor", "nameFont", "status", "banner", "background", "frame", "nameplate"],
  before: null,
  after: YOURS,
};
