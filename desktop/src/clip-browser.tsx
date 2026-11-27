import { invoke } from '@tauri-apps/api/core';
import { ArrowUpRight, Copy, FileText, ImageIcon, Link2, Pencil, Pin, Star, Trash2 } from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { FormEvent, KeyboardEvent, RefObject } from 'react';
import { useClipHover } from './clip-hover';
import type { HoverContent } from './clip-hover';
import { BookmarkIcon, deviceOnly, favoriteTypes, VisibilityField } from './favorites';
import type { FavoriteKind, Visibility } from './favorites';
import './clip-browser.css';

export type ImageMeta = { imageBytes: number | null; imageWidth: number | null; imageHeight: number | null };
export type FavoriteImage = ImageMeta & { id: string; name: string; recordedAt: string; pinned: boolean; visibility?: Visibility };
export type ClipCard = ImageMeta & {
  id: string; source: 'history' | 'inbox' | 'favorite' | FavoriteKind; body: string; title?: string;
  recordedAt?: string | null; detail?: string; pinned?: boolean; saved?: boolean;
  visibility?: Visibility;
  iconUrl?: string;
};
export const emptyImage: ImageMeta = { imageBytes: null, imageWidth: null, imageHeight: null };
export const clipKey = (card: ClipCard) => `${card.source}-${card.id}`;
const digits = '1234567890';
const modifier = /Mac/i.test(navigator.platform) ? '⌥' : 'Alt';
const shortcutLabel = (digit: string) => modifier === '⌥' ? `⌥${digit}` : `Alt + ${digit}`;
export const shortcutRange = `${shortcutLabel('1')} 至 ${shortcutLabel('0')}`;
const textError = (failure: unknown) => failure instanceof Error ? failure.message : String(failure);

export function timeLabel(value?: string | null) {
  return value ? new Date(value).toLocaleString('zh-CN', { year: 'numeric', month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '时间未知';
}

export function imageName(date: string, name?: string | null) {
  if (name) return name;
  const time = new Date(date);
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${time.getFullYear()}${pad(time.getMonth() + 1)}${pad(time.getDate())}-${pad(time.getHours())}${pad(time.getMinutes())}${pad(time.getSeconds())}.png`;
}

export function favoriteCard(image: FavoriteImage): ClipCard {
  return { ...image, source: 'favorite', body: '', title: image.name, saved: true, detail: image.visibility === 'device' ? '收藏图片 · 仅本机可见' : '收藏图片' };
}

export function cardAction(card?: ClipCard) {
  if (card && (card.source === 'bookmark' || deviceOnly(card.source))) return favoriteTypes[card.source as FavoriteKind].action;
  return '复制';
}

export function linkAddress(text: string) {
  const address = text.trim();
  if (!/^https?:\/\/\S+$/i.test(address)) return;
  try { if (new URL(address).hostname) return address; } catch { return; }
}

export function isSavedClip(body: string, items: { kind: string; text: string; url: string }[]) {
  const url = linkAddress(body);
  return items.some((item) => url ? item.kind === 'bookmark' && item.url === url : item.kind === 'note' && item.text === body);
}

const graphemes = new Intl.Segmenter('zh', { granularity: 'grapheme' });
function contentInfo(card: ClipCard) {
  if (card.imageBytes === null) {
    let count = 0;
    for (const part of graphemes.segment(card.body)) count += part.segment === '\r\n' ? 2 : 1;
    return `${count} 字符`;
  }
  const bytes = card.imageBytes;
  const size = bytes < 1024 ? `${bytes} B` : bytes < 1024 * 1024 ? `${(bytes / 1024).toFixed(2)} KB` : `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${card.imageWidth && card.imageHeight ? `${card.imageWidth} × ${card.imageHeight} · ` : ''}${size}`;
}

function ClipInfo({ card }: { card: ClipCard }) {
  const { body, imageBytes, imageWidth, imageHeight } = card;
  return <span>{useMemo(() => contentInfo(card), [body, imageBytes, imageWidth, imageHeight])}</span>;
}

export function ClipPicture({ id, favorite = false, thumbnail = true, name = '剪贴板图片' }: { id: string; favorite?: boolean; thumbnail?: boolean; name?: string }) {
  const element = useRef<HTMLSpanElement>(null);
  const [source, setSource] = useState('');
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let disposed = false;
    if (!element.current) return;
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) return;
      observer.disconnect();
      void invoke<string>(favorite ? 'image_favorite_preview' : 'history_image_preview', { id, thumbnail }).then((data) => {
        if (!disposed) setSource(`data:image/png;base64,${data}`);
      }).catch(() => { if (!disposed) setFailed(true); });
    });
    observer.observe(element.current);
    return () => { disposed = true; observer.disconnect(); };
  }, [id, favorite, thumbnail]);
  return <span ref={element} className={`clip-picture${thumbnail ? '' : ' full'}`}>{source && !failed
    ? <img src={source} alt={name} onError={() => setFailed(true)} />
    : <span><ImageIcon size={15} />{failed ? '无法显示图片' : '正在载入图片'}</span>}</span>;
}

export function useClipBrowser(cards: ClipCard[], field: RefObject<HTMLInputElement | null>, { refresh, afterCopy, close, expand, visible = true }: {
  refresh: () => void; afterCopy?: () => void | Promise<void>; close?: () => void; expand?: () => void; visible?: boolean;
}) {
  const [selected, setSelected] = useState<string>();
  const [dialog, setDialog] = useState<{ card: ClipCard; mode: 'edit' | 'remove'; value: string; visibility?: Visibility }>();
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const busyLock = useRef(false);
  const focusWhenReady = useRef(false);
  const list = useRef<HTMLDivElement>(null);
  const listId = useId();
  const hover = useClipHover(visible && !dialog);
  const active = visible ? cards.find((card) => clipKey(card) === selected) ?? cards[0] : undefined;
  const activeKey = active && clipKey(active);
  useEffect(() => {
    if (selected === activeKey && activeKey) list.current?.querySelector('[data-active=true]')?.scrollIntoView({ block: 'nearest' });
    if (activeKey && focusWhenReady.current) {
      focusWhenReady.current = false;
      if (document.activeElement === field.current) list.current?.focus({ preventScroll: true });
    }
  }, [activeKey, field, selected]);
  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(''), 2100);
    return () => window.clearTimeout(timer);
  }, [notice]);

  function reset() { hover.clear(); focusWhenReady.current = false; setSelected(undefined); setDialog(undefined); setError(''); setNotice(''); }
  function select(card: ClipCard) { setSelected(clipKey(card)); list.current?.focus({ preventScroll: true }); }
  function dismiss() { setDialog(undefined); setError(''); list.current?.focus({ preventScroll: true }); }

  async function run(action: () => Promise<void>) {
    if (busyLock.current) return;
    busyLock.current = true; setBusy(true); setError(''); setNotice('');
    try { await action(); }
    catch (failure) { setError(textError(failure)); }
    finally { busyLock.current = false; setBusy(false); }
  }

  function activate(card: ClipCard, copyOnly = false) {
    hover.clear();
    void run(async () => {
      if (card.source === 'bookmark' && !copyOnly) await invoke('open_bookmark', { url: card.body });
      else if (deviceOnly(card.source)) await invoke('open_favorite', { id: card.id });
      else {
        if (card.source === 'history') await invoke('history_copy', { id: card.id });
        else if (card.source === 'favorite') await invoke('image_favorite_copy', { id: card.id });
        else await invoke('copy_text', { text: card.body });
        setNotice('已复制到系统剪贴板');
      }
      await afterCopy?.();
    });
  }

  function pin(card: ClipCard) {
    void run(async () => {
      const payload = { id: card.id, pinned: !card.pinned };
      if (card.source === 'inbox') await invoke('update_inbox_local', { ...payload, action: 'pin' });
      else await invoke(card.source === 'favorite' ? 'image_favorite_pin' : 'history_pin', payload);
      refresh();
    });
  }

  function favorite(card: ClipCard) {
    if (card.source === 'favorite' || card.saved) return;
    void run(async () => {
      if (card.imageBytes !== null) await invoke('image_favorite', { id: card.id, name: card.title });
      else {
        const url = linkAddress(card.body);
        const title = url ? new URL(url).hostname : '';
        await invoke('save_item', { id: null, version: 0, item: { kind: url ? 'bookmark' : 'note', title, text: url ? '' : card.body, url: url ?? '', tags: [] } });
      }
      setNotice('已收藏'); refresh();
    });
  }

  function openDialog(card: ClipCard, mode: 'edit' | 'remove') {
    hover.clear();
    setSelected(clipKey(card)); setError('');
    setDialog({ card, mode, value: card.imageBytes !== null ? card.title ?? '' : card.body, visibility: card.visibility ?? 'shared' });
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!dialog) return;
    const { card, value, mode, visibility } = dialog;
    void run(async () => {
      if (mode === 'remove') {
        if (card.source === 'inbox') await invoke('update_inbox_local', { id: card.id, action: 'remove' });
        else await invoke(card.source === 'favorite' ? 'image_favorite_remove' : 'history_remove', { id: card.id });
      } else if (card.imageBytes !== null) {
        if (card.source === 'favorite') await invoke('image_favorite_rename', { id: card.id, name: value,
          visibility: visibility === (card.visibility ?? 'shared') ? null : visibility });
        else await invoke('history_rename_image', { id: card.id, name: value });
      } else if (card.source === 'inbox') await invoke('update_inbox_local', { id: card.id, action: 'edit', text: value });
      else await invoke('history_edit_text', { id: card.id, text: value });
      dismiss(); refresh(); setNotice(mode === 'remove' ? '已删除' : '已保存');
    });
  }

  function onKeyDown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.nativeEvent.isComposing || event.keyCode === 229 || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (event.target instanceof HTMLElement && event.target.closest('dialog[open]')) return;
    const fromField = event.target === field.current;
    const fromList = event.target === list.current || event.target instanceof HTMLElement && event.target.dataset.clipSelect === 'true';
    if (event.altKey) {
      if (dialog || !visible || !(fromField || fromList) || !/^Digit[0-9]$/.test(event.code)) return;
      const card = cards[digits.indexOf(event.code.slice(-1))];
      if (!card) return;
      event.preventDefault();
      if (!event.repeat) { setSelected(clipKey(card)); activate(card); }
      return;
    }
    if (event.key === 'Escape' && (dialog || close)) { event.preventDefault(); if (dialog) dismiss(); else close?.(); return; }
    if (dialog) return;
    if (!fromField && !fromList) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      if (!cards.length && visible) return;
      event.preventDefault();
      if (!visible) expand?.();
      if (!cards.length) { focusWhenReady.current = true; return; }
      const index = active ? cards.indexOf(active) : -1;
      const next = fromField || index < 0 ? Math.max(index, 0) : (index + (event.key === 'ArrowDown' ? 1 : -1) + cards.length) % cards.length;
      setSelected(clipKey(cards[next]));
      if (list.current) list.current.focus({ preventScroll: true });
      else requestAnimationFrame(() => list.current?.focus({ preventScroll: true }));
    } else if (event.key === 'Enter' && active) {
      event.preventDefault(); if (!event.repeat) activate(active);
    }
  }

  function render(groups: { name?: string; cards: ClipCard[] }[]) {
    if (!visible) return null;
    const hints = new Map(cards.slice(0, digits.length).map((card, index) => [clipKey(card), digits[index]]));
    return <>
      {cards.length > 0 && <div className="clip-browser">
        <div className="clip-browser-list" aria-label="结果列表" id={listId} tabIndex={0} ref={list} onScroll={hover.clear}>
          {groups.map(({ name, cards: group }, groupIndex) => group.length > 0 && <section key={name ?? groupIndex} className="clip-card-group" aria-label={name}>
            {name && <h2>{name}<small>{group.length}</small></h2>}
            {group.map((card) => {
              const key = clipKey(card);
              const assigned = hints.get(key);
              const image = card.imageBytes !== null;
              const bookmark = card.source === 'bookmark';
              const type = card.source in favoriteTypes ? favoriteTypes[card.source as FavoriteKind] : undefined;
              const name = card.title || card.body;
              const Icon = type?.icon ?? (image ? ImageIcon : linkAddress(card.body) ? Link2 : FileText);
              const preview: HoverContent = image ? { kind: 'image', id: card.id, favorite: card.source === 'favorite', name }
                : { kind: 'text', text: card.body };
              return <article className="clip-card" key={key} id={key} data-active={key === activeKey}
                onPointerEnter={(event) => hover.point(event, key, preview)} onPointerMove={(event) => hover.point(event, key, preview)} onPointerLeave={hover.clear}>
                <header><span className="clip-card-time">{bookmark ? <BookmarkIcon url={card.iconUrl} page={card.body} size={13} /> : <Icon size={13} />}{type?.name ?? timeLabel(card.recordedAt)}</span><span className="clip-card-tools">
                  {!deviceOnly(card.source) && <button className="icon" type="button" aria-label={bookmark ? '复制网址' : image ? '复制图片' : '复制文本'} title={bookmark ? '复制网址' : '复制'} disabled={busy} onClick={() => activate(card, true)}><Copy size={14} /></button>}
                  {type ? card.source !== 'note' && <button className="icon" type="button" aria-label={type.action} title={type.action} disabled={busy} onClick={() => activate(card)}><ArrowUpRight size={15} /></button> : <>
                    <button className="icon" type="button" aria-label="编辑" title={image ? '编辑图片名称' : '编辑文字'} disabled={busy} onClick={() => openDialog(card, 'edit')}><Pencil size={14} /></button>
                    <button className="icon" type="button" aria-pressed={!!card.pinned} aria-label={card.pinned ? '取消置顶' : '置顶'} title={card.pinned ? '取消置顶' : '置顶'} disabled={busy} onClick={() => pin(card)}><Pin size={14} /></button>
                    <button className="icon" type="button" aria-label={card.saved ? '已收藏' : '收藏'} title={card.saved ? '已收藏' : '收藏'} disabled={busy || card.saved} data-saved={card.saved} onClick={() => favorite(card)}><Star size={14} /></button>
                    <button className="icon danger" type="button" aria-label="删除" title={card.source === 'favorite' ? '删除收藏' : '仅从本机删除'} disabled={busy} onClick={() => openDialog(card, 'remove')}><Trash2 size={14} /></button>
                  </>}{assigned && <kbd title={`${shortcutLabel(assigned)} ${cardAction(card)}`}>{shortcutLabel(assigned)}</kbd>}
                </span></header>
                <button className="clip-card-select" type="button" data-clip-select="true" aria-current={key === activeKey ? 'true' : undefined}
                  aria-label={`预览 ${name.slice(0, 55)}`} onClick={() => select(card)} onDoubleClick={() => activate(card)}>
                  {image ? <><ClipPicture id={card.id} favorite={card.source === 'favorite'} name={name} /><strong>{name}</strong></>
                    : <><span className={linkAddress(card.body) ? 'clip-card-url' : undefined}>{name}</span>{type && name !== card.body && <small>{card.body}</small>}</>}
                </button>
                <footer><span>{card.detail}</span><ClipInfo card={card} /></footer>
              </article>;
            })}
          </section>)}
        </div>
      </div>}
      {error && !dialog && <p className="clip-feedback error" role="alert">{error}</p>}
      <span className={notice ? 'clip-feedback' : 'sr-only'} role="status">{notice}</span>
      {dialog && <div className="clip-dialog-layer"><form className="clip-dialog" role="dialog" aria-modal="true" aria-label={dialog.mode === 'edit' ? '编辑剪贴板条目' : '确认删除'} onSubmit={submit}>
        <h2>{dialog.mode === 'edit' ? dialog.card.imageBytes !== null ? '图片名称' : '编辑本机文字' : dialog.card.source === 'favorite' ? '删除收藏图片？' : '删除这条记录？'}</h2>
        {dialog.mode === 'edit' ? dialog.card.imageBytes !== null
          ? <input autoFocus required maxLength={240} aria-label="图片名称" value={dialog.value} onChange={(event) => setDialog({ ...dialog, value: event.target.value })} />
          : <textarea autoFocus required maxLength={16384} aria-label="完整文字" rows={5} value={dialog.value} onChange={(event) => setDialog({ ...dialog, value: event.target.value })} />
          : <p>{dialog.card.source === 'favorite' ? '同一账号的其他设备也会移除这张收藏。剪贴板历史里的原记录不受影响。' : '仅从本机移除这条记录，不会删除已收藏的副本。'}</p>}
        {dialog.mode === 'edit' && dialog.card.source === 'favorite' && <VisibilityField value={dialog.visibility}
          onChange={(visibility) => setDialog({ ...dialog, visibility })} />}
        {error && <p role="alert" className="error">{error}</p>}
        <div className="dialog-actions"><button className="outline" type="button" disabled={busy} onClick={dismiss}>取消</button><button className={`primary${dialog.mode === 'remove' ? ' delete' : ''}`} autoFocus={dialog.mode === 'remove'} disabled={busy}>{dialog.mode === 'edit' ? '保存' : '删除'}</button></div>
      </form></div>}
    </>;
  }

  return { onKeyDown, render, reset, active, listId };
}
