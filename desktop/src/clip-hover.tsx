import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { CSSProperties, PointerEvent } from 'react';
import { useClipShelfTheme } from './history';
import './clip-hover.css';

export type HoverContent = { kind: 'text'; text: string } | { kind: 'image'; id: string; favorite: boolean; name: string };
type Preview = { token: number; content: HoverContent; maxWidth: number; maxHeight: number };

function logFailure(error: unknown) { console.error('Could not update clipboard preview', error); }

export function useClipHover(enabled: boolean) {
  const pending = useRef<{ key: string; card: HTMLElement; timer: number; sent: boolean }>(undefined);
  const clear = useCallback(() => {
    const request = pending.current;
    if (!request) return;
    window.clearTimeout(request.timer);
    pending.current = undefined;
    if (request.sent) void invoke('hide_clip_hover').catch(logFailure);
  }, []);

  useEffect(() => {
    if (!enabled) { clear(); return; }
    window.addEventListener('blur', clear);
    return () => { window.removeEventListener('blur', clear); clear(); };
  }, [clear, enabled]);

  useLayoutEffect(() => {
    if (pending.current && !pending.current.card.isConnected) clear();
  });

  function point(event: PointerEvent<HTMLElement>, key: string, content: HoverContent) {
    if (!enabled || event.pointerType !== 'mouse' || !isTauri() || pending.current?.key === key) return;
    clear();
    const card = event.currentTarget;
    const timer = window.setTimeout(() => {
      const request = pending.current;
      if (request?.timer !== timer) return;
      if (!card.isConnected || !card.matches(':hover')) { clear(); return; }
      request.sent = true;
      void invoke('show_clip_hover', { anchorTop: card.getBoundingClientRect().top, content }).catch(logFailure);
    }, 150);
    pending.current = { key, card, timer, sent: false };
  }

  return { point, clear };
}

export function ClipHoverWindow() {
  useClipShelfTheme();
  const [preview, setPreview] = useState<Preview | null>(null);
  const [image, setImage] = useState<{ token: number; url: string | null }>();
  const panel = useRef<HTMLElement>(null);

  useEffect(() => {
    let disposed = false;
    let revision = 0;
    let stop: (() => void) | undefined;
    const refresh = () => {
      const ticket = ++revision;
      void invoke<Preview | null>('clip_hover_content').then((value) => {
        if (!disposed && ticket === revision) setPreview(value);
      }).catch(logFailure);
    };
    void listen('clip-hover-changed', refresh).then((unlisten) => {
      if (disposed) unlisten();
      else { stop = unlisten; refresh(); }
    }).catch(logFailure);
    return () => { disposed = true; stop?.(); };
  }, []);

  useEffect(() => {
    if (!preview || preview.content.kind !== 'image') return;
    let disposed = false;
    const { id, favorite } = preview.content;
    void invoke<string>(favorite ? 'image_favorite_preview' : 'history_image_preview', { id }).then((data) => {
      if (!disposed) setImage({ token: preview.token, url: `data:image/png;base64,${data}` });
    }).catch(() => { if (!disposed) setImage({ token: preview.token, url: null }); });
    return () => { disposed = true; };
  }, [preview]);

  const present = useCallback(() => {
    if (!panel.current || !preview) return;
    const { width, height } = panel.current.getBoundingClientRect();
    void invoke('present_clip_hover', { token: preview.token, width: Math.ceil(width), height: Math.ceil(height) }).catch(logFailure);
  }, [preview]);

  const currentImage = image?.token === preview?.token ? image : undefined;
  useLayoutEffect(() => {
    if (preview?.content.kind === 'text' || currentImage?.url === null) present();
  }, [currentImage, present, preview]);

  if (!preview) return null;
  const bounds = { '--preview-width': `${preview.maxWidth}px`, '--preview-height': `${preview.maxHeight}px` } as CSSProperties;
  return <aside key={preview.token} ref={panel} className="clip-hover-panel" aria-label="剪贴板预览" style={bounds}>
    {preview.content.kind === 'text' ? <pre>{preview.content.text}</pre> : currentImage?.url
      ? <img src={currentImage.url} alt={preview.content.name} onLoad={present} onError={() => setImage({ token: preview.token, url: null })} />
      : currentImage && <span>无法显示图片</span>}
  </aside>;
}
