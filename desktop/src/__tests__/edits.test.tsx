// A peko's edit changes the message it names, and is never one itself.
import { describe, it, expect, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import { foldEdits } from "../lib/edits";
import EditedMark from "../components/chat/EditedMark";
import type { ChannelEvent } from "../types";

vi.mock("../lib/api", () => ({}));

const post = (msg_id: string, author: string, second: number, text: string, to?: string): ChannelEvent => ({
  kind: "posted",
  channel: "group:team",
  author,
  parent: null,
  text,
  at: `2026-12-29T10:00:0${second}Z`,
  msg_id,
  ...(to && { notice: { code: "edit", args: { to } } }),
});
const REX = "principal:local:rex";

describe("edits", () => {
  it("gives a message its author's newest text, whatever the order", () => {
    const message = post("m1", REX, 0, "looking");
    const edits = [
      post("e1", REX, 1, "found it", "m1"),
      post("e2", REX, 2, "fixed it", "m1"),
      post("e3", "principal:local:mio", 3, "mine now", "m1"),
    ];
    for (const log of [[message, ...edits], [...edits].reverse().concat(message)]) {
      const shown = foldEdits(log);
      expect(shown).toHaveLength(1);
      expect(shown[0]).toMatchObject({ msg_id: "m1", text: "fixed it", edited_at: "2026-12-29T10:00:02Z" });
    }
  });

  it("shows no edit whose message isn't loaded, and keeps other events", () => {
    const joined: ChannelEvent = { kind: "member_joined", channel: "c", member: "user:local", at: "t" } as ChannelEvent;
    expect(foldEdits([joined, post("e1", REX, 1, "x", "m0")])).toEqual([joined]);
  });

  it("marks an edited message", () => {
    const { rerender } = render(<EditedMark />);
    expect(screen.queryByTestId("message-edited")).toBeNull();
    rerender(<EditedMark at="2026-12-29T10:00:02Z" />);
    expect(screen.getByTestId("message-edited")).toHaveTextContent("Edited");
  });
});
