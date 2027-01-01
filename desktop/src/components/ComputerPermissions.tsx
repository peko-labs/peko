import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { computerSetup, computerStatus, foldersAsk, type FolderAccess } from "../lib/api";

export interface ComputerStatus {
  available?: boolean;
  unavailable?: string | null;
  permissions?: {
    screen_recording?: boolean;
    accessibility?: boolean;
    responsible_app?: string;
  };
}

export function useComputerStatus() {
  return useQuery({
    queryKey: ["computer", "status"],
    queryFn: () => computerStatus() as Promise<ComputerStatus>,
    refetchInterval: 5000,
    retry: false,
  });
}

/** Whether this system keeps permissions of its own, as macOS does. */
export function hasPermissions(status: ComputerStatus | undefined): boolean {
  const perms = status?.permissions;
  return typeof perms?.screen_recording === "boolean" || typeof perms?.accessibility === "boolean";
}

function Line({ label, granted }: { label: string; granted: boolean | undefined }) {
  const { t } = useTranslation();
  return (
    <div className="flex justify-between gap-4">
      <span>{label}</span>
      <span className={granted ? "text-ok" : "text-warn"}>
        {granted ? t("layout.computer.setting.granted") : t("layout.computer.setting.notGranted")}
      </span>
    </div>
  );
}

/** The two permissions a peko needs to use the screen (macOS), and a button that asks for them. */
export function ScreenPermissions({ className, hint }: { className?: string; hint?: string }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const { data } = useComputerStatus();
  const [asking, setAsking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!hasPermissions(data)) return null;
  const perms = data?.permissions;
  const app = perms?.responsible_app?.split("/").pop();

  const ask = () => {
    setAsking(true);
    setError(null);
    computerSetup()
      .then(() => qc.invalidateQueries({ queryKey: ["computer", "status"] }))
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setAsking(false));
  };

  return (
    <div className={["space-y-1.5 text-sm", className].filter(Boolean).join(" ")} data-testid="computer-permissions">
      <div className="text-xs font-semibold text-fg-soft">
        {app ? t("layout.computer.setting.permissions", { app }) : t("layout.computer.setting.permissionsPlain")}
      </div>
      {hint && <p className="field-hint">{hint}</p>}
      <Line label={t("layout.computer.setting.screenRecording")} granted={perms?.screen_recording} />
      <Line label={t("layout.computer.setting.accessibility")} granted={perms?.accessibility} />
      {(!perms?.screen_recording || !perms?.accessibility) && (
        <div className="flex items-center gap-3 pt-1">
          <button type="button" className="btn-secondary btn-sm" disabled={asking} data-testid="computer-ask" onClick={ask}>
            {t("layout.computer.setting.ask")}
          </button>
          <span className="field-hint">{t("layout.computer.setting.restartHint")}</span>
        </div>
      )}
      {error && (
        <p className="mt-2 text-xs text-danger" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}

/**
 * Desktop, Documents and Downloads (macOS). The system tells whether they
 * are allowed only by asking, so nothing is shown of them before the press.
 */
export function FolderPermissions({ className }: { className?: string }) {
  const { t } = useTranslation();
  const { data } = useComputerStatus();
  const [asking, setAsking] = useState(false);
  const [folders, setFolders] = useState<FolderAccess[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  if (!hasPermissions(data)) return null;

  const ask = () => {
    setAsking(true);
    setError(null);
    foldersAsk()
      .then(setFolders)
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setAsking(false));
  };

  return (
    <div className={["space-y-1.5 text-sm", className].filter(Boolean).join(" ")} data-testid="folder-permissions">
      <div className="text-xs font-semibold text-fg-soft">{t("layout.computer.folders.title")}</div>
      <p className="field-hint">{t("layout.computer.folders.hint")}</p>
      {folders?.map((f) => (
        <Line key={f.folder} label={t(`layout.computer.folders.${f.folder}`)} granted={f.allowed} />
      ))}
      {folders?.some((f) => !f.allowed) && <p className="field-hint">{t("layout.computer.folders.denied")}</p>}
      {!folders?.every((f) => f.allowed) && (
        <button type="button" className="btn-secondary btn-sm" disabled={asking} data-testid="folders-ask" onClick={ask}>
          {t("layout.computer.folders.ask")}
        </button>
      )}
      {error && (
        <p className="text-xs text-danger" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
