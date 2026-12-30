// Runtime ADR-165 in a conversation's page: a message a peko wrote for
// you to send, sent, changed or dismissed.

import { describe, it, expect, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import type { ChannelDraft } from "../lib/api";

const channelEventsMock = vi.fn();
const channelMembersMock = vi.fn();
const personDmsMock = vi.fn();
const channelDraftsMock = vi.fn<(channel: string) => Promise<ChannelDraft[]>>();
const decideMock = vi.fn<(params: Record<string, unknown>) => Promise<string>>();
const postMock = vi.fn();

// A person's face has its own tests (PersonFace.test.tsx).
vi.mock("../components/PersonFace", () => ({
  PersonFaceButton: () => null,
  PersonFace: () => null,
  PersonProfileModal: () => null,
  accountOf: () => null,
  usePersonFace: () => null,
}));
vi.mock("../hooks/useAnswering", () => ({
  useAnswering: () => [],
  useAnsweringIn: () => [],
  useAnsweringLine: () => null,
}));
vi.mock("../hooks/useScheduled", () => {
  const idle = { mutate: () => {}, mutateAsync: async () => {}, isPending: false, error: null };
  return {
    useScheduled: () => ({ messages: [], add: idle, update: idle, cancel: idle, sendNow: idle }),
  };
});
// Your peko's column has tests of its own (PekoPanel.test.tsx).
vi.mock("../components/chat/PekoPanel", () => ({ default: () => null }));
vi.mock("../lib/api", () => ({
  markRead: async () => true,
  channelEvents: (...args: unknown[]) => channelEventsMock(...args),
  channelEventsPage: async (...args: unknown[]) => {
    const answer = await channelEventsMock(...args);
    return { events: answer, ids: answer.map((_: unknown, i: number) => String(i)), firstId: "0", hasMore: false };
  },
  channelEventsWatch: async () => undefined,
  channelGet: async () => ({
    channelId: "chan_alpha",
    runtimeId: "local",
    name: "dm",
    creator: "user:local",
    createdAt: "2026-12-16T09:00:00Z",
    memberCount: 2,
  }),
  channelMembers: (...args: unknown[]) => channelMembersMock(...args),
  personGroups: async () => [],
  personDms: () => personDmsMock(),
  channelUndelivered: async () => [],
  friends: async () => ({ friends: [], waiting: [], openToMessages: false, askAbout: [] }),
  channelAnnotations: async () => ({ rev: 0, annotations: [] }),
  channelDrafts: (channel: string) => channelDraftsMock(channel),
  principalDecideApproval: (params: Record<string, unknown>) => decideMock(params),
  channelPost: (...args: unknown[]) => postMock(...args),
  attachmentPreview: async () => "",
  attachmentPendingPreview: async () => "",
}));
vi.mock("../hooks/useRemotePrincipals", () => ({ useRemotePrincipals: () => ({ data: [] }) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockRejectedValue(new Error("no tauri in test")),
}));

const navigateMock = vi.fn();
vi.mock("@tanstack/react-router", () => ({
  useParams: () => ({ channelId: "chan_alpha" }),
  useSearch: () => ({ runtimeId: "local" }),
  useNavigate: () => navigateMock,
}));

const pekosState: { data: { name: string; localId: string; displayName?: string }[] } = { data: [] };
vi.mock("../hooks/usePrincipals", () => ({
  useLocalUserAccount: () => ({ data: null }),
  useYourName: () => "maya",
  useYou: () => ({ name: "maya", handle: null }),
  usePrincipals: () => pekosState,
  nextRequestId: () => 7,
}));

import ChannelView from "../pages/ChannelView";
import { resetPekoChoices } from "../lib/pekoBeside";
import { resetUnread } from "../lib/unread";

function wrap(node: React.ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<QueryClientProvider client={qc}>{node}</QueryClientProvider>);
}

const drafted = (over: Partial<NonNullable<ChannelDraft["request"]["draft"]>> = {}): ChannelDraft => ({
  peko: "ada",
  request: {
    id: "apr_msg1",
    actor: "user:local",
    trust: "trusted",
    summary: "Send to Bob",
    reason: "",
    createdAt: "2026-12-30T10:00:00Z",
    expiresAt: "2026-12-31T10:00:00Z",
    kind: "draft",
    draft: {
      channel: "chan_alpha",
      conversation: "dm",
      to: "Bob",
      recipients: ["Bob"],
      text: "Here is the booking.",
      replyTo: "m2",
      files: [{ name: "hut.pdf", path: "/store/ab/hut.pdf", mime: "application/pdf", size: 1200 }],
      ...over,
    },
  },
});

beforeEach(() => {
  resetUnread();
  localStorage.clear();
  resetPekoChoices();
  pekosState.data = [{ name: "ada", localId: "prin_ada", displayName: "Ada" }];
  personDmsMock.mockReset().mockResolvedValue([
    { channelId: "chan_alpha", peer: "user:hub:bob-id", account: "bob-id", name: "Bob", waiting: false },
  ]);
  channelMembersMock.mockReset().mockResolvedValue({
    channelId: "chan_alpha",
    runtimeId: "local",
    members: ["user:local", "user:hub:bob-id"],
  });
  channelEventsMock.mockReset().mockResolvedValue([
    { kind: "posted", author: "user:hub:bob-id", text: "Did you book?", at: "2026-12-16T10:00:00Z", msg_id: "m2" },
  ]);
  channelDraftsMock.mockReset().mockResolvedValue([drafted()]);
  decideMock.mockReset().mockResolvedValue("");
  postMock.mockReset().mockResolvedValue({});
});

describe("a message a peko wrote for you to send", () => {
  it("shows whose it is, who gets it, all of the text and the file, and sends it as it is", async () => {
    wrap(<ChannelView />);
    const card = await screen.findByTestId("draft-card");
    expect(card).toHaveAccessibleName("Ada wrote this for you to send. Only you see it.");
    expect(within(card).getByTestId("draft-to")).toHaveTextContent("To Bob");
    expect(within(card).getByTestId("draft-text")).toHaveTextContent("Here is the booking.");
    expect(within(card).getByText("hut.pdf")).toBeInTheDocument();
    expect(within(card).getByText("As a reply to: Did you book?")).toBeInTheDocument();

    channelDraftsMock.mockResolvedValue([]);
    fireEvent.click(within(card).getByRole("button", { name: "Send" }));
    await waitFor(() => expect(screen.queryByTestId("draft-card")).toBeNull());
    expect(decideMock).toHaveBeenCalledTimes(1);
    expect(decideMock.mock.calls[0][0]).toMatchObject({ name: "ada", id: "apr_msg1", approve: true });
    expect(postMock).not.toHaveBeenCalled();
  });

  it("names everyone in a group, and says why one could not be sent", async () => {
    channelDraftsMock.mockResolvedValue([
      drafted({ conversation: "group", to: "Trip", recipients: ["Bob", "Mika"], replyTo: null }),
    ]);
    decideMock.mockRejectedValue(new Error("It could not be sent: offline"));
    wrap(<ChannelView />);
    const card = await screen.findByTestId("draft-card");
    expect(within(card).getByTestId("draft-to")).toHaveTextContent("To “Trip”: Bob, Mika");
    fireEvent.click(within(card).getByRole("button", { name: "Send" }));
    expect(await within(card).findByRole("alert")).toHaveTextContent("offline");
  });

  it("puts it in the message box to change, and tells the peko what you sent instead", async () => {
    wrap(<ChannelView />);
    fireEvent.click(within(await screen.findByTestId("draft-card")).getByRole("button", { name: "Edit" }));
    const box = screen.getByTestId("channel-composer-input");
    await waitFor(() => expect(box).toHaveValue("Here is the booking."));
    fireEvent.change(box, { target: { value: "Booked it, see the file." } });
    expect(decideMock).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("channel-composer-send"));
    await waitFor(() =>
      expect(decideMock.mock.calls[0]?.[0]).toMatchObject({
        id: "apr_msg1",
        approve: false,
        sentText: "Booked it, see the file.",
      }),
    );
    expect(JSON.stringify(postMock.mock.calls[0])).toContain("/store/ab/hut.pdf");
  });

  it("is not tied to what you write after emptying the box", async () => {
    wrap(<ChannelView />);
    fireEvent.click(within(await screen.findByTestId("draft-card")).getByRole("button", { name: "Edit" }));
    const box = screen.getByTestId("channel-composer-input");
    await waitFor(() => expect(box).toHaveValue("Here is the booking."));
    fireEvent.change(box, { target: { value: "" } });
    fireEvent.change(box, { target: { value: "Something else" } });
    fireEvent.click(screen.getByTestId("channel-composer-send"));
    await waitFor(() => expect(postMock).toHaveBeenCalled());
    expect(decideMock).not.toHaveBeenCalled();
  });

  it("can only be dismissed once you and they are no longer friends", async () => {
    personDmsMock.mockResolvedValue([
      { channelId: "chan_alpha", peer: "user:hub:bob-id", account: "bob-id", name: "Bob", waiting: false, closed: true },
    ]);
    channelDraftsMock.mockResolvedValue([drafted({ files: [] })]);
    wrap(<ChannelView />);
    const card = await screen.findByTestId("draft-card");
    await waitFor(() => expect(within(card).getByRole("button", { name: "Send" })).toBeDisabled());
    expect(within(card).queryByRole("button", { name: "Edit" })).toBeNull();
    expect(within(card).getByRole("button", { name: "Dismiss" })).toBeEnabled();
  });

  it("is dismissed without sending", async () => {
    wrap(<ChannelView />);
    fireEvent.click(within(await screen.findByTestId("draft-card")).getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(decideMock.mock.calls[0]?.[0]).toMatchObject({ approve: false }));
    expect(decideMock.mock.calls[0][0].sentText).toBeUndefined();
  });
});
