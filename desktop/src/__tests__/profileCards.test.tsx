// Profile cards (runtime ADR-167): drawn with their owner's decorations,
// left plain when you ask for it, reported, and seen before you allow one.

import React from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";

const state = vi.hoisted(() => ({
  hubCards: vi.fn(),
  hubCardPicture: vi.fn(),
  hubReportProfile: vi.fn(),
  hubReportPicture: vi.fn(),
  openUrl: vi.fn(),
  openCardWidget: vi.fn(),
  closeCardWidget: vi.fn(),
  onCardWidgetStopped: vi.fn(),
}));
vi.mock("@tanstack/react-router", () => ({ useNavigate: () => vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: (url: string) => state.openUrl(url) }));
vi.mock("../hooks/useRuntimes", () => ({
  usePekohubBundle: () => ({ data: { access_token: "t" }, isPending: false }),
}));
vi.mock("../hooks/useSettings", () => ({
  useSettings: () => ({ data: [{ key: "pekohub.base_url", value: "https://pekohub.example" }] }),
}));
vi.mock("../hooks/useCommunity", () => ({
  useJoinedCommunities: () => ({ data: [{ id: "c1", slug: "ramen", name: "Ramen club", picture: null, description: "Broth, mostly" }] }),
}));
vi.mock("../hooks/useYourProfile", () => ({
  useYourProfile: () => ({
    profile: { onHub: true, hub: "", name: "Mira", handle: "mira", avatar: "garden:moss", picture: null, bio: "Hello", signInPicture: false, avatarChosen: true },
  }),
  useSaveYourProfile: () => vi.fn(),
}));
vi.mock("../lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../lib/api")>()),
  hubPeople: async (_hub: string, ids: string[]) =>
    ids.map((id) => ({ id, handle: "ada", displayName: "Ada", preset: "garden:fern", picture: null, bio: null })),
  hubPerson: async () => null,
  hubCards: (...args: unknown[]) => state.hubCards(...args),
  hubCardPicture: (...args: unknown[]) => state.hubCardPicture(...args),
  hubReportProfile: (...args: unknown[]) => state.hubReportProfile(...args),
  hubReportPicture: (...args: unknown[]) => state.hubReportPicture(...args),
  openCardWidget: (...args: unknown[]) => state.openCardWidget(...args),
  closeCardWidget: async () => state.closeCardWidget(),
  onCardWidgetStopped: async (stopped: () => void) => {
    state.onCardWidgetStopped(stopped);
    return () => {};
  },
}));

import CardApproval from "../components/chat/CardApproval";
import CommunityHeader from "../components/cards/CommunityCard";
import { PersonProfileModal } from "../components/PersonFace";
import { useCard } from "../hooks/useCards";
import { cardLink, groundOf, nameFont, readable, resetCardChoices, setBasicCards } from "../lib/cards";
import type { CardLook } from "../types";

const ADA = "0b6c7a4e-0000-4000-8000-000000000000";
const BO = "0b6c7a4e-0000-4000-8000-000000000001";
const at = (part: string) => `https://api.pekohub.example/v1/cards/pictures/${part}`;
const LOOK: CardLook = {
  nameColor: "#ff0000",
  nameFont: "lobster",
  status: "Out for a walk",
  links: ["https://example.com/ada", "javascript:alert(1)"],
  pictures: { banner: at("banner"), frame: at("frame"), frameMoving: at("moving"), effect: at("effect"), nameplate: at("plate") },
  bases: { nameplate: "#101030" },
};

const wrap = (node: React.ReactNode) =>
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>{node}</QueryClientProvider>,
  );
const openCard = () => wrap(<PersonProfileModal address={ADA} name="Ada" inChat onClose={() => {}} />);

beforeEach(() => {
  localStorage.clear();
  resetCardChoices();
  for (const mock of Object.values(state)) mock.mockReset();
  state.hubCards.mockImplementation(async (_hub: string, people: string[]) => ({
    people: Object.fromEntries(people.filter((id) => id === ADA).map((id) => [id, LOOK])),
    pekos: {},
  }));
  state.hubCardPicture.mockImplementation(async (_hub: string, address: string) => `data:image/webp;base64,${address.split("/").pop()}`);
  state.hubReportProfile.mockResolvedValue(undefined);
});

describe("colours", () => {
  const light = (hex: string) => parseInt(hex.slice(1, 3), 16) + parseInt(hex.slice(3, 5), 16) + parseInt(hex.slice(5, 7), 16);

  it("keep a name readable, as near to its own colour as that allows", () => {
    expect(readable("#0a0a0a", "#ffffff")).toBe("#0a0a0a");
    expect(light(readable("#101010", "#1d1e22")!)).toBeGreaterThan(300);
    expect(light(readable("#fffff0", "#ffffff")!)).toBeLessThan(400);
    expect(readable("red", "#ffffff")).toBeNull();
    expect(readable(null, "#ffffff")).toBeNull();
  });

  it("give words on a picture the theme they read in", () => {
    expect(groundOf("#101030")).toEqual({ theme: "dark", color: "#101030" });
    expect(groundOf("#ffe9dd")?.theme).toBe("light");
    // Neither theme's quiet words read on the middle: it is moved.
    expect(groundOf("#808080")?.color).not.toBe("#808080");
    expect(groundOf(undefined)).toBeNull();
  });
});

describe("a card's parts", () => {
  it("opens only web links, by the host as it is", () => {
    expect(cardLink("https://example.com/a?b=1")).toEqual({ url: "https://example.com/a?b=1", shown: "example.com/a?b=1" });
    for (const bad of ["http://example.com", "javascript:alert(1)", "https://pekohub.ai@evil.example", "no"]) {
      expect(cardLink(bad)).toBeNull();
    }
  });

  it("draws a font it does not have as usual", () => {
    expect(nameFont("lobster")?.family).toBe("Lobster");
    expect(nameFont("constructor")).toBeNull();
    expect(nameFont(null)).toBeNull();
  });
});

describe("someone's profile card", () => {
  it("shows their decorations and words", async () => {
    openCard();
    await screen.findByTestId("card-banner");
    expect(await screen.findByTestId("card-frame")).toHaveAttribute("src", expect.stringContaining("moving"));
    expect(screen.getByTestId("card-effect")).toBeInTheDocument();
    expect(screen.getByTestId("card-status")).toHaveTextContent("Out for a walk");
    expect(screen.getByTestId("card-name").style.fontFamily).toContain("Lobster");
    const links = screen.getByTestId("card-links").querySelectorAll("button");
    expect(links).toHaveLength(1);
    fireEvent.click(links[0]);
    expect(state.openUrl).toHaveBeenCalledWith("https://example.com/ada");
  });

  it("stays still for someone who asked for less motion", async () => {
    const was = window.matchMedia;
    window.matchMedia = ((query: string) => ({ matches: query.includes("reduce"), addEventListener() {}, removeEventListener() {} })) as never;
    try {
      openCard();
      expect(await screen.findByTestId("card-frame")).toHaveAttribute("src", expect.stringContaining("frame"));
      expect(screen.queryByTestId("card-effect")).toBeNull();
      expect(state.hubCardPicture.mock.calls.map((call) => call[1])).not.toContain(at("effect"));
    } finally {
      window.matchMedia = was;
    }
  });

  it("downloads no decoration while only basic cards are shown", async () => {
    setBasicCards(true);
    openCard();
    expect(await screen.findByTestId("card-status")).toHaveTextContent("Out for a walk");
    expect(screen.getByTestId("card-name").style.color).toBe("");
    expect(screen.queryByTestId("card-banner")).toBeNull();
    expect(screen.queryByTestId("card-plain")).toBeNull();
    expect(state.hubCardPicture).not.toHaveBeenCalled();
    expect(localStorage.getItem("peko.cards.basic")).toBe("on");
  });

  it("can be shown plain, and full again", async () => {
    openCard();
    await screen.findByTestId("card-banner");
    fireEvent.click(screen.getByTestId("card-plain"));
    expect(screen.queryByTestId("card-banner")).toBeNull();
    fireEvent.click(screen.getByTestId("card-plain"));
    expect(await screen.findByTestId("card-banner")).toBeInTheDocument();
  });

  it("opens a page in the browser and a widget beside the app, which closes with the card", async () => {
    const page = "https://pekohub.example/p/sky-0123456789abcdef";
    const widget = "https://game-0123456789abcdef.peko.page/";
    state.hubCards.mockResolvedValue({ people: { [ADA]: { ...LOOK, page, widget } }, pekos: {} });
    state.openCardWidget.mockResolvedValue(undefined);
    const card = openCard();
    fireEvent.click(await screen.findByRole("button", { name: "Open page" }));
    expect(state.openUrl).toHaveBeenCalledWith(page);
    // Nothing of it runs before it is pressed.
    expect(state.openCardWidget).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Open widget" }));
    expect(state.openCardWidget).toHaveBeenCalledWith(widget, "Ada's widget");
    act(() => state.onCardWidgetStopped.mock.calls[0][0]());
    expect(screen.getByRole("status")).toHaveTextContent("stopped answering");
    card.unmount();
    expect(state.closeCardWidget).toHaveBeenCalled();
  });

  it("has neither page nor widget while only basic cards are shown", async () => {
    setBasicCards(true);
    state.hubCards.mockResolvedValue({
      people: { [ADA]: { ...LOOK, page: "https://pekohub.example/p/a", widget: "https://a.peko.page/" } },
      pekos: {},
    });
    openCard();
    expect(await screen.findByTestId("card-status")).toBeInTheDocument();
    expect(screen.queryByTestId("card-page")).not.toBeInTheDocument();
    expect(screen.queryByTestId("card-widget")).not.toBeInTheDocument();
  });

  it("is reported by its parts, and shown plain from then on", async () => {
    openCard();
    await screen.findByTestId("card-banner");
    fireEvent.click(screen.getByTestId("report-profile"));
    const send = screen.getByRole("button", { name: "Send report" });
    expect(send).toBeDisabled();
    fireEvent.click(screen.getByLabelText("Decorations"));
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "harmful" } });
    fireEvent.click(send);
    await screen.findByTestId("report-profile-sent");
    expect(state.hubReportProfile).toHaveBeenCalledWith("https://pekohub.example", "@ada", ["decorations"], "harmful");
    expect(screen.queryByTestId("card-banner")).toBeNull();
  });

  it("says why a report failed", async () => {
    state.hubReportProfile.mockRejectedValue(new Error("Too many reports"));
    openCard();
    fireEvent.click(await screen.findByTestId("report-profile"));
    fireEvent.click(screen.getByLabelText("Name"));
    fireEvent.click(screen.getByRole("button", { name: "Send report" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Too many reports");
  });
});

it("asks for a list's cards at once", async () => {
  function Row({ id }: { id: string }) {
    return <p>{useCard("people", id).look?.status ?? "none"}</p>;
  }
  wrap([ADA, BO, ADA].map((id, i) => <Row key={i} id={id} />));
  await waitFor(() => expect(screen.getAllByText("Out for a walk")).toHaveLength(2));
  expect(state.hubCards.mock.calls).toEqual([["https://pekohub.example", [ADA, BO], []]]);
});

describe("a card a peko drew", () => {
  it("is shown whole before a yes, also where only basic cards are", async () => {
    setBasicCards(true);
    const decide = vi.fn();
    wrap(
      <CardApproval
        peko="aria"
        busy={false}
        onDecide={decide}
        change={{ whose: "owner", changed: ["frame", "frameMoving", "nameColor"], before: null, after: LOOK }}
      />,
    );
    expect(await screen.findByTestId("card-banner")).toBeInTheDocument();
    expect(screen.getByText(/New: frame, name color\./)).toBeInTheDocument();
    expect(screen.getByTestId("card-approval-row")).toHaveTextContent("Mira");
    fireEvent.click(screen.getByRole("button", { name: "Use this card" }));
    expect(decide).toHaveBeenCalledWith(true);
  });

  it("names the community whose card it is", async () => {
    wrap(
      <CardApproval
        peko="aria"
        busy={false}
        onDecide={vi.fn()}
        change={{
          whose: "community",
          community: { id: "c1", slug: "ramen", name: "Ramen club" },
          changed: ["banner"],
          before: null,
          after: LOOK,
        }}
      />,
    );
    expect(await screen.findByTestId("card-banner")).toBeInTheDocument();
    expect(screen.getByText(/wants to change the card of Ramen club/)).toBeInTheDocument();
    expect(screen.getByText("Broth, mostly")).toBeInTheDocument();
    expect(screen.queryByText("@mira")).toBeNull();
  });
});

describe("a community's card", () => {
  const show = (isOwner: boolean) =>
    wrap(
      <CommunityHeader
        community={{ id: "c1", slug: "ramen", name: "Ramen club", card: LOOK }}
        hub="https://pekohub.example"
        signedIn
        isOwner={isOwner}
        facts={<span>Public</span>}
      />,
    );
  const press = () => fireEvent.click(screen.getByRole("button", { name: /Ramen club/ }));

  it("stands still above the channels, opens whole, and can be plain or reported", async () => {
    show(false);
    expect((await screen.findByTestId("card-frame")).getAttribute("src")).toContain("frame");
    expect(screen.queryByTestId("card-banner")).toBeNull();
    press();
    expect(await screen.findByTestId("card-banner")).toBeInTheDocument();
    fireEvent.click(screen.getByTestId("report-profile"));
    fireEvent.click(screen.getByRole("checkbox", { name: "Decorations" }));
    fireEvent.click(screen.getByRole("button", { name: /Send/ }));
    await waitFor(() => expect(state.hubReportProfile).toHaveBeenCalled());
    expect(state.hubReportProfile.mock.calls[0][1]).toBe("community:ramen");
    await waitFor(() => expect(screen.queryByTestId("card-banner")).toBeNull());
    expect(screen.queryByTestId("card-frame")).toBeNull();
  });

  it("is not reported by its owner", () => {
    show(true);
    press();
    expect(screen.queryByTestId("report-profile")).toBeNull();
  });
});
