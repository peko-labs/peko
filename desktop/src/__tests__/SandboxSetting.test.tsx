import { beforeEach, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

const api = vi.hoisted(() => ({ pekoSandbox: vi.fn() }));
vi.mock("../lib/api", () => api);

import SandboxSetting from "../components/peko/SandboxSetting";

beforeEach(() => api.pekoSandbox.mockReset());

function show() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <SandboxSetting name="desk" title="Desk" />
    </QueryClientProvider>,
  );
}

it("turns on, and says what it leaves out", async () => {
  api.pekoSandbox.mockImplementation(async (_: string, on?: boolean) => ({
    available: true,
    on: on ?? false,
  }));
  show();
  const toggle = await screen.findByRole("switch");
  expect(toggle).not.toBeChecked();
  expect(screen.getByText(/does not cover Desk's file tools/)).toBeInTheDocument();
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toBeChecked());
  expect(api.pekoSandbox).toHaveBeenLastCalledWith("desk", true);
});

it("stays off when the engine refuses", async () => {
  api.pekoSandbox.mockImplementation(async (_: string, on?: boolean) => {
    if (on) throw new Error("no");
    return { available: true, on: false };
  });
  show();
  fireEvent.click(await screen.findByRole("switch"));
  expect(await screen.findByRole("alert")).toHaveTextContent("no");
  expect(screen.getByRole("switch")).not.toBeChecked();
});

it("is not there on a computer without one", async () => {
  api.pekoSandbox.mockResolvedValue({ available: false, on: false });
  const { container } = show();
  await waitFor(() => expect(api.pekoSandbox).toHaveBeenCalled());
  expect(container).toBeEmptyDOMElement();
});
