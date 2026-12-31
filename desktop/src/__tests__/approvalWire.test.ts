// What the engine sends for a waiting request reaches the page whole.

import { describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invokeMock(...args) }));

import { principalApprovals } from "../lib/api";

describe("principalApprovals", () => {
  it("keeps the parts of an introduction (runtime ADR-165 D6)", async () => {
    const introduction = {
      with: "user:hub:lena",
      name: "Lena",
      meet: "group",
      group: "Lessons",
      text: "Kai says yes.",
    };
    invokeMock.mockResolvedValue([
      {
        id: "apr_intro0123456789",
        actor: "user:local:me",
        trust: "trusted",
        summary: "…",
        reason: "",
        created_at: "2026-12-30T10:00:00Z",
        expires_at: "2026-12-31T10:00:00Z",
        kind: "introduction",
        introduction,
      },
    ]);
    const [request] = await principalApprovals("alice");
    expect(request.introduction).toEqual(introduction);
  });

  it("keeps the parts of a post to publish (runtime ADR-165 D6)", async () => {
    const publication = {
      change: "publish",
      author: "@kai",
      title: "Piano lessons",
      body: "x",
      details: [{ name: "price", value: "≥ 30 USD" }],
    };
    invokeMock.mockResolvedValue([{ id: "apr_post0123456789ab", kind: "publication", publication }]);
    const [request] = await principalApprovals("alice");
    expect(request.publication).toEqual(publication);
  });

  it("keeps a profile card as it is and as it would be (runtime ADR-167)", async () => {
    const after = { name_color: "#ffd27a", name_font: null, status: "Hi", links: [], pictures: { banner: "https://x/1" } };
    const card = { draft: "d", whose: "owner", changed: ["banner"], before: null, after };
    invokeMock.mockResolvedValue([{ id: "apr_card0123456789ab", kind: "card", card }]);
    const [request] = await principalApprovals("alice");
    expect(request.card).toEqual({
      whose: "owner",
      changed: ["banner"],
      before: null,
      after: { nameColor: "#ffd27a", nameFont: null, status: "Hi", links: [], pictures: { banner: "https://x/1" }, bases: {} },
    });
  });
});
