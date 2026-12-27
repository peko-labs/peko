import { useEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { Check, Loader2 } from "lucide-react";

import { useSettings } from "../../hooks/useSettings";
import {
  betaCodeCheck,
  BetaCodeError,
  betaCodeUse,
  configuredHubUrl,
  hostedPlace,
  type BetaOffer,
} from "../../lib/api";

/** How often PekoHub is asked whether the server is done (ms). */
const ASK_EVERY_MS = 2000;
/** The server takes seconds; past this, something is wrong with it. */
const GIVE_UP_MS = 3 * 60_000;

const CODE_LENGTH = 16;
/** What a code looks like, shown until one is typed. */
const CODE_SHAPE = "XXXX-XXXX-XXXX-XXXX";
/** Why PekoHub turns a code down. */
const WHY = {
  unknown_code: "hub.beta.why.unknown_code",
  used: "hub.beta.why.used",
  already_hosted: "hub.beta.why.already_hosted",
  expired: "hub.beta.why.expired",
  too_many_tries: "hub.beta.why.too_many_tries",
  bad_name: "hub.beta.why.bad_name",
} as const;

/** The code as it is read: capitals in fours. The app's backend checks it. */
function spaced(typed: string): string {
  const plain = typed.toUpperCase().replace(/[^A-Z0-9]/g, "").slice(0, CODE_LENGTH);
  return plain.match(/.{1,4}/g)?.join("-") ?? "";
}

function day(date: string, language: string): string {
  return new Date(`${date}T00:00:00Z`).toLocaleDateString(language, { dateStyle: "long", timeZone: "UTC" });
}

type Step = "code" | "name" | "preparing" | "ready";

/**
 * A beta code gives a person a peko on a server someone else runs
 * (`docker/peko-host.sh`): type the code, see who runs the server and until
 * when, name the peko, and it joins this account's devices.
 */
export default function BetaCode({
  onReady,
  onDone,
  onCancel,
}: {
  /** The peko is ready; the person still reads so before `onDone`. */
  onReady?: () => void;
  onDone: () => void;
  onCancel: () => void;
}) {
  const { t, i18n } = useTranslation();
  const queryClient = useQueryClient();
  const { data: settings } = useSettings();
  const hub = configuredHubUrl(settings);
  const [step, setStep] = useState<Step>("code");
  const [code, setCode] = useState("");
  const [offer, setOffer] = useState<BetaOffer | null>(null);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  function explain(err: unknown): string {
    if (err instanceof BetaCodeError && err.code in WHY) return t(WHY[err.code as keyof typeof WHY]);
    const message = err instanceof Error ? err.message : String(err);
    return message === "not_signed_in" ? t("hub.beta.why.not_signed_in") : message;
  }

  async function check() {
    setBusy(true);
    setProblem(null);
    try {
      setOffer(await betaCodeCheck(hub, code));
      setStep("name");
    } catch (err) {
      setProblem(explain(err));
    } finally {
      setBusy(false);
    }
  }

  async function join() {
    setStep("preparing");
    setProblem(null);
    try {
      let { state } = await betaCodeUse(hub, code, name.trim());
      const until = Date.now() + GIVE_UP_MS;
      while (state === "preparing" && alive.current && Date.now() < until) {
        await new Promise((done) => setTimeout(done, ASK_EVERY_MS));
        // One missed answer is no reason to stop waiting.
        state = await hostedPlace(hub).then(
          (place) => place.state,
          () => "preparing" as const,
        );
      }
      if (!alive.current) return;
      if (state !== "ready") throw new Error(t("hub.beta.why.failed", { host: offer?.host }));
      void queryClient.invalidateQueries({ queryKey: ["account-devices"] });
      void queryClient.invalidateQueries({ queryKey: ["accessible-principals"] });
      setStep("ready");
      onReady?.();
    } catch (err) {
      if (!alive.current) return;
      setProblem(explain(err));
      setStep("name");
    }
  }

  const problemLine = problem && (
    <p role="alert" className="text-xs text-danger" data-testid="beta-problem">
      {problem}
    </p>
  );

  if (step === "ready" || step === "preparing") {
    return (
      <div data-testid={`beta-${step}`}>
        <p className="flex items-center gap-2 text-sm font-medium text-fg" role="status">
          {step === "ready" ? (
            <Check className="h-4 w-4 text-ok" />
          ) : (
            <Loader2 className="h-4 w-4 animate-spin text-fg-muted" />
          )}
          {t(step === "ready" ? "hub.beta.ready" : "hub.beta.preparing", { name: name.trim() })}
        </p>
        <p className="mt-1.5 text-sm leading-relaxed text-fg-muted">
          {t(step === "ready" ? "hub.beta.readyBody" : "hub.beta.preparingBody", { name: name.trim() })}
        </p>
        {step === "ready" && (
          <div className="mt-6 flex justify-end">
            <button type="button" onClick={onDone} className="btn-primary" data-testid="beta-done">
              {t("common.done")}
            </button>
          </div>
        )}
      </div>
    );
  }

  const typingCode = step === "code";
  const ready = typingCode ? code.replace(/-/g, "").length === CODE_LENGTH : name.trim() !== "";
  return (
    <form
      className="space-y-4"
      onSubmit={(e) => {
        e.preventDefault();
        if (ready && !busy) void (typingCode ? check() : join());
      }}
    >
      {typingCode ? (
        <label className="block space-y-1.5">
          <span className="text-sm text-fg-soft">{t("hub.beta.codeLabel")}</span>
          <input
            key="code"
            value={code}
            onChange={(e) => setCode(spaced(e.target.value))}
            placeholder={CODE_SHAPE}
            autoComplete="off"
            spellCheck={false}
            className="input w-full font-mono"
            autoFocus
            data-testid="beta-code"
          />
        </label>
      ) : (
        <>
          <p className="text-sm leading-relaxed text-fg-soft" data-testid="beta-offer">
            {t("hub.beta.whose", { host: offer?.host })}
          </p>
          <p className="text-sm leading-relaxed text-fg-soft">
            {t("hub.beta.until", { date: offer && day(offer.endsOn, i18n.language), days: offer?.keepDays, host: offer?.host })}
          </p>
          <label className="block space-y-1.5">
            <span className="text-sm text-fg-soft">{t("hub.beta.nameLabel")}</span>
            <input
              key="name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              maxLength={40}
              className="input w-full"
              autoFocus
              data-testid="beta-name"
            />
          </label>
        </>
      )}
      {problemLine}
      <div className="flex justify-end gap-2">
        <button type="button" onClick={onCancel} className="btn-secondary">
          {t("common.cancel")}
        </button>
        <button type="submit" disabled={!ready || busy} className="btn-primary" data-testid="beta-next">
          {busy && <Loader2 className="h-4 w-4 animate-spin" />}
          {t(typingCode ? "hub.beta.next" : "hub.beta.agree")}
        </button>
      </div>
    </form>
  );
}
