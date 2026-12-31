import { useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Ban, Loader2, Palette, Plus, RotateCcw, Upload, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useCardPicture } from "../../hooks/useCards";
import { myCardGet, myCardSet, type MyCardOf } from "../../lib/api";
import {
  CARD_CROPS,
  LINKS_MAX,
  NO_CHANGE,
  STATUS_MAX,
  changeOf,
  dataUrlOf,
  isChanged,
  lookOf,
  readyPictures,
  wholeLink,
  withBase,
  withPicture,
  withWords,
  type CardPicture,
  type PickedPicture,
} from "../../lib/cardDraft";
import { CARDS_KEY, NAME_FONTS, nameFont } from "../../lib/cards";
import type { CardLook } from "../../types";
import AvatarCropper from "../peko/AvatarCropper";
import CardPreview from "./CardPreview";

/** The largest file the engine reads. */
const FILE_MAX_BYTES = 20 * 1024 * 1024;
/** How a link begins. */
const WEB = "https://";
const COLORS = ["#e8743b", "#d9486e", "#a855c7", "#5b6ee1", "#1f8fc4", "#008880", "#5b8a17", "#b7860b"];

const messageOf = (error: unknown) => (error instanceof Error ? error.message : String(error));

interface Props {
  of: MyCardOf;
  name: string;
  handle?: string | null;
  bio?: string | null;
  face: (size: "md" | "lg" | "card", frame: string | null) => ReactNode;
  onClose: () => void;
}

/** The button that opens the editor. */
export function DecorateCard(props: Omit<Props, "onClose">) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)} className="btn-secondary btn-sm" data-testid="decorate-card">
        <Palette className="h-3.5 w-3.5" aria-hidden="true" />
        {t("hub.editor.open")}
      </button>
      {open && <CardEditor {...props} onClose={() => setOpen(false)} />}
    </>
  );
}

/**
 * Decorate a card by hand: yours, a peko's of yours or a community's you
 * own (runtime ADR-167). The card is shown as it would be, and changes for
 * everyone at once on Save.
 */
export default function CardEditor({
  of,
  name,
  handle,
  bio,
  face,
  onClose,
}: Props) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const mine = useQuery({
    queryKey: ["my-card", of.peko ?? null, of.community ?? null],
    queryFn: () => myCardGet(of),
    // Another computer, or a peko, may have changed it: what is saved is always the newest.
    gcTime: 0,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
    retry: false,
  });
  const saved = mine.data?.card ?? null;
  const [draft, setDraft] = useState(NO_CHANGE);
  const [plays, setPlays] = useState(0);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const look = lookOf(saved, draft);
  const yours = !of.peko && !of.community;
  const title = yours ? t("hub.editor.title") : t("hub.editor.titleOf", { name });

  const say = (words: Parameters<typeof withWords>[2]) => setDraft((was) => withWords(saved, was, words));
  const put = (part: CardPicture, picture: PickedPicture | null | undefined) => {
    setError(null);
    setDraft((was) => withPicture(saved, was, part, picture));
    if (!picture || picture.base !== undefined) return;
    // The colour behind the words follows, once it is known.
    withBase(part, picture).then(
      (known) => setDraft((was) => (was.pictures[part] === picture ? withPicture(saved, was, part, known) : was)),
      () => undefined,
    );
  };

  async function save() {
    setSaving(true);
    setError(null);
    try {
      const { fields, files } = await changeOf(draft);
      await myCardSet(of, fields, files);
      await Promise.all(
        (of.community ? [["community"], ["community-directory"], ["joined-communities"]] : [CARDS_KEY]).map((queryKey) =>
          qc.invalidateQueries({ queryKey }),
        ),
      );
      onClose();
    } catch (e) {
      setError(messageOf(e));
      setSaving(false);
    }
  }

  const part = (which: CardPicture, hint?: string) => (
    <PictureField part={which} look={look} draft={draft.pictures[which]} hint={hint} disabled={saving} onPick={(p) => put(which, p)} />
  );

  // On top of whatever dialog it was opened from.
  return createPortal(
    <div className="modal-backdrop z-[60]" data-testid="card-editor">
      <div role="dialog" aria-label={title} className="modal-panel flex max-h-[88vh] w-full max-w-4xl flex-col">
        <div className="modal-header shrink-0 justify-between">
          <h2 className="truncate text-lg font-semibold text-fg">{title}</h2>
          <button onClick={onClose} className="btn-icon -mr-1.5" aria-label={t("common.close")} title={t("common.close")}>
            <X className="h-4 w-4" />
          </button>
        </div>

        {mine.isPending ? (
          <div className="flex flex-1 justify-center p-16">
            <Loader2 className="h-5 w-5 animate-spin text-fg-subtle" aria-label={t("common.loading")} />
          </div>
        ) : mine.error ? (
          <div className="flex flex-col items-start gap-3 p-5">
            <p role="alert" className="note-danger px-3 py-2 text-xs">
              {messageOf(mine.error)}
            </p>
            <button type="button" className="btn-secondary btn-sm" onClick={() => void mine.refetch()}>
              {t("common.retry")}
            </button>
          </div>
        ) : (
          <div className="flex min-h-0 flex-1 flex-col overflow-y-auto md:flex-row md:overflow-hidden">
            <div className="shrink-0 border-line bg-surface-raised p-5 md:w-[22.5rem] md:overflow-y-auto md:border-r">
              <CardPreview
                key={plays}
                look={{ ...look, links: look.links.map(wholeLink) }}
                face={face}
                name={name}
                handle={handle}
                bio={bio}
                inList={t(of.community ? "chat.card.inCommunity" : "chat.card.inList")}
              />
              {look.pictures.effect && (
                <button type="button" className="btn-ghost btn-sm mt-2" onClick={() => setPlays((n) => n + 1)}>
                  <RotateCcw className="h-3.5 w-3.5" aria-hidden="true" />
                  {t("hub.editor.playAgain")}
                </button>
              )}
              {mine.data.held && <p className="note-danger mt-3 text-xs">{t("hub.editor.held")}</p>}
            </div>

            <div className="min-w-0 flex-1 space-y-6 p-5 text-sm md:overflow-y-auto">
              <Words look={look} disabled={saving} onChange={say} />
              {part("banner")}
              {part("background")}
              {part("frame", t("hub.editor.frameHint"))}
              {part("effect", t("hub.editor.effectHint"))}
              {part("nameplate", of.community ? undefined : t("hub.editor.nameplateHint"))}
              <Pages look={look} disabled={saving} onChange={say} />
            </div>
          </div>
        )}

        <div className="modal-footer shrink-0 flex-wrap">
          {error && (
            <p role="alert" className="note-danger mr-auto min-w-0 px-3 py-2 text-xs" data-testid="card-editor-error">
              {t("hub.editor.saveFailed", { error })}
            </p>
          )}
          <button onClick={onClose} disabled={saving} className="btn-secondary">
            {t("common.cancel")}
          </button>
          <button onClick={() => void save()} disabled={saving || !isChanged(draft)} className="btn-primary">
            {saving && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
            {t(saving ? "common.saving" : "common.save")}
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}

type WordsProps = { look: CardLook; disabled: boolean; onChange: (words: Partial<CardLook>) => void };

/** The name's colour and lettering, the status and the links. */
function Words({ look, disabled, onChange }: WordsProps) {
  const { t } = useTranslation();
  const own = look.nameColor && !COLORS.includes(look.nameColor) ? look.nameColor : null;
  const ring = "ring-2 ring-brand ring-offset-2 ring-offset-surface-card";
  // One empty field to begin with, or to go on.
  const links = look.links.length > 0 ? look.links : [""];
  const setLink = (at: number, link: string | null) => {
    const now = link === null ? links.filter((_, i) => i !== at) : links.map((was, i) => (i === at ? link : was));
    onChange({ links: now.some(Boolean) ? now : [] });
  };
  return (
    <>
      <div role="group" aria-label={t("hub.editor.color")}>
        <span className="field-label mb-2 block">{t("hub.editor.color")}</span>
        <div className="flex flex-wrap items-center gap-2.5">
          <button
            type="button"
            disabled={disabled}
            aria-pressed={!look.nameColor}
            aria-label={t("hub.editor.none")}
            title={t("hub.editor.none")}
            onClick={() => onChange({ nameColor: null })}
            className={`flex h-7 w-7 items-center justify-center rounded-full border border-line text-fg-muted ${look.nameColor ? "" : ring}`}
          >
            <Ban className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
          {COLORS.map((color) => (
            <button
              key={color}
              type="button"
              disabled={disabled}
              aria-pressed={look.nameColor === color}
              aria-label={color}
              title={color}
              onClick={() => onChange({ nameColor: color })}
              className={`h-7 w-7 rounded-full ${look.nameColor === color ? ring : ""}`}
              style={{ backgroundColor: color }}
            />
          ))}
          <label
            className={`relative flex h-7 w-7 cursor-pointer items-center justify-center overflow-hidden rounded-full border border-dashed border-line-strong text-fg-muted ${own ? ring : ""}`}
            style={own ? { backgroundColor: own } : undefined}
            title={t("hub.editor.ownColor")}
          >
            {!own && <Plus className="h-3.5 w-3.5" aria-hidden="true" />}
            <input
              type="color"
              disabled={disabled}
              value={look.nameColor ?? "#008880"}
              aria-label={t("hub.editor.ownColor")}
              onChange={(e) => onChange({ nameColor: e.target.value.toLowerCase() })}
              className="absolute inset-0 h-full w-full cursor-pointer opacity-0"
            />
          </label>
        </div>
      </div>

      <div>
        <label htmlFor="card-font" className="field-label mb-1.5 block">
          {t("hub.editor.font")}
        </label>
        <div className="flex flex-wrap gap-1.5" id="card-font" role="group" aria-label={t("hub.editor.font")}>
          {[null, ...NAME_FONTS].map((id) => {
            const font = nameFont(id);
            return (
              <button
                key={id ?? ""}
                type="button"
                disabled={disabled}
                aria-pressed={look.nameFont === id}
                onClick={() => onChange({ nameFont: id })}
                className={`rounded-lg border px-2.5 py-1 text-sm text-fg ${look.nameFont === id ? "border-brand bg-brand-soft" : "border-line hover:bg-surface-sunken"}`}
                style={font ? { fontFamily: `"${font.family}", var(--font-sans)`, fontWeight: font.weight ?? 700 } : undefined}
              >
                {font ? font.family.replace(" Variable", "") : t("hub.editor.none")}
              </button>
            );
          })}
        </div>
      </div>

      <div>
        <label htmlFor="card-status" className="field-label mb-1.5 block">
          {t("hub.editor.status")}
        </label>
        <input
          id="card-status"
          value={look.status ?? ""}
          maxLength={STATUS_MAX}
          disabled={disabled}
          placeholder={t("hub.editor.statusPlaceholder")}
          onChange={(e) => onChange({ status: e.target.value || null })}
          autoComplete="off"
          className="input"
        />
      </div>

      <div role="group" aria-label={t("hub.editor.links")}>
        <span className="field-label mb-1.5 block">{t("hub.editor.links")}</span>
        <div className="space-y-2">
          {links.map((link, at) => (
            // eslint-disable-next-line react/no-array-index-key -- a link has no other name while it is typed
            <div key={at} className="flex gap-1">
              <input
                value={link}
                disabled={disabled}
                aria-label={t("hub.editor.links")}
                placeholder={WEB}
                onChange={(e) => setLink(at, e.target.value)}
                autoComplete="off"
                spellCheck={false}
                className="input"
              />
              {(links.length > 1 || link) && (
                <button
                  type="button"
                  disabled={disabled}
                  onClick={() => setLink(at, null)}
                  className="btn-icon"
                  aria-label={t("common.remove")}
                  title={t("common.remove")}
                >
                  <X className="h-4 w-4" />
                </button>
              )}
            </div>
          ))}
          {links.length < LINKS_MAX && links.every((link) => link.trim()) && (
            <button type="button" disabled={disabled} className="btn-ghost btn-sm" onClick={() => onChange({ links: [...links, ""] })}>
              <Plus className="h-3.5 w-3.5" aria-hidden="true" />
              {t("hub.editor.addLink")}
            </button>
          )}
        </div>
      </div>
    </>
  );
}

/** What the card opens. For the few who may put pages online yet, so it is folded away. */
function Pages({ look, disabled, onChange }: WordsProps) {
  const { t } = useTranslation();
  const [open] = useState(!!look.page || !!look.widget);
  return (
    <details open={open}>
      <summary className="cursor-pointer text-sm text-fg-muted">{t("hub.editor.pages")}</summary>
      <p className="field-hint mt-2">{t("hub.editor.pagesHint")}</p>
      {(["page", "widget"] as const).map((key) => (
        <label key={key} className="mt-3 block">
          <span className="field-label mb-1.5 block">{t(`hub.card.parts.${key}`)}</span>
          <input
            value={look[key] ?? ""}
            disabled={disabled}
            placeholder={WEB}
            onChange={(e) => onChange({ [key]: e.target.value || null })}
            autoComplete="off"
            spellCheck={false}
            className="input"
          />
        </label>
      ))}
    </details>
  );
}

const TILE: Record<CardPicture, string> = {
  banner: "h-14 w-35",
  background: "h-24 w-18",
  frame: "h-16 w-16",
  effect: "h-24 w-18",
  nameplate: "h-9 w-48",
};
/** Those that may be a drawing, or move: the engine fits them whole. */
const WHOLE = "image/png,image/webp,image/gif,image/svg+xml";

/** One picture of the card: none, one of your own, or a ready-made one. */
function PictureField({
  part,
  look,
  draft,
  hint,
  disabled,
  onPick,
}: {
  part: CardPicture;
  look: CardLook;
  /** What was picked here and is not saved yet. */
  draft: PickedPicture | null | undefined;
  hint?: string;
  disabled: boolean;
  onPick: (picture: PickedPicture | null | undefined) => void;
}) {
  const { t } = useTranslation();
  const input = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const crop = CARD_CROPS[part];
  const has = !!look.pictures[part];
  const isOwn = has && !draft?.name;
  const own = useCardPicture(isOwn ? look.pictures[part] : undefined);
  const label = t(`hub.editor.${part}`);
  // What was there comes back once something else was tried.
  const [before, setBefore] = useState<{ src: string; draft: PickedPicture | undefined } | null>(null);
  useEffect(() => {
    if (own) setBefore({ src: own, draft: draft ?? undefined });
  }, [own, draft]);
  const shownOwn = own ?? before?.src ?? null;

  function picked(chosen: File) {
    setProblem(null);
    if (chosen.size > FILE_MAX_BYTES) return setProblem(t("peko.avatar.tooLarge"));
    if (crop) return setFile(chosen);
    dataUrlOf(chosen).then(
      (src) => onPick({ src }),
      () => setProblem(t("peko.avatar.unreadable")),
    );
  }

  const tile = (on: boolean) =>
    `relative flex shrink-0 items-center justify-center overflow-hidden rounded-lg border text-fg-muted transition-colors ${TILE[part]} ${on ? "border-brand ring-2 ring-brand" : "border-line hover:border-line-strong"}`;
  const image = (src: string) => (
    <>
      {part === "frame" && <span className="absolute inset-[16%] rounded-full bg-surface-sunken" />}
      <img src={src} alt="" draggable={false} className={`relative h-full w-full ${crop ? "object-cover" : "object-contain"}`} />
    </>
  );
  return (
    <div role="group" aria-label={label} data-testid={`edit-${part}`}>
      <span className="field-label block">{label}</span>
      {hint && <p className="field-hint mt-0.5">{hint}</p>}
      <div className="mt-2 flex flex-wrap gap-2">
        <button
          type="button"
          disabled={disabled}
          aria-pressed={!has}
          aria-label={t("hub.editor.none")}
          title={t("hub.editor.none")}
          onClick={() => onPick(null)}
          className={tile(!has)}
        >
          <Ban className="h-4 w-4" aria-hidden="true" />
        </button>
        {shownOwn && (
          <button
            type="button"
            disabled={disabled}
            aria-pressed={isOwn}
            aria-label={t("hub.editor.current")}
            title={t("hub.editor.current")}
            onClick={() => !isOwn && onPick(before?.draft)}
            className={tile(isOwn)}
          >
            {image(shownOwn)}
          </button>
        )}
        {readyPictures(part).map((ready) => (
          <button
            key={ready.name}
            type="button"
            disabled={disabled}
            aria-pressed={draft?.name === ready.name}
            aria-label={t(`hub.editor.ready.${ready.name}`)}
            title={t(`hub.editor.ready.${ready.name}`)}
            onClick={() => onPick(ready)}
            className={tile(draft?.name === ready.name)}
          >
            {image(ready.still ?? ready.src)}
          </button>
        ))}
        <button
          type="button"
          disabled={disabled}
          aria-label={t("hub.editor.upload")}
          title={t("hub.editor.upload")}
          onClick={() => input.current?.click()}
          className={`${tile(false)} border-dashed`}
        >
          <Upload className="h-4 w-4" aria-hidden="true" />
        </button>
        <input
          ref={input}
          type="file"
          accept={crop ? "image/png,image/jpeg,image/webp,image/gif" : WHOLE}
          className="sr-only"
          tabIndex={-1}
          aria-hidden="true"
          data-testid={`edit-${part}-file`}
          onChange={(e) => {
            const chosen = e.target.files?.[0];
            e.target.value = "";
            if (chosen) picked(chosen);
          }}
        />
      </div>
      {problem && <p className="mt-1.5 text-xs text-danger">{problem}</p>}
      {file && crop && (
        <AvatarCropper
          file={file}
          size={crop}
          maxBase64={FILE_MAX_BYTES}
          onCancel={() => setFile(null)}
          onDone={(picture) => {
            setFile(null);
            onPick({ src: picture.dataUrl });
          }}
        />
      )}
    </div>
  );
}
