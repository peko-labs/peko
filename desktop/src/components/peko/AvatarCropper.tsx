import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";

import { dataUrlOf } from "../../lib/cardDraft";

/** The side of a face handed to the engine. */
const FACE = { width: 256, height: 256 };
/** The room a picture is cropped in, on screen. */
const ROOM = { width: 320, height: 240 };
/** The largest base64 picture sent: one IPC packet carries at most 60 000 bytes. */
export const MAX_IMAGE_BASE64 = 56_000;
/** The largest base64 picture PekoHub keeps as it is sent (40 KB of bytes). */
export const HUB_IMAGE_BASE64 = 54_612;
/** The largest file read. */
const MAX_FILE_BYTES = 20 * 1024 * 1024;

/** A cropped picture: standard base64 for the engine, and a `data:` URL to show. */
export interface CroppedPicture {
  image: string;
  dataUrl: string;
}

/**
 * Encode `canvas` small enough to send: PNG when it fits, else JPEG (on
 * white) at the best quality that fits. `null` when nothing fits.
 */
export function encodeCanvas(canvas: HTMLCanvasElement, max = MAX_IMAGE_BASE64): CroppedPicture | null {
  const png = canvas.toDataURL("image/png");
  const base64 = (url: string) => url.slice(url.indexOf(",") + 1);
  if (png.startsWith("data:image/png") && base64(png).length <= max) {
    return { image: base64(png), dataUrl: png };
  }
  const white = document.createElement("canvas");
  white.width = canvas.width;
  white.height = canvas.height;
  const ctx = white.getContext("2d");
  if (!ctx) return null;
  ctx.fillStyle = "#ffffff";
  ctx.fillRect(0, 0, white.width, white.height);
  ctx.drawImage(canvas, 0, 0);
  for (const quality of [0.92, 0.85, 0.75, 0.65]) {
    const jpeg = white.toDataURL("image/jpeg", quality);
    if (jpeg.startsWith("data:image/jpeg") && base64(jpeg).length <= max) {
      return { image: base64(jpeg), dataUrl: jpeg };
    }
  }
  return null;
}

/**
 * Crop a picked file to a face, or to `size`: drag to move it, the slider
 * to zoom. The engine makes the picture from the result.
 */
export default function AvatarCropper({
  file,
  onDone,
  onCancel,
  maxBase64,
  size: out,
}: {
  file: File;
  onDone: (picture: CroppedPicture) => void;
  onCancel: () => void;
  /** The largest base64 picture the receiver keeps; the engine's packet limit by default. */
  maxBase64?: number;
  /** What it is cropped to; a round face without it. */
  size?: { width: number; height: number };
}) {
  const { t } = useTranslation();
  const { width: outW, height: outH } = out ?? FACE;
  const fit = Math.min(ROOM.width / outW, ROOM.height / outH);
  const viewW = Math.round(outW * fit);
  const viewH = Math.round(outH * fit);
  const [src, setSrc] = useState<string | null>(null);
  const [size, setSize] = useState<{ w: number; h: number } | null>(null);
  const [zoom, setZoom] = useState(1);
  const [offset, setOffset] = useState({ x: 0, y: 0 });
  const [error, setError] = useState<string | null>(null);
  const image = useRef<HTMLImageElement>(null);
  const drag = useRef<{ x: number; y: number; ox: number; oy: number } | null>(null);

  useEffect(() => {
    let gone = false;
    if (file.size > MAX_FILE_BYTES) {
      setError(t("peko.avatar.tooLarge"));
      return;
    }
    dataUrlOf(file).then(
      (url) => {
        if (!gone) setSrc(url);
      },
      () => {
        if (!gone) setError(t("peko.avatar.unreadable"));
      },
    );
    return () => {
      gone = true;
    };
  }, [file, t]);

  // The scale at zoom 1 just covers the view.
  const covers = (w: number, h: number) => Math.max(viewW / w, viewH / h);
  const base = size ? covers(size.w, size.h) : 1;
  const shown = size ? { w: size.w * base * zoom, h: size.h * base * zoom } : { w: viewW, h: viewH };
  const clamp = (x: number, y: number) => ({
    x: Math.min(0, Math.max(viewW - shown.w, x)),
    y: Math.min(0, Math.max(viewH - shown.h, y)),
  });

  function loaded() {
    const img = image.current;
    if (!img || !img.naturalWidth || !img.naturalHeight) {
      setError(t("peko.avatar.unreadable"));
      return;
    }
    const w = img.naturalWidth;
    const h = img.naturalHeight;
    const b = covers(w, h);
    setSize({ w, h });
    setOffset({ x: (viewW - w * b) / 2, y: (viewH - h * b) / 2 });
  }

  function zoomTo(next: number) {
    if (!size) return;
    // Keep the middle where it is.
    const ratio = next / zoom;
    const cx = viewW / 2 - offset.x;
    const cy = viewH / 2 - offset.y;
    const w = size.w * base * next;
    const h = size.h * base * next;
    setZoom(next);
    setOffset({
      x: Math.min(0, Math.max(viewW - w, viewW / 2 - cx * ratio)),
      y: Math.min(0, Math.max(viewH - h, viewH / 2 - cy * ratio)),
    });
  }

  function down(e: ReactPointerEvent) {
    drag.current = { x: e.clientX, y: e.clientY, ox: offset.x, oy: offset.y };
    (e.target as Element).setPointerCapture?.(e.pointerId);
  }
  function move(e: ReactPointerEvent) {
    const d = drag.current;
    if (!d) return;
    setOffset(clamp(d.ox + e.clientX - d.x, d.oy + e.clientY - d.y));
  }
  function up() {
    drag.current = null;
  }

  function use() {
    const img = image.current;
    if (!img || !size) return;
    const canvas = document.createElement("canvas");
    canvas.width = outW;
    canvas.height = outH;
    const ctx = canvas.getContext("2d");
    if (!ctx) {
      setError(t("peko.avatar.unreadable"));
      return;
    }
    const scale = base * zoom;
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(img, -offset.x / scale, -offset.y / scale, viewW / scale, viewH / scale, 0, 0, outW, outH);
    const picture = encodeCanvas(canvas, maxBase64);
    if (!picture) {
      setError(t("peko.avatar.tooDetailed"));
      return;
    }
    onDone(picture);
  }

  // On top of whatever dialog it was opened from.
  return createPortal(
    <div className="modal-backdrop z-[60]" data-testid="avatar-cropper">
      <div className="modal-panel w-full max-w-sm">
        <div className="modal-header">
          <h2 className="text-base font-semibold text-fg">{t("peko.avatar.cropTitle")}</h2>
        </div>
        <div className="space-y-3 p-4">
          {error ? (
            <p className="note-danger text-xs" data-testid="avatar-cropper-error">
              {error}
            </p>
          ) : (
            <>
              <div
                className={`relative mx-auto cursor-grab touch-none overflow-hidden bg-surface-sunken active:cursor-grabbing ${out ? "rounded-lg" : "rounded-full"}`}
                style={{ width: viewW, height: viewH }}
                onPointerDown={down}
                onPointerMove={move}
                onPointerUp={up}
                onPointerCancel={up}
              >
                {src && (
                  <img
                    ref={image}
                    src={src}
                    alt=""
                    draggable={false}
                    onLoad={loaded}
                    onError={() => setError(t("peko.avatar.unreadable"))}
                    className="absolute max-w-none select-none"
                    style={{ left: offset.x, top: offset.y, width: shown.w, height: shown.h }}
                  />
                )}
              </div>
              <label className="block">
                <span className="field-label mb-1 block">{t("peko.avatar.zoom")}</span>
                <input
                  type="range"
                  min={1}
                  max={4}
                  step={0.01}
                  value={zoom}
                  disabled={!size}
                  onChange={(e) => zoomTo(Number(e.target.value))}
                  className="w-full"
                />
              </label>
            </>
          )}
          <div className="flex justify-end gap-2">
            <button type="button" onClick={onCancel} className="btn-secondary">
              {t("common.cancel")}
            </button>
            {!error && (
              <button type="button" onClick={use} disabled={!size} className="btn-primary">
                {t("peko.avatar.use")}
              </button>
            )}
          </div>
        </div>
      </div>
    </div>,
    document.body,
  );
}
