import { useState } from "react";
import { X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { usePrincipals } from "../../hooks/usePrincipals";
import BetaCode from "../peko/BetaCode";
import NewPekoForm from "../peko/NewPekoForm";

/**
 * "New peko" from the sidebar: the same name-and-avatar form as
 * onboarding's second step. Its chat opens as soon as the peko exists;
 * the sidebar shows it waking while its genesis turn runs.
 */
export default function CreatePrincipalModal({
  open,
  onClose,
  onCreated,
}: {
  open: boolean;
  onClose: () => void;
  /** The new peko exists: open its chat. */
  onCreated?: (name: string) => void;
}) {
  const { t } = useTranslation();
  const { data: principals } = usePrincipals();
  // Someone with a beta code gets a peko on another person's server instead.
  const [withCode, setWithCode] = useState(false);
  if (!open) return null;
  const close = () => {
    setWithCode(false);
    onClose();
  };

  return (
    <div className="modal-backdrop">
      <div
        role="dialog"
        aria-labelledby="new-peko-title"
        className="modal-panel w-full max-w-md"
      >
        <div className="modal-header justify-between">
          <h2 id="new-peko-title" className="modal-title">
            {t(withCode ? "hub.beta.codeLabel" : "peko.new.title")}
          </h2>
          <button
            type="button"
            onClick={close}
            aria-label={t("common.close")}
            className="btn-icon -mr-1.5"
            title={t("common.close")}
          >
            <X className="h-4 w-4" />
          </button>
        </div>
        <div className="p-5">
          {withCode ? (
            <BetaCode onDone={close} onCancel={() => setWithCode(false)} />
          ) : (
            <>
              <NewPekoForm
                takenNames={(principals ?? []).map((p) => p.name)}
                onCreated={(name) => {
                  onCreated?.(name);
                  close();
                }}
                secondary={
                  <button
                    type="button"
                    onClick={close}
                    className="btn-secondary"
                  >
                    {t("common.cancel")}
                  </button>
                }
              />
              <button
                type="button"
                onClick={() => setWithCode(true)}
                className="mt-4 text-xs font-medium text-brand-text hover:underline"
                data-testid="have-beta-code"
              >
                {t("hub.beta.have")}
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
