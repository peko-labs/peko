import { useTranslation } from "react-i18next";

import { usePekoDirectory } from "../../hooks/usePekoDirectory";
import type { Publication } from "../../types";
import PekoAvatar from "../peko/PekoAvatar";

/** What a post says beside its title and text, where Peko Chat has a word for it. */
const FIELDS = [
  "title",
  "body",
  "deals",
  "facts",
  "price",
  "due",
  "turnaround",
  "place",
  "includes",
  "excludes",
  "topics",
  "peko",
  "site",
  "photos",
  "seed",
] as const;
type Field = (typeof FIELDS)[number];

/**
 * A post a peko wants to make public on PekoHub or show your friends, or a
 * change to one that is (runtime ADR-165 D6): all of it, as readers would
 * see it. Nobody else sees anything new until you allow it.
 */
export default function PublishCard({
  peko,
  publication,
  busy,
  onDecide,
}: {
  peko: string;
  publication: Publication;
  busy: boolean;
  onDecide: (approve: boolean) => void;
}) {
  const { t } = useTranslation();
  const directory = usePekoDirectory();
  const edit = publication.change === "edit";
  const friends = publication.audience === "friends";
  const wasFriends = publication.before === "friends";
  const heading = edit
    ? friends
      ? "chat.publish.titleEditFriends"
      : "chat.publish.titleEdit"
    : friends
      ? "chat.publish.titleFriends"
      : "chat.publish.title";
  const reach = friends ? "chat.publish.whatFriends" : wasFriends ? "chat.publish.whatFromFriends" : "chat.publish.what";
  const title = t(heading, { peko: directory.resolve(peko).label });
  // A field this version does not know is shown by PekoHub's own name.
  const label = (name: string) =>
    (FIELDS as readonly string[]).includes(name) ? t(`chat.publish.fields.${name as Field}`) : name;
  const value = (name: string, shown: string) =>
    name === "deals" && (shown === "offering" || shown === "looking") ? t(`chat.publish.${shown}`) : shown;

  return (
    <section
      aria-label={title}
      data-testid="publish-card"
      className="rounded-xl border border-line-strong bg-surface-raised p-3.5 text-sm"
    >
      <p className="flex items-center gap-1.5 text-fg">
        <PekoAvatar peko={directory.identityOf(peko)} size="xs" />
        <span>{title}</span>
      </p>
      <p className="mt-1 text-xs text-fg-muted" data-testid="publish-what">
        {edit
          ? t("chat.publish.whatEdit", { fields: (publication.changed ?? []).map(label).join(", ") })
          : t(reach, { author: publication.author })}
      </p>
      <div
        className="mt-2 max-h-72 overflow-y-auto rounded-lg border border-line bg-surface p-2.5 text-fg"
        data-testid="publish-post"
        tabIndex={0}
      >
        <p className="break-words font-medium">{publication.title}</p>
        <p className="mt-1 whitespace-pre-wrap break-words">{publication.body}</p>
        {publication.details.length > 0 && (
          <dl className="mt-3 space-y-1 border-t border-line pt-2 text-xs">
            {publication.details.map((d, i) => (
              <div key={`${d.name}-${i}`} className="flex gap-2">
                <dt className="shrink-0 text-fg-muted">{label(d.name)}</dt>
                <dd className="min-w-0 break-words">{value(d.name, d.value)}</dd>
              </div>
            ))}
          </dl>
        )}
      </div>
      <div className="mt-3 flex flex-wrap gap-2">
        <button type="button" disabled={busy} onClick={() => onDecide(true)} className="btn-primary btn-sm">
          {t(edit ? "chat.publish.allowEdit" : friends ? "chat.publish.allowFriends" : "chat.publish.allow")}
        </button>
        <button type="button" disabled={busy} onClick={() => onDecide(false)} className="btn-secondary btn-sm">
          {t(edit || wasFriends ? "chat.publish.refuseEdit" : "chat.publish.refuse")}
        </button>
      </div>
    </section>
  );
}
