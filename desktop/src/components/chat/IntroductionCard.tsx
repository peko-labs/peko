import { useTranslation } from "react-i18next";

import { usePekoDirectory } from "../../hooks/usePekoDirectory";
import { shownAddress } from "../../lib/format";
import type { Introduction } from "../../types";
import PekoAvatar from "../peko/PekoAvatar";

/**
 * Someone a peko wants to put you in touch with (runtime ADR-165 D6): who
 * it is, what they would get, and exactly what the peko writes to them.
 * They hear nothing until you allow it.
 */
export default function IntroductionCard({
  peko,
  introduction,
  busy,
  onDecide,
}: {
  peko: string;
  introduction: Introduction;
  busy: boolean;
  onDecide: (approve: boolean) => void;
}) {
  const { t } = useTranslation();
  const directory = usePekoDirectory();
  const name = directory.resolve(peko).label;
  const title = t("chat.introduction.title", { peko: name, name: introduction.name });

  return (
    <section
      aria-label={title}
      data-testid="introduction-card"
      className="rounded-xl border border-line-strong bg-surface-raised p-3.5 text-sm"
    >
      <p className="flex items-center gap-1.5 text-fg">
        <PekoAvatar peko={directory.identityOf(peko)} size="xs" />
        <span>{title}</span>
      </p>
      <p className="mt-1 break-all text-2xs text-fg-subtle" data-testid="introduction-address">
        {shownAddress(introduction.with)}
      </p>
      <p className="mt-2 break-words text-fg-soft" data-testid="introduction-what">
        {introduction.meet === "group"
          ? t("chat.introduction.group", { group: introduction.group, peko: name, name: introduction.name })
          : t("chat.introduction.chat", { name: introduction.name })}
      </p>
      <p className="mt-3 text-xs text-fg-muted">{t("chat.introduction.writes", { peko: name })}</p>
      <p
        className="mt-1 max-h-72 overflow-y-auto whitespace-pre-wrap break-words rounded-lg border border-line bg-surface p-2.5 text-fg"
        data-testid="introduction-text"
      >
        {introduction.text}
      </p>
      <div className="mt-3 flex flex-wrap gap-2">
        <button type="button" disabled={busy} onClick={() => onDecide(true)} className="btn-primary btn-sm">
          {t("chat.introduction.allow")}
        </button>
        <button type="button" disabled={busy} onClick={() => onDecide(false)} className="btn-secondary btn-sm">
          {t("chat.introduction.refuse")}
        </button>
      </div>
    </section>
  );
}
