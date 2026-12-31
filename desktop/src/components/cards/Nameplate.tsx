import { useCardPicture } from "../../hooks/useCards";
import { groundOf } from "../../lib/cards";
import type { CardLook } from "../../types";

/**
 * What a chat list's row wears for its nameplate: the picture at its right,
 * running out into its own colour under the words, and the theme they read
 * in. A plate that is mostly clear lies on the row as it is.
 */
export function useNameplate(look: CardLook | null, active: boolean) {
  const plate = useCardPicture(look?.pictures.nameplate);
  if (!look || !plate) return null;
  const ground = groundOf(look.bases.nameplate);
  const picture = `url("${plate}") right center / cover no-repeat`;
  const over = (part: number) => `color-mix(in srgb, ${ground?.color} ${part}%, transparent)`;
  return {
    className: `${ground?.theme ?? ""} text-fg ${active ? "ring-2 ring-inset ring-brand" : ""}`,
    style: {
      background: ground
        ? `linear-gradient(90deg, ${ground.color} 50%, ${over(60)}), ${picture}`
        : picture,
    },
  };
}
