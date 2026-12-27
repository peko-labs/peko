import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const links = vi.hoisted(() => ({ live: null as ((e: { payload: string }) => void) | null }));
vi.mock("@tauri-apps/api/event", () => ({
  emit: vi.fn(),
  listen: async (_: string, on: (e: { payload: string }) => void) => {
    links.live = on;
    return () => undefined;
  },
}));
vi.mock("@tauri-apps/plugin-deep-link", () => ({ getCurrent: async () => [] }));
vi.mock("../components/peko/BetaCode", () => ({
  default: ({ onReady, onDone }: { onReady: () => void; onDone: () => void }) => (
    <>
      <button data-testid="ready" onClick={onReady} />
      <button data-testid="done" onClick={onDone} />
    </>
  ),
}));

import BetaCodeModal from "../components/modals/BetaCodeModal";
import { installDeepLinkHandler } from "../lib/deepLink";

beforeEach(() => localStorage.clear());

describe("BetaCodeModal", () => {
  it("shows only once an invite link is opened, and until the person is done", async () => {
    await installDeepLinkHandler();
    render(<BetaCodeModal />);
    expect(screen.queryByRole("dialog")).toBeNull();
    act(() => links.live?.({ payload: "peko://beta" }));
    expect(screen.getByRole("dialog", { name: "Beta code" })).toBeInTheDocument();
    // Ready: the dialog still says so.
    fireEvent.click(screen.getByTestId("ready"));
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    fireEvent.click(screen.getByTestId("done"));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});
