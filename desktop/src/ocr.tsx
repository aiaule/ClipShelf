import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useEffect, useRef, useState, type PointerEvent } from 'react';
import './ocr.css';

type Point = { x: number; y: number };
type Drag = { id: number; start: Point; end: Point };
type Frame = { id: number; image: string };

export function OcrOverlay() {
  const [frame, setFrame] = useState<Frame>();
  const [drag, setDrag] = useState<Drag>();
  const surface = useRef<HTMLElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const active = useRef<number | null>(null);
  const imageUrl = useRef<string | null>(null);
  const pointer = useRef<Drag | null>(null);

  function reset() {
    active.current = null;
    pointer.current = null;
    if (imageUrl.current) URL.revokeObjectURL(imageUrl.current);
    imageUrl.current = null;
    setFrame(undefined);
    setDrag(undefined);
    canvas.current?.getContext('2d')?.clearRect(0, 0, canvas.current.width, canvas.current.height);
  }

  function cancel(failed = false) {
    const id = active.current;
    reset();
    if (id !== null) void invoke('ocr_cancel', { id, failed }).catch(console.error);
  }

  useEffect(() => {
    let mounted = true;
    async function load(id: number) {
      if (!mounted || active.current === id) return;
      reset();
      active.current = id;
      try {
        const bytes = await invoke<ArrayBuffer>('ocr_preview', { id });
        if (!mounted || active.current !== id) return;
        const image = URL.createObjectURL(new Blob([bytes], { type: 'image/jpeg' }));
        imageUrl.current = image;
        setFrame({ id, image });
      } catch (error) {
        if (active.current === id) { console.error(error); cancel(true); }
      }
    }
    const frameListener = listen<number>('ocr-frame', ({ payload }) => void load(payload));
    const dismissListener = listen<number>('ocr-dismissed', ({ payload }) => { if (mounted && active.current === payload) reset(); });
    void frameListener.then(() => invoke<number | null>('ocr_pending')).then(id => {
      if (id !== null) void load(id);
    }).catch(console.error);
    return () => {
      mounted = false;
      if (imageUrl.current) URL.revokeObjectURL(imageUrl.current);
      void frameListener.then(unlisten => unlisten()).catch(console.error);
      void dismissListener.then(unlisten => unlisten()).catch(console.error);
    };
  }, []);

  useEffect(() => {
    const layer = canvas.current;
    if (!layer) return;
    function paint() {
      if (!layer) return;
      const bounds = layer.getBoundingClientRect();
      const scale = window.devicePixelRatio;
      const width = Math.round(bounds.width * scale);
      const height = Math.round(bounds.height * scale);
      if (layer.width !== width) layer.width = width;
      if (layer.height !== height) layer.height = height;
      const context = layer.getContext('2d');
      if (!context) return;
      context.clearRect(0, 0, width, height);
      context.fillStyle = 'rgba(6, 13, 18, 0.52)';
      context.fillRect(0, 0, width, height);
      if (drag) {
        const left = Math.min(drag.start.x, drag.end.x) * width;
        const top = Math.min(drag.start.y, drag.end.y) * height;
        const selectedWidth = Math.abs(drag.start.x - drag.end.x) * width;
        const selectedHeight = Math.abs(drag.start.y - drag.end.y) * height;
        context.clearRect(left, top, selectedWidth, selectedHeight);
        context.strokeStyle = '#fff';
        context.lineWidth = scale;
        context.strokeRect(left, top, selectedWidth, selectedHeight);
      }
    }
    paint();
    const observer = new ResizeObserver(paint);
    observer.observe(layer);
    return () => observer.disconnect();
  }, [drag, frame]);

  function point(event: PointerEvent<HTMLElement>): Point {
    const bounds = event.currentTarget.getBoundingClientRect();
    const clamp = (value: number) => Math.min(1, Math.max(0, value));
    return { x: clamp((event.clientX - bounds.left) / bounds.width), y: clamp((event.clientY - bounds.top) / bounds.height) };
  }

  function finish(event: PointerEvent<HTMLElement>) {
    const current = pointer.current;
    const id = active.current;
    if (!current || current.id !== event.pointerId || id === null) return;
    const end = point(event);
    const { start } = current;
    reset();
    if (start.x === end.x || start.y === end.y) {
      void invoke('ocr_cancel', { id, failed: false }).catch(console.error);
      return;
    }
    const region = { left: Math.min(start.x, end.x), top: Math.min(start.y, end.y), right: Math.max(start.x, end.x), bottom: Math.max(start.y, end.y) };
    void invoke('ocr_finish', { id, region }).catch(console.error);
  }

  return <main className="ocr-overlay" ref={surface} tabIndex={-1} aria-label="框选取字" onKeyDown={event => {
    if (event.key === 'Escape') { event.preventDefault(); cancel(); }
  }} onContextMenu={event => event.preventDefault()} onPointerDown={event => {
    if (event.button !== 0 || pointer.current || !frame) return;
    const start = point(event);
    const next = { id: event.pointerId, start, end: start };
    event.currentTarget.setPointerCapture(event.pointerId);
    pointer.current = next;
    setDrag(next);
  }} onPointerMove={event => {
    if (pointer.current?.id === event.pointerId) {
      pointer.current = { ...pointer.current, end: point(event) };
      setDrag(pointer.current);
    }
  }} onPointerUp={finish} onPointerCancel={() => cancel()}>
    {frame && <img key={frame.id} className="ocr-frame" src={frame.image} alt="" draggable={false} onLoad={() => {
      if (active.current !== frame.id) return;
      surface.current?.focus();
      void invoke('ocr_show', { id: frame.id }).then(() => surface.current?.focus()).catch(error => { console.error(error); cancel(true); });
    }} onError={() => cancel(true)} />}
    <canvas className="ocr-mask" ref={canvas} />
    {frame && !drag && <div className="ocr-hint">拖动框选文字 <kbd>Esc</kbd> 取消</div>}
  </main>;
}
