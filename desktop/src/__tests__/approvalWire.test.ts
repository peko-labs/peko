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
});
