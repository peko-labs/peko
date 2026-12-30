// A group's icon is its members' faces, at most four.
import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen } from "@testing-library/react";

import type { ChannelPerson } from "../lib/api";

const state: { people?: ChannelPerson[] } = {};
vi.mock("../hooks/useChannels", () => ({ useChannelInfo: () => ({ data: { people: state.people } }) }));
vi.mock("../hooks/useChannelDirectory", () => ({
  useChannelDirectory: () => ({
    resolve: (address: string) => {
      const who = state.people?.find((p) => p.address === address);
      const name = who?.name ?? address;
      return {
        label: name,
        isYou: !!who?.you,
        peko: who?.kind === "principal" ? { name, avatar: null, initials: name[0].toUpperCase(), accent: "sky" } : null,
      };
    },
  }),
}));
vi.mock("../components/PersonFace", () => ({
  PersonFace: ({ name, isYou }: { name: string; isYou: boolean }) => (
    <span data-testid="person">{isYou ? "you" : name}</span>
  ),
}));

import GroupFace from "../components/GroupFace";
import { groupFaces } from "../lib/channelPeople";

const peko = (name: string): ChannelPerson => ({
  address: `principal:local:${name}`, aliases: [], kind: "principal", name, you: false, here: true,
});
const you: ChannelPerson = { address: "user:local:local", aliases: [], kind: "user", name: "Mira", you: true, here: true };
const rin: ChannelPerson = { address: "user:hub:rin", aliases: [], kind: "user", name: "Rin", you: false, here: false };
const names = (people: ChannelPerson[]) => groupFaces(people).map((p) => p.name);

describe("groupFaces", () => {
  it("puts others first and you only where a place is left", () => {
    expect(names([you])).toEqual(["Mira"]);
    expect(names([you, peko("aria"), rin])).toEqual(["aria", "Rin", "Mira"]);
    expect(names([you, peko("a"), peko("b"), peko("c"), peko("d")])).toEqual(["a", "b", "c", "d"]);
  });

  it("stays the same as more join a full icon", () => {
    const four = [you, peko("a"), rin, peko("b"), peko("c")];
    expect(names([...four, peko("d"), peko("e")])).toEqual(names(four));
  });

  it("is nobody while the members are not known", () => {
    expect(groupFaces(undefined)).toEqual([]);
  });
});

describe("GroupFace", () => {
  beforeEach(() => {
    state.people = undefined;
  });

  it("draws the members' faces", () => {
    state.people = [you, peko("aria"), rin];
    render(<GroupFace channelId="chan_x" name="launch plan" />);
    expect(screen.getAllByTestId("peko-avatar")).toHaveLength(1);
    expect(screen.getAllByTestId("person").map((e) => e.textContent)).toEqual(["Rin", "you"]);
    expect(screen.getByTestId("group-face")).not.toHaveTextContent("LP");
  });

  it("is the monogram while the members are not known", () => {
    render(<GroupFace channelId="chan_x" name="launch plan" />);
    expect(screen.getByTestId("group-face")).toHaveTextContent("LP");
  });
});
