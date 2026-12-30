// Hub ADR-021: your friends in Settings, and the one question about the
// people you already talk to.

import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

const api = vi.hoisted(() => ({
  friends: vi.fn(),
  setFriend: vi.fn(),
  setOpenToMessages: vi.fn(),
  answerFriends: vi.fn(),
}));
vi.mock("../lib/api", () => api);
vi.mock("../components/PeopleSection", () => ({
  ChatSectionLabel: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}));

import FriendsSetting, { AskAboutContacts, ClosedChat } from "../components/Friends";

const bob = { account: "bob-id", name: "Bob", handle: "bob" };
const eve = { account: "eve-id", name: null, handle: "eve" };
const list = { friends: [bob], waiting: [eve], openToMessages: false, askAbout: [] as unknown[] };

function show(what: React.ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<QueryClientProvider client={qc}>{what}</QueryClientProvider>);
}

beforeEach(() => {
  for (const mock of Object.values(api)) mock.mockReset();
  api.friends.mockResolvedValue(list);
});

describe("friends in Settings", () => {
  it("lists them, says who has not accepted, and removes one", async () => {
    api.setFriend.mockResolvedValue({ ...list, friends: [] });
    show(<FriendsSetting />);
    expect(await screen.findByTestId("friend-eve-id")).toHaveTextContent("invited");
    fireEvent.click(screen.getByRole("button", { name: "Remove: Bob" }));
    expect(api.setFriend).not.toHaveBeenCalled();
    fireEvent.click(await screen.findByRole("button", { name: "Remove friend" }));
    await waitFor(() => expect(api.setFriend).toHaveBeenCalledWith("bob-id", false));
    await waitFor(() => expect(screen.queryByTestId("friend-bob-id")).toBeNull());
  });

  it("lets everyone message you only when you say so", async () => {
    api.setOpenToMessages.mockResolvedValue({ ...list, openToMessages: true });
    show(<FriendsSetting />);
    const open = await screen.findByRole("switch", { name: /Everyone can message me/ });
    expect(open).not.toBeChecked();
    fireEvent.click(open);
    await waitFor(() => expect(open).toBeChecked());
    expect(api.setOpenToMessages.mock.calls[0][0]).toBe(true);
  });

  it("is not there while signed out", async () => {
    api.friends.mockResolvedValue(null);
    show(<FriendsSetting />);
    await waitFor(() => expect(screen.queryByTestId("friends-setting")).toBeNull());
  });
});

describe("a chat you are no longer friends in", () => {
  it("says it is closed, and asks again once", async () => {
    api.friends.mockResolvedValue({ ...list, friends: [], waiting: [] });
    api.setFriend.mockResolvedValue({ ...list, friends: [], waiting: [bob] });
    show(<ClosedChat account="bob-id" name="Bob" />);
    expect(screen.getByTestId("chat-closed")).toHaveTextContent("You and Bob are no longer friends");
    fireEvent.click(screen.getByRole("button", { name: "Ask to be friends again" }));
    await waitFor(() => expect(api.setFriend).toHaveBeenCalledWith("bob-id", true));
    expect(await screen.findByText(/opens again once Bob accepts/)).toBeInTheDocument();
    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("the question about people you already talk to", () => {
  it("is not asked when there is nobody to ask about", async () => {
    show(<AskAboutContacts />);
    await waitFor(() => expect(api.friends).toHaveBeenCalled());
    expect(screen.queryByTestId("ask-about-contacts")).toBeNull();
  });

  it.each([
    ["Yes, friends", ["bob-id"]],
    ["Not now", []],
  ])("sends only what you chose: %s", async (button, sent) => {
    api.friends.mockResolvedValue({ ...list, friends: [], waiting: [], askAbout: [bob, eve] });
    api.answerFriends.mockResolvedValue(list);
    show(<AskAboutContacts />);
    fireEvent.click(await screen.findByRole("checkbox", { name: "@eve" }));
    expect(api.answerFriends).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: button }));
    await waitFor(() => expect(api.answerFriends).toHaveBeenCalledWith(sent));
    await waitFor(() => expect(screen.queryByTestId("ask-about-contacts")).toBeNull());
  });
});
