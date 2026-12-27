import { X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { betaInviteUsed, closeBetaInvite, useBetaInvite } from "../../lib/betaInvite";
import BetaCode from "../peko/BetaCode";

/** Type a beta code: opened by an invite link, never by a button. */
export default function BetaCodeModal() {
  const { t } = useTranslation();
  const { open } = useBetaInvite();
  if (!open) return null;

  return (
    <div className="modal-backdrop">
      <div role="dialog" aria-labelledby="beta-code-title" className="modal-panel w-full max-w-md">
        <div className="modal-header justify-between">
          <h2 id="beta-code-title" className="modal-title">
            {t("hub.beta.codeLabel")}
          </h2>
          <button
            type="button"
            onClick={closeBetaInvite}
            aria-label={t("common.close")}
            className="btn-icon -mr-1.5"
            title={t("common.close")}
          >
            <X className="h-4 w-4" />
          </button>
        </div>
        <div className="p-5">
          <BetaCode onReady={betaInviteUsed} onDone={closeBetaInvite} onCancel={closeBetaInvite} />
        </div>
      </div>
    </div>
  );
}
