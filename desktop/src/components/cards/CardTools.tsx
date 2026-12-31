import { useState } from "react";
import { Eye, EyeOff, Flag, Loader2 } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  hubReportPicture,
  hubReportProfile,
  PROFILE_PARTS,
  PROFILE_REPORT_REASONS,
  type ProfilePart,
  type ProfileReportReason,
} from "../../lib/api";
import { setPlainCard, type LookKind } from "../../lib/cards";

/**
 * At the foot of someone else's card: show it plain here, and report it to
 * PekoHub's moderators (hub ADR-025 D6), who get the profile as it is now.
 * A peko's own picture goes with the report: PekoHub never holds a private
 * peko's.
 */
export default function CardTools({
  kind,
  id,
  target,
  hub,
  picture,
  plain,
  canBePlain,
  sent,
  onSent,
}: {
  kind: LookKind;
  id: string;
  /** `@handle`, `peko:<Hub ID>` or `community:<slug>`; `null` for your own, which nobody reports. */
  target: string | null;
  hub: string;
  /** The peko's uploaded picture, by its hash. */
  picture?: string | null;
  /** It is shown plain now. */
  plain: boolean;
  /** It has decorations to leave out. */
  canBePlain: boolean;
  /** It was reported. Kept by the card, which is drawn anew when it turns plain. */
  sent: boolean;
  onSent: () => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [parts, setParts] = useState<ProfilePart[]>([]);
  const [reason, setReason] = useState<ProfileReportReason>("harassment");
  const [hide, setHide] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function send() {
    if (!target) return;
    setBusy(true);
    setError(null);
    try {
      await hubReportProfile(hub, target, parts, reason);
      if (picture && parts.includes("picture")) await hubReportPicture(hub, picture, reason);
      onSent();
      setOpen(false);
      if (hide && canBePlain) setPlainCard(kind, id, true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  if (open) {
    return (
      <form
        className="mt-3 space-y-3 border-t border-line pt-3"
        data-testid="report-profile-form"
        onSubmit={(e) => {
          e.preventDefault();
          void send();
        }}
      >
        <fieldset>
          <legend className="field-label mb-1">{t("hub.card.reportParts")}</legend>
          <div className="grid grid-cols-2 gap-x-3 gap-y-1">
            {PROFILE_PARTS.map((part) => (
              <label key={part} className="flex cursor-pointer items-center gap-2 py-0.5 text-xs text-fg-soft">
                <input
                  type="checkbox"
                  checked={parts.includes(part)}
                  onChange={(e) =>
                    setParts((was) => (e.target.checked ? [...was, part] : was.filter((other) => other !== part)))
                  }
                />
                {t(`hub.card.parts.${part}`)}
              </label>
            ))}
          </div>
        </fieldset>
        <label className="block">
          <span className="field-label mb-1 block">{t("peko.avatar.reportReason")}</span>
          <select value={reason} onChange={(e) => setReason(e.target.value as ProfileReportReason)} className="select">
            {PROFILE_REPORT_REASONS.map((r) => (
              <option key={r} value={r}>
                {r === "harmful" ? t("hub.card.harmful") : t(`peko.avatar.reasons.${r}`)}
              </option>
            ))}
          </select>
        </label>
        {canBePlain && (
          <label className="flex cursor-pointer items-center gap-2 text-xs text-fg-soft">
            <input type="checkbox" checked={hide} onChange={(e) => setHide(e.target.checked)} />
            {t("hub.card.reportHide")}
          </label>
        )}
        {error && (
          <p role="alert" className="text-xs text-danger">
            {error}
          </p>
        )}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={() => setOpen(false)} className="btn-secondary btn-sm">
            {t("common.cancel")}
          </button>
          <button type="submit" disabled={busy || parts.length === 0} className="btn-primary btn-sm">
            {busy && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
            {t("peko.avatar.reportSend")}
          </button>
        </div>
      </form>
    );
  }
  const Look = plain ? Eye : EyeOff;
  return (
    <div className="mt-3 flex flex-wrap gap-x-4 gap-y-1.5 text-xs text-fg-muted">
      {(canBePlain || plain) && (
        <button
          type="button"
          onClick={() => setPlainCard(kind, id, !plain)}
          data-testid="card-plain"
          className="inline-flex items-center gap-1.5 hover:text-fg"
        >
          <Look className="h-3.5 w-3.5" />
          {t(plain ? "hub.card.showFull" : "hub.card.showPlain")}
        </button>
      )}
      {!target ? null : sent ? (
        <span data-testid="report-profile-sent">{t("peko.avatar.reportSent")}</span>
      ) : (
        <button
          type="button"
          onClick={() => setOpen(true)}
          data-testid="report-profile"
          className="inline-flex items-center gap-1.5 hover:text-danger"
        >
          <Flag className="h-3.5 w-3.5" />
          {t("hub.card.report")}
        </button>
      )}
    </div>
  );
}
