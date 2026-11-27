import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Clipboard, Layers, Search, Star, X } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useClipShelfTheme } from './history';
import { cardAction, emptyImage, favoriteCard, imageName, isSavedClip, shortcutRange, useClipBrowser } from './clip-browser';
import type { ClipCard, FavoriteImage, ImageMeta } from './clip-browser';
import { favoriteTypes } from './favorites';
import type { FavoriteKind, Visibility } from './favorites';
import './quick-search.css';

type FavoriteResult = { id: string; kind: FavoriteKind; title: string; url: string; iconUrl?: string; text: string; tags: string[]; visibility?: Visibility };
type ClipboardResult = ImageMeta & { id: string; title: string; detail: string; action: 'history' | 'text'; imageName: string | null; recordedAt: string | null; pinned: boolean };
type SearchData = { clipboardEnabled: boolean; items: FavoriteResult[]; clipboard: ClipboardResult[]; favorites: FavoriteImage[] };
type Scope = 'all' | 'favorites' | 'clipboard';

const scopes = [{ id: 'all', label: '全部', icon: Layers }, { id: 'favorites', label: '收藏', icon: Star }, { id: 'clipboard', label: '剪贴板', icon: Clipboard }] as const;
const errorText = (error: unknown) => error instanceof Error ? error.message : String(error);

function rank(title: string, rest: string, words: string[]) {
  const name = title.toLocaleLowerCase();
  const text = `${name} ${rest.toLocaleLowerCase()}`;
  if (!words.every((word) => text.includes(word))) return -1;
  return words.reduce((total, word) => total + (name.startsWith(word) ? 2 : name.includes(word) ? 1 : 0), 0);
}

export function QuickSearch() {
  useClipShelfTheme();
  const [query, setQuery] = useState('');
  const [scope, setScope] = useState<Scope>('all');
  const [data, setData] = useState<SearchData>();
  const [error, setError] = useState('');
  const [browse, setBrowse] = useState(false);
  const [maxHeight, setMaxHeight] = useState(560);
  const field = useRef<HTMLInputElement>(null);
  const panel = useRef<HTMLElement>(null);
  const focusFrames = useRef(0);
  const loadCurrent = useRef<() => void>(() => undefined);
  const reset = useRef<() => void>(() => undefined);

  useEffect(() => {
    const node = panel.current;
    if (!isTauri() || !node) return;
    let frame = 0;
    const resize = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        void invoke('resize_quick_search', { height: Math.ceil(node.getBoundingClientRect().height) })
          .catch((failure) => { console.error('Cannot resize Quick Search', failure); });
      });
    };
    const observer = new ResizeObserver(resize);
    observer.observe(node);
    return () => { observer.disconnect(); cancelAnimationFrame(frame); };
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let version = 0;
    const unlisteners: (() => void)[] = [];
    const refresh = async () => {
      const ticket = ++version;
      try {
        const next = await invoke<SearchData>('quick_search_data');
        if (!disposed && ticket === version) setData(next);
      } catch (failure) { if (!disposed && ticket === version) { setData(undefined); setError(errorText(failure)); } }
    };
    const subscribe = <Payload,>(name: string, callback: (payload: Payload) => void) => {
      void listen<Payload>(name, ({ payload }) => callback(payload)).then((unlisten) => { if (disposed) unlisten(); else unlisteners.push(unlisten); })
        .catch((failure) => { if (!disposed) setError(errorText(failure)); });
    };
    const focusSearch = () => {
      cancelAnimationFrame(focusFrames.current);
      field.current?.focus();
      focusFrames.current = requestAnimationFrame(() => {
        focusFrames.current = requestAnimationFrame(() => {
          if (!document.activeElement || document.activeElement === document.body || document.activeElement === document.documentElement) field.current?.focus();
        });
      });
    };
    subscribe<number>('quick-search-opened', (height) => {
      setMaxHeight(height);
      setData(undefined); setQuery(''); setScope('all'); setBrowse(false); reset.current(); setError(''); focusSearch();
      void refresh();
    });
    subscribe('history-preferences', () => { setData(undefined); setScope('all'); reset.current(); void refresh(); });
    subscribe('history-updated', () => { if (document.hasFocus()) void refresh(); });
    subscribe('favorites-updated', () => { if (document.hasFocus()) void refresh(); });
    const onFocus = () => { focusSearch(); void refresh(); };
    loadCurrent.current = () => void refresh();
    window.addEventListener('focus', onFocus);
    if (document.hasFocus()) onFocus();
    focusSearch();
    return () => { disposed = true; cancelAnimationFrame(focusFrames.current); window.removeEventListener('focus', onFocus); for (const unlisten of unlisteners) unlisten(); };
  }, []);

  const matches = useMemo(() => {
    if (!data) return [];
    const words = query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
    const favorites: ClipCard[] = scope !== 'clipboard' || !data.clipboardEnabled ? [...data.items.map((entry): ClipCard => ({ ...emptyImage,
      id: entry.id, title: entry.title, source: entry.kind, visibility: entry.visibility, iconUrl: entry.iconUrl,
      body: entry.kind === 'bookmark' ? entry.url : entry.text,
      detail: [...entry.tags, ...(entry.visibility === 'device' ? ['仅本机可见'] : [])].join(' · '),
    })), ...data.favorites.map(favoriteCard)] : [];
    const favoriteIds = new Set(data.favorites.map(({ id }) => id));
    const clipboard: ClipCard[] = data.clipboardEnabled && scope !== 'favorites' ? data.clipboard.map((entry): ClipCard => ({
      ...entry, body: entry.imageBytes === null ? entry.title : '', source: entry.action === 'text' ? 'inbox' : 'history',
      title: entry.imageBytes === null ? undefined : imageName(entry.recordedAt!, entry.imageName),
      saved: entry.imageBytes === null ? isSavedClip(entry.title, data.items) : favoriteIds.has(entry.id),
    })) : [];
    const byPriority = (left: ClipCard, right: ClipCard) => Number(!!right.pinned) - Number(!!left.pinned)
      || (right.recordedAt ? Date.parse(right.recordedAt) : 0) - (left.recordedAt ? Date.parse(left.recordedAt) : 0);
    clipboard.sort(byPriority);
    if (!words.length && scope === 'all') return [...favorites.slice(0, 4), ...clipboard, ...favorites.slice(4)];
    return [...favorites, ...clipboard].map((result) => ({
      result, score: rank(result.title || result.body, `${result.body} ${result.detail ?? ''} ${result.imageBytes !== null ? '图片' : result.source in favoriteTypes ? favoriteTypes[result.source as FavoriteKind].name : ''}`, words),
    })).filter(({ score }) => score >= 0).sort((left, right) => right.score - left.score || byPriority(left.result, right.result)).map(({ result }) => result);
  }, [data, query, scope]);

  const expanded = Boolean(query.trim() || browse || error);

  async function hide() {
    try { await invoke('hide_quick_search'); }
    catch (failure) { setError(errorText(failure)); }
  }

  const browser = useClipBrowser(matches, field, { refresh: () => loadCurrent.current(), afterCopy: hide, close: () => void hide(), expand: () => setBrowse(true), visible: expanded });
  reset.current = browser.reset;
  return <main ref={panel} className="quick-search" style={{ maxHeight }} aria-label="快捷搜索" onKeyDown={browser.onKeyDown}>
    <header className="quick-search-field">
      <Search size={23} aria-hidden="true" />
      <input ref={field} aria-label="快捷搜索" aria-controls={expanded && matches.length ? browser.listId : undefined} autoFocus autoComplete="off"
        placeholder={data?.clipboardEnabled === false ? '搜索收藏' : '搜索收藏和剪贴板'} value={query}
        onChange={(event) => { setQuery(event.target.value); setBrowse(false); browser.reset(); setError(''); }} />
      <div className="quick-scope" aria-label="搜索范围">{(data?.clipboardEnabled ? scopes : scopes.slice(1, 2)).map(({ id, label, icon: Icon }) => <button key={id} type="button" title={label} aria-label={label} aria-pressed={expanded && scope === id} onClick={() => {
        setScope(id); setBrowse(true); browser.reset(); field.current?.focus();
      }}><Icon size={17} /></button>)}</div>
      <button className="quick-dismiss" title="关闭搜索" aria-label="关闭搜索" onClick={() => void hide()}><X size={16} /></button>
    </header>
    {expanded && <><div className="quick-caption"><span>{query.trim() ? '搜索结果' : scope === 'favorites' ? '收藏' : scope === 'clipboard' ? '剪贴板' : '最近内容'}</span>{matches.length > 0 && <span>{matches.length} 条</span>}</div>
    {browser.render([{ cards: matches }])}
    {error ? <p role="alert" className="quick-state error">{error}</p> : !matches.length && <p role="status" className="quick-state">
      {!data ? '正在读取本机内容…' : query.trim() ? '没有匹配结果' : '这里还没有可搜索的内容'}
    </p>}
    {matches.length > 0 && <footer className="quick-search-footer"><span><kbd>↑</kbd> <kbd>↓</kbd> 选择</span><span><kbd>↵</kbd> {cardAction(browser.active)}</span><span><kbd>{shortcutRange}</kbd> 直接触发</span><span><kbd>Esc</kbd> 关闭</span></footer>}</>}
  </main>;
}
