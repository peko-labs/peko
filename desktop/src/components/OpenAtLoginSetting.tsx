import { Power } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useSetSetting, useSettings } from "../hooks/useSettings";

/** The app's setting (`config.toml` `[app] open_at_login`, on by default). */
export const OPEN_AT_LOGIN_KEY = "app.open_at_login";

/**
 * Whether the app opens by itself when you log in to this computer
 * (`src-tauri/src/open_at_login.rs`), so your pekos are back after a
 * restart while you are out with your phone.
 */
export default function OpenAtLoginSetting({ className }: { className?: string }) {
  const { t } = useTranslation();
  const { data: settings } = useSettings();
  const setSetting = useSetSetting();
  const stored = settings?.find((s) => s.key === OPEN_AT_LOGIN_KEY)?.value;
  const on = stored === undefined ? true : stored.trim().toLowerCase() !== "false";

  return (
    <div className={className}>
      <label className="flex cursor-pointer items-start gap-3">
        <input
          type="checkbox"
          role="switch"
          aria-checked={on}
          checked={on}
          disabled={setSetting.isPending}
          onChange={(e) => {
            setSetting.mutate({ key: OPEN_AT_LOGIN_KEY, value: e.target.checked ? "true" : "false" });
          }}
          className="mt-1 h-4 w-4 shrink-0"
          data-testid="open-at-login-toggle"
        />
        <span>
          <span className="h-section flex items-center gap-1.5">
            <Power className="h-4 w-4 text-brand-text" />
            {t("layout.openAtLogin.title")}
          </span>
          <span className="field-hint mt-0.5 block">
            {t("layout.openAtLogin.hint")}
          </span>
        </span>
      </label>
      {setSetting.error && (
        <p className="mt-2 text-xs text-danger" role="alert">
          {setSetting.error instanceof Error ? setSetting.error.message : String(setSetting.error)}
        </p>
      )}
    </div>
  );
}
