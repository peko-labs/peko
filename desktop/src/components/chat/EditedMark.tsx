import { useTranslation } from "react-i18next";

import { currentLocale } from "../../i18n";
import { messageDate } from "../../lib/messageRuns";

/** Under a message its author changed since: that it was, and when on hover. */
export default function EditedMark({ at }: { at?: string | null }) {
  const { t } = useTranslation();
  if (!at) return null;
  return (
    <p
      className="text-2xs text-fg-subtle"
      title={messageDate(at)?.toLocaleString(currentLocale(), { dateStyle: "medium", timeStyle: "short" })}
      data-testid="message-edited"
    >
      {t("chat.message.edited")}
    </p>
  );
}
