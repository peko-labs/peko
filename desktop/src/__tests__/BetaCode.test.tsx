import { act, fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (command: string, args: unknown) => invokeMock(command, args),
}));
vi.mock("../hooks/useSettings", () => ({ useSettings: () => ({ data: [] }) }));

import BetaCode from "../components/peko/BetaCode";

const offer = { host: "Mira", endsOn: "2027-03-31", keepDays: 30 };
const answer = (status: number, body: object) => ({ status, body: JSON.stringify(body) });
let states: string[];
let refuse: object | null;

function show(onDone = vi.fn(), onCancel = vi.fn()) {
  const client = new QueryClient();
  render(
    <QueryClientProvider client={client}>
      <BetaCode onDone={onDone} onCancel={onCancel} />
    </QueryClientProvider>,
  );
  return { onDone, onCancel };
}

async function type(testId: string, value: string) {
  fireEvent.change(screen.getByTestId(testId), { target: { value } });
  await act(async () => {
    fireEvent.click(screen.getByTestId("beta-next"));
  });
}

beforeEach(() => {
  vi.useFakeTimers();
  states = ["ready"];
  refuse = null;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command: string) => {
    if (command === "beta_code_check") return refuse ? answer(404, refuse) : answer(200, offer);
    if (command === "beta_code_use") return answer(202, { ...offer, state: "preparing" });
    return answer(200, { ...offer, state: states.shift() ?? "ready" });
  });
});
afterEach(() => vi.useRealTimers());

// A friend types a beta code, reads whose server it is, and names the peko.
describe("BetaCode", () => {
  it("goes from the code to a peko", async () => {
    states = ["preparing", "ready"];
    const { onDone } = show();
    expect(screen.getByTestId("beta-next")).toBeDisabled();
    await type("beta-code", "zwtf q6nr6vrqwcs8");
    expect(invokeMock).toHaveBeenLastCalledWith("beta_code_check", expect.objectContaining({ code: "ZWTF-Q6NR-6VRQ-WCS8" }));

    // Who can read it, and until when, before they agree.
    expect(screen.getByTestId("beta-offer").textContent).toContain("Mira can read what is on it");
    expect(screen.getByText(/March 31, 2027.*30 days.*ask Mira for a copy/)).toBeInTheDocument();

    await type("beta-name", " ミミ ");
    expect(invokeMock).toHaveBeenCalledWith("beta_code_use", expect.objectContaining({ name: "ミミ" }));
    expect(screen.getByTestId("beta-preparing")).toBeInTheDocument();
    await act(async () => vi.advanceTimersByTimeAsync(4100));
    expect(screen.getByText("ミミ is ready")).toBeInTheDocument();
    fireEvent.click(screen.getByTestId("beta-done"));
    expect(onDone).toHaveBeenCalled();
  });

  it("says why a code is turned down", async () => {
    refuse = { error: "x", code: "unknown_code" };
    show();
    await type("beta-code", "ZWTFQ6NR6VRQWCS8");
    expect(screen.getByRole("alert").textContent).toMatch(/isn't right/);
  });

  it("lets a person try again when the server failed", async () => {
    states = ["failed", "ready"];
    show();
    await type("beta-code", "ZWTFQ6NR6VRQWCS8");
    await type("beta-name", "Mimi");
    await act(async () => vi.advanceTimersByTimeAsync(2100));
    expect(screen.getByRole("alert").textContent).toMatch(/tell Mira/);
    await act(async () => {
      fireEvent.click(screen.getByTestId("beta-next"));
    });
    await act(async () => vi.advanceTimersByTimeAsync(2100));
    expect(screen.getByTestId("beta-ready")).toBeInTheDocument();
  });

  it("asks someone signed out to sign in", async () => {
    invokeMock.mockRejectedValue("not_signed_in");
    show();
    await type("beta-code", "ZWTFQ6NR6VRQWCS8");
    expect(screen.getByRole("alert").textContent).toMatch(/Sign in to PekoHub first/);
  });
});
