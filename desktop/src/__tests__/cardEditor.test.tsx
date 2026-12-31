// Decorating a card by hand (runtime ADR-167): what changes, how it would
// look, and what is sent.

import { beforeEach, describe, expect, it, vi } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";

const state = vi.hoisted(() => ({ get: vi.fn(), set: vi.fn() }));
vi.mock("../hooks/useSettings", () => ({
  useSettings: () => ({ data: [{ key: "pekohub.base_url", value: "https://pekohub.example" }] }),
}));
vi.mock("../lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../lib/api")>()),
  myCardGet: (...args: unknown[]) => state.get(...args),
  myCardSet: (...args: unknown[]) => state.set(...args),
  hubCardPicture: async (_hub: string, address: string) => `data:image/webp;base64,${address.split("/").pop()}`,
}));

import CardEditor from "../components/cards/CardEditor";
import {
  NO_CHANGE,
  averageOf,
  changeOf,
  isChanged,
  lookOf,
  readyPictures,
  wholeLink,
  withPicture,
  withWords,
  CARD_PICTURES,
} from "../lib/cardDraft";
import type { CardLook } from "../types";

const at = (part: string) => `https://api.pekohub.example/v1/cards/pictures/${part}`;
const SAVED: CardLook = {
  nameColor: "#008880",
  nameFont: null,
  status: "Out for a walk",
  links: [],
  page: null,
  widget: null,
  pictures: { banner: at("banner"), frame: at("frame"), frameMoving: at("moving") },
  bases: {},
};

describe("a draft", () => {
  it("holds only what differs from the saved card", () => {
    let draft = withWords(SAVED, NO_CHANGE, { status: "Home", nameColor: "#008880" });
    expect(draft.words).toEqual({ status: "Home" });
    draft = withWords(SAVED, draft, { status: "Out for a walk" });
    expect(isChanged(draft)).toBe(false);
    expect(isChanged(withPicture(SAVED, NO_CHANGE, "effect", null))).toBe(false);
    draft = withPicture(SAVED, NO_CHANGE, "banner", null);
    expect(isChanged(draft)).toBe(true);
    expect(isChanged(withPicture(SAVED, draft, "banner", undefined))).toBe(false);
  });

  it("shows a frame moving on the card and still in a list, and takes both off", () => {
    const [kitten] = readyPictures("frame");
    const { pictures } = lookOf(SAVED, withPicture(SAVED, NO_CHANGE, "frame", kitten));
    expect(pictures.frame).toBe(kitten.still);
    expect(pictures.frameMoving).toBe(kitten.src);
    expect(pictures.banner).toBe(at("banner"));
    expect(lookOf(SAVED, withPicture(SAVED, NO_CHANGE, "frame", null)).pictures).toEqual({ banner: at("banner") });
  });

  it("sends words as PekoHub takes them and pictures as files", async () => {
    let draft = withWords(SAVED, NO_CHANGE, { links: ["example.com/me", " "], status: "  ", page: "x.example" });
    draft = withPicture(SAVED, draft, "banner", null);
    draft = withPicture(SAVED, draft, "nameplate", { src: "data:image/png;base64,aGk=" });
    expect(await changeOf(draft)).toEqual({
      fields: { links: ["https://example.com/me"], status: null, page: "https://x.example", banner: null },
      files: { nameplate: "aGk=" },
    });
    expect(wholeLink("javascript:alert(1)")).toBe("javascript:alert(1)");
  });

  it("knows the colour under the words, and that a clear picture has none", () => {
    const pixels = new Uint8ClampedArray(6 * 10 * 4);
    expect(averageOf("background", 6, 10, pixels)).toBeNull();
    // Red above, where the banner is, and blue under the words.
    for (let i = 0; i < 60; i++) pixels.set(i < 24 ? [255, 0, 0, 255] : [0, 0, 255, 255], i * 4);
    expect(averageOf("background", 6, 10, pixels)).toBe("#0000ff");
  });

  it("finds a file for every ready-made picture", () => {
    for (const part of CARD_PICTURES) {
      for (const { name, src, still } of readyPictures(part)) {
        expect(src, `${part}-${name}`).toBeTruthy();
        expect(!!still, `${part}-${name}`).toBe(part === "frame" || part === "effect");
      }
    }
  });
});

describe("the editor", () => {
  const onClose = vi.fn();
  const open = (of = {}) =>
    render(
      <QueryClientProvider client={new QueryClient()}>
        <CardEditor of={of} name="Mira" handle="mira" face={() => <i />} onClose={onClose} />
      </QueryClientProvider>,
    );
  beforeEach(() => {
    onClose.mockReset();
    state.get.mockReset().mockResolvedValue({ card: SAVED, held: false });
    state.set.mockReset().mockResolvedValue({ card: SAVED, held: false });
  });

  it("starts from the saved card, previews a change and saves only that", async () => {
    open({ peko: "p1" });
    const status = await screen.findByLabelText("Status");
    const save = screen.getByRole("button", { name: "Save" });
    expect(save).toBeDisabled();
    fireEvent.change(status, { target: { value: "Home" } });
    expect(screen.getByTestId("card-status")).toHaveTextContent("Home");
    const banner = within(screen.getByTestId("edit-banner"));
    fireEvent.click(banner.getByRole("button", { name: "None" }));
    expect(screen.queryByTestId("card-banner")).toBeNull();
    fireEvent.click(save);
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(state.get).toHaveBeenCalledWith({ peko: "p1" });
    expect(state.set).toHaveBeenCalledWith({ peko: "p1" }, { status: "Home", banner: null }, {});
  });

  it("gives the saved picture back after another was tried", async () => {
    open();
    const banner = within(await screen.findByTestId("edit-banner"));
    const current = await banner.findByRole("button", { name: "The one you have" });
    fireEvent.click(banner.getByRole("button", { name: "Night" }));
    expect(current).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(current);
    expect(current).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("stays open and says why when PekoHub refuses", async () => {
    state.set.mockRejectedValue(new Error("This picture flashes"));
    open();
    fireEvent.change(await screen.findByLabelText("Status"), { target: { value: "Home" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("This picture flashes");
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Status")).toHaveValue("Home");
  });

  it("says when the decorations are hidden, or the card could not be read", async () => {
    state.get.mockResolvedValue({ card: SAVED, held: true });
    const first = open();
    expect(await screen.findByText(/People reported this card/)).toBeInTheDocument();
    first.unmount();
    state.get.mockRejectedValue(new Error("Couldn't reach PekoHub"));
    open();
    expect(await screen.findByRole("alert")).toHaveTextContent("Couldn't reach PekoHub");
  });
});
