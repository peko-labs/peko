// The app opens when you log in unless you turn it off
// (`app.open_at_login`, on by default).

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";

const settingsState: { data: { key: string; value: string }[] | undefined } = { data: [] };
const mutate = vi.fn();
vi.mock("../hooks/useSettings", () => ({
  useSettings: () => settingsState,
  useSetSetting: () => ({ mutate, isPending: false, error: null }),
}));

import OpenAtLoginSetting from "../components/OpenAtLoginSetting";

describe("OpenAtLoginSetting", () => {
  beforeEach(() => mutate.mockReset());

  it("is on unless turned off, and writes the setting", () => {
    settingsState.data = [];
    const { unmount } = render(<OpenAtLoginSetting />);
    const toggle = screen.getByTestId("open-at-login-toggle") as HTMLInputElement;
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    expect(mutate.mock.calls[0][0]).toEqual({ key: "app.open_at_login", value: "false" });
    unmount();

    settingsState.data = [{ key: "app.open_at_login", value: "false" }];
    render(<OpenAtLoginSetting />);
    expect((screen.getByTestId("open-at-login-toggle") as HTMLInputElement).checked).toBe(false);
  });
});
