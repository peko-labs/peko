import { useState } from "react";
import { useTranslation } from "react-i18next";

import { useDecideDraft } from "../../hooks/useDrafts";
import { usePekoDirectory } from "../../hooks/usePekoDirectory";
import type { ApprovalRequest, DraftedMessage } from "../../types";
import PekoAvatar from "../peko/PekoAvatar";
import { MessageAttachments } from "./Attachments";

/**
 * A message one of your pekos wrote for you to send as yourself (runtime
 * ADR-165): all of its text, every file, and who would get it. Nobody
 * else sees it, and nothing goes out until you press Send.
 *
 * In the conversation it is for, `onEdit` puts it in the message box. In
 * your chat with the peko, `onOpen` goes to that conversation instead.
 */
export default function DraftCard({
  peko,
  request,
  draft,
  runtimeId,
  quoted,
  closed,
  onEdit,
  onOpen,
}: {
  peko: string;
  request: ApprovalRequest;
  draft: DraftedMessage;
  runtimeId?: string;
  /** The message it replies to, when it is on screen. */
  quoted?: string;
  /** The conversation is closed: it can only be dismissed. */
  closed?: boolean;
  onEdit?: () => void;
  onOpen?: () => void;
}) {
  const { t } = useTranslation();
  const directory = usePekoDirectory();
  const decide = useDecideDraft();
  const [error, setError] = useState<string | null>(null);
  const who = directory.identityOf(peko);
  const name = directory.resolve(peko).label;

  async function act(approve: boolean) {
    setError(null);
    try {
      await decide.mutateAsync({ name: peko, id: request.id, approve, runtimeId });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <section
      aria-label={t("chat.draft.title", { name })}
      data-testid="draft-card"
      className="rounded-xl border border-dashed border-line-strong bg-surface-raised p-3.5 text-sm"
    >
      <p className="flex items-center gap-1.5 text-xs text-fg-muted">
        <PekoAvatar peko={who} size="xs" />
        <span>{t("chat.draft.title", { name })}</span>
      </p>
      <p className="mt-1.5 break-words text-xs text-fg-soft" data-testid="draft-to">
        {draft.conversation === "group"
          ? t("chat.draft.toGroup", { group: draft.to, people: draft.recipients.join(", ") })
          : t("chat.draft.to", { name: draft.to })}
      </p>
      {draft.replyTo && (
        <p className="mt-1 truncate text-xs text-fg-muted">
          {quoted ? t("chat.draft.replyTo", { text: quoted }) : t("chat.draft.reply")}
        </p>
      )}
      {draft.text && (
        <p
          className="mt-2 max-h-72 overflow-y-auto whitespace-pre-wrap break-words text-fg"
          data-testid="draft-text"
        >
          {draft.text}
        </p>
      )}
      <MessageAttachments attachments={draft.files} />
      <div className="mt-3 flex flex-wrap gap-2">
        <button
          type="button"
          disabled={decide.isPending || closed}
          onClick={() => void act(true)}
          className="btn-primary btn-sm"
        >
          {t("chat.draft.send")}
        </button>
        {onEdit && !closed && (
          <button type="button" disabled={decide.isPending} onClick={onEdit} className="btn-secondary btn-sm">
            {t("chat.draft.edit")}
          </button>
        )}
        {onOpen && (
          <button type="button" onClick={onOpen} className="btn-secondary btn-sm">
            {t("chat.draft.open")}
          </button>
        )}
        <button
          type="button"
          disabled={decide.isPending}
          onClick={() => void act(false)}
          className="btn-secondary btn-sm"
        >
          {t("chat.draft.dismiss")}
        </button>
      </div>
      {error && (
        <p role="alert" className="mt-2 text-xs text-danger">
          {error}
        </p>
      )}
    </section>
  );
}
