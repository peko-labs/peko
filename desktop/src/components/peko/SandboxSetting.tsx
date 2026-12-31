import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";

import { pekoSandbox } from "../../lib/api";

/**
 * Whether what a local peko runs is kept in macOS's sandbox (engine
 * `security::shell_sandbox`). Off until its owner turns it on, and shown
 * only where the computer has one. It says what it leaves out, so that
 * nobody relies on it for more.
 */
export default function SandboxSetting({ name, title }: { name: string; title: string }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const key = ["peko-sandbox", name] as const;
  const { data } = useQuery({ queryKey: key, queryFn: () => pekoSandbox(name), retry: false });
  const change = useMutation({
    mutationFn: (on: boolean) => pekoSandbox(name, on),
    onSuccess: (now) => qc.setQueryData(key, now),
  });
  if (!data?.available) return null;

  return (
    <div>
      <label className="flex cursor-pointer items-start gap-3">
        <input
          type="checkbox"
          role="switch"
          aria-checked={data.on}
          checked={data.on}
          disabled={change.isPending}
          onChange={(e) => change.mutate(e.target.checked)}
          className="mt-1 h-4 w-4 shrink-0"
        />
        <span>
          <span className="field-label block">{t("peko.sandbox.title")}</span>
          <span className="field-hint mt-0.5 block">{t("peko.sandbox.hint", { name: title })}</span>
          <span className="field-hint mt-1 block">{t("peko.sandbox.limits", { name: title })}</span>
        </span>
      </label>
      {change.error && (
        <p className="mt-2 text-xs text-danger" role="alert">
          {change.error instanceof Error ? change.error.message : String(change.error)}
        </p>
      )}
    </div>
  );
}
