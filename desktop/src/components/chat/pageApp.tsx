import { createContext, useContext, useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { pageApp, type PageAppAction, type PageAppView } from "../../lib/api";
import { messageTime } from "../../lib/format";
import { currentLocale } from "../../i18n";

/**
 * A page that saves data (runtime ADR-166): a poll, a sign-up, a shared
 * list. The computer that posted it keeps the entries and decides who may
 * change what; this side shows whose it is, and carries what the page
 * asks for.
 *
 * The value names the message that carries the page. It is null where a
 * page can't save, and then a page is told of no app.
 */
export const PageAppContext = createContext<{ channelId: string; msgId: string } | null>(null);

/** What the app posts into a page's frame with a port that sends nothing. */
export const PAGE_APP_PORT_MESSAGE = "peko-page-app-port";

/** How often an app in view is read again, and one whose computer does not answer. */
export const PAGE_APP_POLL_MS = 5_000;
export const PAGE_APP_RETRY_MS = 30_000;

/** What a page may ask for by itself; the rest is the owner's, in the strip. */
const PAGE_ACTIONS = ["add", "change", "remove"];

/** `value` as something a page may ask of its app, or null. */
export function pageAppAction(value: unknown): PageAppAction | null {
  if (typeof value !== "object" || value === null) return null;
  const { do: what, list, id, value: entry } = value as Record<string, unknown>;
  if (typeof what !== "string" || !PAGE_ACTIONS.includes(what) || typeof list !== "string") return null;
  if (what === "add") return { do: "add", list, value: entry ?? null };
  if (typeof id !== "string") return null;
  return what === "change" ? { do: "change", list, id, value: entry ?? null } : { do: "remove", list, id };
}

/** Whether `element` is on screen, so only an app someone looks at is read. */
function useInView(element: React.RefObject<HTMLElement | null>): boolean {
  const [seen, setSeen] = useState(typeof IntersectionObserver === "undefined");
  useEffect(() => {
    if (typeof IntersectionObserver === "undefined" || !element.current) return;
    const observer = new IntersectionObserver((entries) => setSeen(entries[entries.length - 1].isIntersecting));
    observer.observe(element.current);
    return () => observer.disconnect();
  }, [element]);
  return seen;
}

/**
 * The app of the page with digest `file`, once the page says it has one
 * (`declared`), and what its frame and its strip do with it.
 */
export function usePageApp(
  file: string | undefined,
  frame: React.RefObject<HTMLElement | null>,
  declared: boolean,
) {
  const at = useContext(PageAppContext);
  const qc = useQueryClient();
  const seen = useInView(frame);
  const possible = !!at && !!file;
  const key = ["page-app", at?.channelId, at?.msgId, file];
  const ask = (action: PageAppAction) => pageApp(at!.channelId, at!.msgId, file!, action);
  const { data: view, error } = useQuery<PageAppView>({
    queryKey: key,
    enabled: possible && declared && seen,
    queryFn: async () => {
      const last = qc.getQueryData<PageAppView>(key);
      const now = await ask({ do: "read", since: last?.lists ? last.rev : undefined });
      // Without entries, nothing changed since the ones held here.
      return now.lists ? now : { ...now, lists: last?.lists };
    },
    refetchInterval: (query) =>
      query.state.data?.offline || query.state.error ? PAGE_APP_RETRY_MS : PAGE_APP_POLL_MS,
    retry: false,
  });
  const change = useMutation<PageAppView, unknown, PageAppAction>({
    mutationFn: ask,
    onMutate: () => qc.cancelQueries({ queryKey: key }),
    onSuccess: (now) => qc.setQueryData(key, now),
    onError: () => void qc.invalidateQueries({ queryKey: key }),
  });
  return { possible, view: declared ? view : undefined, error: declared ? error : null, change };
}

const reason = (error: unknown) => (error instanceof Error ? error.message : String(error));

/**
 * Above a page that saves data, outside it: its name, whose computer
 * keeps it, that the owner sees every entry, and, for the owner, start,
 * stop and delete.
 */
export function PageAppStrip({ app }: { app: ReturnType<typeof usePageApp> }) {
  const { t } = useTranslation();
  const [deleting, setDeleting] = useState(false);
  const { view, error, change } = app;
  const run = (what: "start" | "stop" | "delete") => {
    setDeleting(false);
    change.mutate({ do: what });
  };
  const failed = change.error ?? error;
  if (!view && !failed) return null;
  const button = (label: string, onClick: () => void, className = "btn-secondary") => (
    <button type="button" className={`${className} btn-sm`} disabled={change.isPending} onClick={onClick}>
      {label}
    </button>
  );
  const owner = view?.owner ?? "";
  let line = "";
  if (view?.offline) {
    line = view.at
      ? t("chat.app.offlineSince", { when: messageTime(view.at, currentLocale()) })
      : t("chat.app.offline");
  } else if (view?.state === "new") {
    line = view.yours ? t("chat.app.newYours") : t("chat.app.new", { name: owner });
  } else if (view?.state === "stopped") {
    line = t("chat.app.stopped");
  } else if (view) {
    line = view.yours ? t("chat.app.runningYours") : t("chat.app.running", { name: owner });
  }
  return (
    <div
      className="flex shrink-0 flex-wrap items-center gap-x-2 gap-y-1 border-b border-line px-2.5 py-1.5 text-xs text-fg-muted"
      data-testid="page-app-strip"
    >
      <div className="min-w-0 flex-1 basis-56">
        {view?.title && <span className="font-semibold text-fg">{view.title}</span>}
        {view?.title && owner && <span> · {view.yours ? t("chat.app.byYou") : owner}</span>}
        <p role="status">{line}</p>
        {failed != null && (
          <p role="alert" className="text-danger">
            {reason(failed)}
          </p>
        )}
      </div>
      {view?.yours && !view.offline && (
        <div className="flex shrink-0 gap-1.5">
          {deleting ? (
            <>
              <span className="self-center">{t("chat.app.deleteAsk")}</span>
              {button(t("common.delete"), () => run("delete"), "btn-danger")}
              {button(t("common.cancel"), () => setDeleting(false))}
            </>
          ) : (
            <>
              {view.state === "running"
                ? button(t("chat.app.stop"), () => run("stop"))
                : button(t("chat.app.start"), () => run("start"), "btn-primary")}
              {view.state !== "new" && button(t("common.delete"), () => setDeleting(true))}
            </>
          )}
        </div>
      )}
    </div>
  );
}

/** Tell the page behind `port` what its app holds, now and on each change. */
export function useTellPage(port: React.RefObject<MessagePort | null>, view: PageAppView | undefined) {
  const last = useRef(view);
  last.current = view;
  const tell = () => {
    if (last.current) port.current?.postMessage({ kind: "app", view: last.current });
  };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(tell, [view]);
  return tell;
}
