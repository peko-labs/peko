import { MousePointer2 } from "lucide-react";
import { useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { useSetSetting, useSettings } from "../hooks/useSettings";
import { computerStopShortcut } from "../lib/api";
import { FolderPermissions, ScreenPermissions, useComputerStatus } from "./ComputerPermissions";

/** The engine's setting (`[computer] enabled`, on by default). */
export const COMPUTER_KEY = "computer.enabled";

/**
 * Whether a peko may use this computer (runtime ADR-123), the stop
 * shortcut, and on macOS the permissions it needs, with buttons that ask
 * for them.
 */
export default function ComputerSetting({ className }: { className?: string }) {
  const { t } = useTranslation();
  const { data: settings } = useSettings();
  const setSetting = useSetSetting();
  const stored = settings?.find((s) => s.key === COMPUTER_KEY)?.value;
  const on = stored === undefined ? true : stored.trim().toLowerCase() !== "false";
  const status = useComputerStatus();
  const shortcut = useQuery({ queryKey: ["computer", "shortcut"], queryFn: computerStopShortcut });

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
            setSetting.mutate({ key: COMPUTER_KEY, value: e.target.checked ? "true" : "false" });
          }}
          className="mt-1 h-4 w-4 shrink-0"
          data-testid="computer-toggle"
        />
        <span>
          <span className="h-section flex items-center gap-1.5">
            <MousePointer2 className="h-4 w-4 text-brand-text" />
            {t("layout.computer.setting.title")}
          </span>
          <span className="field-hint mt-0.5 block">
            {t("layout.computer.setting.hint", { shortcut: shortcut.data ?? "" })}
          </span>
        </span>
      </label>
      {status.data?.unavailable && (
        <p className="field-hint mt-2" data-testid="computer-unavailable">
          {t("layout.computer.setting.unavailable", { why: status.data.unavailable })}
        </p>
      )}
      {on && <ScreenPermissions className="mt-3 ml-7" />}
      <FolderPermissions className="mt-4 ml-7" />
      {setSetting.error && (
        <p className="mt-2 text-xs text-danger" role="alert">
          {setSetting.error instanceof Error ? setSetting.error.message : String(setSetting.error)}
        </p>
      )}
    </div>
  );
}
