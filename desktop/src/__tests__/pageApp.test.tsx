// Pages that save data (runtime ADR-166): the strip above one says whose
// it is and carries the owner's start, stop and delete; the page hears
// what its app holds and asks for changes over its port, from the frame
// the reader is in.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

const { pageApp } = vi.hoisted(() => ({ pageApp: vi.fn() }));
vi.mock("../lib/api", () => ({
  attachmentPreview: vi.fn(),
  attachmentPendingPreview: vi.fn(),
  attachmentOpen: vi.fn(),
  pageApp,
}));
vi.mock("@tauri-apps/api/core", () => ({
  convertFileSrc: (path: string, protocol = "asset") => `${protocol}://localhost${path}`,
}));

import { forgetShownPages, MessageAttachments } from "../components/chat/Attachments";
import { PageAppContext, pageAppAction } from "../components/chat/pageApp";

const VOTE = { id: "e1", by: "Ana", mine: false, value: "Thai" };
const VIEW = { title: "Friday dinner", state: "running", rev: 3, owner: "Miz", yours: false, lists: { vote: [VOTE] } };

/** The page's frame, once its reader has asked for it. */
function shownFrame() {
  fireEvent.click(screen.getByRole("button", { name: "Show page" }));
  return screen.getByTestId("page-frame") as HTMLIFrameElement;
}

beforeEach(() => {
  forgetShownPages();
  pageApp.mockReset();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

/** Show the page in a message and connect it; what its gate hears goes to `heard`. */
async function open(at: { channelId: string; msgId: string } | null = { channelId: "chan_a", msgId: "m1" }) {
  const page = { name: "poll.html", path: "/p/poll.html", mime: "text/html", size: 900, sha256: "ab" };
  render(
    <QueryClientProvider client={new QueryClient()}>
      <PageAppContext.Provider value={at}>
        <MessageAttachments attachments={[page]} />
      </PageAppContext.Provider>
    </QueryClientProvider>,
  );
  const frame = shownFrame();
  const handed: { message: unknown; port: MessagePort }[] = [];
  Object.defineProperty(frame, "contentWindow", {
    configurable: true,
    value: {
      postMessage: (message: unknown, _origin: string, [port]: MessagePort[]) => handed.push({ message, port }),
    },
  });
  fireEvent.load(frame);
  const heard: unknown[] = [];
  const port = handed[0]?.port;
  if (port) port.onmessage = (event) => heard.push(event.data);
  const say = (message: unknown) => act(async () => port.postMessage(message));
  return { frame, handed, heard, say };
}

describe("page apps", () => {
  it("takes from a page only changes to entries", () => {
    expect(pageAppAction({ do: "add", list: "vote", value: "Thai", extra: 1 })).toEqual({
      do: "add",
      list: "vote",
      value: "Thai",
    });
    expect(pageAppAction({ do: "remove", list: "vote", id: "e1" })).toEqual({ do: "remove", list: "vote", id: "e1" });
    for (const no of [null, "add", { do: "start" }, { do: "delete" }, { do: "add" }, { do: "change", list: "vote" }]) {
      expect(pageAppAction(no)).toBeNull();
    }
  });

  it("gives a page no port where it can't save, and one that sends nothing where it can", async () => {
    expect((await open(null)).handed).toEqual([]);
    cleanup();
    forgetShownPages();
    const { handed } = await open();
    expect(handed[0].message).toBe("peko-page-app-port");
    // Not asked for until the page says it is one.
    expect(pageApp).not.toHaveBeenCalled();
    expect(screen.queryByTestId("page-app-strip")).toBeNull();
  });

  it("says whose computer keeps it, and tells the page what it holds", async () => {
    pageApp.mockResolvedValue(VIEW);
    const { heard, say } = await open();
    await say({ kind: "app" });
    const strip = await screen.findByTestId("page-app-strip");
    expect(strip).toHaveTextContent("Friday dinner");
    expect(strip).toHaveTextContent("Miz can see every entry");
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    await waitFor(() => expect(heard).toContainEqual({ kind: "app", view: VIEW }));
    expect(pageApp).toHaveBeenCalledWith("chan_a", "m1", "ab", { do: "read", since: undefined });
  });

  it("saves only for the frame the reader is in, and says how it went", async () => {
    pageApp.mockResolvedValue(VIEW);
    const { frame, heard, say } = await open();
    await say({ kind: "app" });
    await screen.findByTestId("page-app-strip");
    const action = { do: "add", list: "vote", value: "Pizza" };

    await say({ kind: "act", n: 1, action });
    await waitFor(() => expect(heard).toContainEqual({ kind: "done", n: 1, error: "Not possible here." }));
    expect(pageApp).not.toHaveBeenCalledWith("chan_a", "m1", "ab", action);

    vi.spyOn(document, "activeElement", "get").mockReturnValue(frame);
    const voted = { ...VIEW, rev: 4, lists: { vote: [VOTE, { id: "e2", by: "Ben", mine: true, value: "Pizza" }] } };
    pageApp.mockResolvedValue(voted);
    await say({ kind: "act", n: 2, action });
    await waitFor(() => expect(heard).toContainEqual({ kind: "done", n: 2 }));
    expect(pageApp).toHaveBeenCalledWith("chan_a", "m1", "ab", action);
    await waitFor(() => expect(heard).toContainEqual({ kind: "app", view: voted }));

    pageApp.mockRejectedValueOnce("This app is stopped and takes no changes.");
    await say({ kind: "act", n: 3, action });
    await waitFor(() =>
      expect(heard).toContainEqual({ kind: "done", n: 3, error: "This app is stopped and takes no changes." }),
    );
    // A page never starts, stops or deletes its app.
    await say({ kind: "act", n: 4, action: { do: "delete" } });
    expect(pageApp).not.toHaveBeenCalledWith("chan_a", "m1", "ab", { do: "delete" });
  });

  it("lets the owner start, stop, and delete after asking", async () => {
    pageApp.mockImplementation(async (_c, _m, _f, action) => ({
      ...VIEW,
      yours: true,
      state: action.do === "read" || action.do === "delete" ? "new" : action.do === "stop" ? "stopped" : "running",
    }));
    const { say } = await open();
    await say({ kind: "app" });
    fireEvent.click(await screen.findByRole("button", { name: "Start" }));
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    await screen.findByText(/nothing more is saved/);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(screen.getByText("Delete every entry?")).toBeInTheDocument();
    expect(pageApp).not.toHaveBeenCalledWith("chan_a", "m1", "ab", { do: "delete" });
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await screen.findByText(/Start it to let everyone/);
    expect(pageApp).toHaveBeenCalledWith("chan_a", "m1", "ab", { do: "delete" });
  });

  it("shows the last entries while the computer that keeps it is off", async () => {
    pageApp.mockResolvedValue({ ...VIEW, yours: true, offline: true, at: "2026-12-30T03:00:00Z" });
    const { heard, say } = await open();
    await say({ kind: "app" });
    expect(await screen.findByTestId("page-app-strip")).toHaveTextContent(/isn't connected.*Shown as of/);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    await waitFor(() => expect(heard).toContainEqual(expect.objectContaining({ kind: "app" })));
  });
});
