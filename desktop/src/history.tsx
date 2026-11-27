import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Archive, ArrowUpRight, Clipboard, Filter, Keyboard, Monitor, Pause, Play, Search, Trash2, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { emptyImage, favoriteCard, imageName, isSavedClip, linkAddress, shortcutRange, useClipBrowser } from './clip-browser';
import type { ClipCard, FavoriteImage, ImageMeta } from './clip-browser';
import { PreferenceGroup, PreferenceRow, PreferenceStatus, PreferenceToggle, type PreferenceFeedback } from './preferences';
import { ShortcutSettings } from './shortcut-settings';
import './history.css';

type Settings = { deviceName: string; recording: boolean; autoSync: boolean; autostart: boolean;
  shortcut: string; density: 'comfortable' | 'compact'; theme: 'system' | 'light' | 'dark'; imageLimitMb: 3 | 5;
  searchKey: 'option' | 'control' | 'shift'; searchClipboard: boolean };
export type HistoryRecord = ImageMeta & { id: string; deviceId: string; deviceName: string; text: string; recordedAt: string; used: boolean; pinned: boolean;
  imageName?: string | null; manual?: boolean; pending: boolean; synced: boolean };
type Snapshot = { settings: Settings; records: HistoryRecord[]; account: boolean; paused: boolean;
  clear: { undoUntil: string | null; waiting: boolean } | null; shortcutError: string | null; error: string | null };
const message = (error: unknown) => error instanceof Error ? error.message : String(error);

export function useHistory() {
  const [snapshot, setSnapshot] = useState<Snapshot>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const latest = useRef(0);

  const refresh = useCallback(async () => {
    const version = ++latest.current;
    try {
      const state = await invoke<Snapshot>('history_state');
      if (version === latest.current) setSnapshot(state);
    } catch (failure) { if (version === latest.current) setError(message(failure)); }
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let remove: (() => void) | undefined;
    void refresh();
    listen('history-updated', () => { void refresh(); }).then((unlisten) => {
      if (disposed) unlisten(); else remove = unlisten;
    }).catch((failure) => setError(message(failure)));
    return () => { disposed = true; remove?.(); };
  }, [refresh]);

  async function send(action: string, payload: { [key: string]: unknown } = {}) {
    setError(''); setBusy(true); ++latest.current;
    try {
      const next = await invoke<Snapshot>(action, payload);
      setSnapshot(next); void refresh();
      return next;
    } catch (failure) { setError(message(failure)); }
    finally { setBusy(false); }
  }

  return { snapshot, error, busy, send, refresh };
}

export function useClipShelfTheme() {
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let remove: (() => void) | undefined;
    const system = window.matchMedia('(prefers-color-scheme: dark)');
    let preference: Settings['theme'] = 'system';
    const apply = () => { document.documentElement.dataset.theme = preference === 'system' ? system.matches ? 'dark' : 'light' : preference; };
    const sync = async () => {
      try {
        const theme = await invoke<Settings>('history_preferences');
        if (!disposed) { preference = theme.theme; apply(); }
      } catch (error) { console.error('Could not load ClipShelf theme', error); }
    };
    apply();
    system.addEventListener('change', apply);
    void sync();
    listen('history-preferences', () => { void sync(); }).then((unlisten) => {
      if (disposed) unlisten(); else remove = unlisten;
    }).catch((error) => console.error('Could not listen for ClipShelf theme updates', error));
    return () => { disposed = true; remove?.(); system.removeEventListener('change', apply); };
  }, []);
}

export const pngUrl = (data: string) => `data:image/png;base64,${data}`;
type ClipboardEntry = { id: string; item: { kind: string; text: string; url: string } | null;
  recordedAt: string | null; pinned: boolean; pending: boolean };
export type ClipboardCard = ClipCard & { deviceId?: string; deviceName?: string; used: boolean };

export function clipboardCards(records: HistoryRecord[], entries: ClipboardEntry[], images: FavoriteImage[]): ClipboardCard[] {
  const savedIds = new Set(images.map(({ id }) => id));
  const items = entries.flatMap(({ item }) => item ? [item] : []);
  const cards = records.map((row): ClipboardCard => ({ ...row, source: 'history', body: row.text,
    title: row.imageBytes ? imageName(row.recordedAt, row.imageName) : undefined,
    saved: row.imageBytes === null ? isSavedClip(row.text, items) : savedIds.has(row.id),
    detail: [row.manual ? '手动发送' : '', row.deviceName, row.pending ? '待同步' : row.synced ? '已同步' : '仅本机', row.used ? '已使用' : ''].filter(Boolean).join(' · ') }));
  for (const entry of entries) if (entry.item?.kind === 'inbox') cards.push({ ...emptyImage, ...entry, source: 'inbox', body: entry.item.text,
    saved: isSavedClip(entry.item.text, items), used: false, detail: entry.pending ? '手动发送 · 待同步' : '手动发送 · 已同步' });
  const date = (card: ClipCard) => card.recordedAt ? Date.parse(card.recordedAt) : 0;
  return cards.sort((left, right) => date(right) - date(left));
}

export const clipMatches = (card: ClipCard, needle: string) => `${card.title ?? card.body}${card.imageBytes ? ' 图片' : ''}`.toLocaleLowerCase().includes(needle);

export function useClipboardClear({ snapshot, busy, send }: ReturnType<typeof useHistory>) {
  const confirm = useRef<HTMLDialogElement>(null);
  const [clock, setClock] = useState(Date.now);
  const undoUntil = snapshot?.clear?.undoUntil;
  useEffect(() => {
    if (!undoUntil) return;
    const tick = () => setClock(Date.now());
    tick();
    const timer = window.setInterval(tick, 200);
    return () => window.clearInterval(timer);
  }, [undoUntil]);
  const seconds = undoUntil ? Math.max(0, Math.min(5, Math.ceil((Date.parse(undoUntil) - clock) / 1000))) : 0;
  return {
    button: <button type="button" className="outline history-clear" disabled={busy || !snapshot || !!snapshot.clear} onClick={() => confirm.current?.showModal()}><Trash2 size={15} />清空</button>,
    undo: snapshot?.clear && <div className="history-undo" role="status"><span>{seconds ? `已隐藏这批记录，${seconds} 秒后清空` : snapshot.account ? '这批记录等待飞牛确认清空' : '正在清空这批记录'}</span>
      {seconds > 0 && <button type="button" className="outline" disabled={busy} onClick={() => void send('history_clear_undo')}>撤销</button>}</div>,
    dialog: <dialog ref={confirm} className="clipboard-clear-dialog" aria-labelledby="clipboard-clear-title"><form method="dialog"><h2 id="clipboard-clear-title">清空未置顶记录？</h2>
      <p className="fine">仅清空已有的未置顶自动记录{snapshot?.account ? '及其同步副本' : ''}。置顶、收藏和旧版手动发送的记录不受影响。</p>
      <div className="dialog-actions"><button className="outline" autoFocus>取消</button><button className="primary delete" onClick={() => void send('history_clear')}>确认清空</button></div></form></dialog>,
  };
}

export function useFavoriteImages() {
  const [images, setImages] = useState<FavoriteImage[]>([]);
  const [error, setError] = useState('');
  const serial = useRef(0);
  const refresh = useCallback(async () => {
    const version = ++serial.current;
    try {
      const items = await invoke<FavoriteImage[]>('image_favorites');
      if (version === serial.current) { setImages(items); setError(''); }
    } catch (failure) { if (version === serial.current) { setImages([]); setError(message(failure)); } }
  }, []);
  useEffect(() => {
    if (!isTauri()) return;
    let stop: (() => void) | undefined;
    let disposed = false;
    void refresh();
    void listen('history-updated', () => void refresh()).then((unlisten) => { if (disposed) unlisten(); else stop = unlisten; })
      .catch((failure) => { if (!disposed) setError(message(failure)); });
    window.addEventListener('focus', refresh);
    return () => { disposed = true; ++serial.current; stop?.(); window.removeEventListener('focus', refresh); };
  }, [refresh]);
  return { images, error, refresh };
}

export function HistoryWindow() {
  useClipShelfTheme();
  const history = useHistory();
  const { snapshot, error, busy, send, refresh } = history;
  const clear = useClipboardClear(history);
  const [query, setQuery] = useState('');
  const [type, setType] = useState('all');
  const [days, setDays] = useState('0');
  const [usage, setUsage] = useState('all');
  const [device, setDevice] = useState('all');
  const [showFilters, setShowFilters] = useState(false);
  const [announcement, setAnnouncement] = useState('');
  const field = useRef<HTMLInputElement>(null);
  const favorites = useFavoriteImages();
  const [entries, setEntries] = useState<ClipboardEntry[]>([]);
  const refreshEntries = useCallback(() => {
    void invoke<ClipboardEntry[]>('list_items').then(setEntries).catch((error) => setAnnouncement(message(error)));
  }, [snapshot?.account]);
  useEffect(() => {
    if (!isTauri()) return;
    const focused = () => { void refresh(); refreshEntries(); };
    refreshEntries();
    const unsubscribes = ['favorites-updated', 'inbox-updated'].map((event) => listen(event, refreshEntries));
    window.addEventListener('focus', focused);
    return () => {
      window.removeEventListener('focus', focused);
      for (const unsubscribe of unsubscribes) void unsubscribe.then((stop) => stop()).catch((error) => setAnnouncement(message(error)));
    };
  }, [refresh, refreshEntries]);

  const clips = useMemo(() => clipboardCards(snapshot?.records ?? [], entries, favorites.images), [snapshot, entries, favorites.images]);
  const devices = useMemo(() => {
    const options = new Map<string, string>();
    for (const row of clips) if (row.deviceId && row.deviceName && !options.has(row.deviceId)) options.set(row.deviceId, row.deviceName);
    return [...options];
  }, [clips]);
  const needle = query.trim().toLocaleLowerCase();
  const rows = clips.filter((row) =>
    clipMatches(row, needle) &&
    (type === 'all' || type === (row.imageBytes ? 'image' : linkAddress(row.body) ? 'url' : 'text')) &&
    (days === '0' || (row.recordedAt && Date.parse(row.recordedAt) >= Date.now() - Number(days) * 86400000)) &&
    (usage === 'all' || (usage === 'used') === row.used) && (device === 'all' || device === row.deviceId));
  const filtered = type !== 'all' || days !== '0' || usage !== 'all' || device !== 'all';
  const saved = (type === 'all' || type === 'image') && usage === 'all' && device === 'all'
    ? favorites.images.filter((image) => `${image.name} 图片`.toLocaleLowerCase().includes(needle) &&
      (days === '0' || Date.parse(image.recordedAt) >= Date.now() - Number(days) * 86400000)).map(favoriteCard) : [];
  const groups = [{ name: '置顶', cards: [...rows, ...saved].filter((card) => card.pinned) },
    { name: '最近记录', cards: rows.filter((card) => !card.pinned) }, { name: '收藏图片', cards: saved.filter((card) => !card.pinned) }];
  const cards = groups.flatMap((group) => group.cards);
  const browser = useClipBrowser(cards, field, { refresh: () => { void refresh(); void favorites.refresh(); refreshEntries(); } });

  return <main className={`history-window ${snapshot?.settings.density ?? 'comfortable'}`} onKeyDown={browser.onKeyDown}>
    <header className="history-top"><span className="history-title-icon"><Clipboard size={19} /></span><div><h1>剪贴板</h1><p>复制过的内容，在这里找回来。</p></div><button type="button" className="outline" onClick={() => void invoke('show_main').catch((error) => setAnnouncement(message(error)))}>主窗口 <ArrowUpRight size={15} /></button></header>
    <div className="history-tools"><label className="search"><Search size={16} /><input ref={field} autoFocus aria-label="搜索剪贴板" placeholder="搜索复制过的内容" value={query} onChange={(event) => { setQuery(event.target.value); browser.reset(); }} />
      {query && <button type="button" className="icon" aria-label="清空搜索" onClick={() => setQuery('')}><X size={14} /></button>}</label>
      <button type="button" className={`outline${filtered ? ' has-filters' : ''}`} aria-expanded={showFilters} onClick={() => setShowFilters(!showFilters)}><Filter size={15} />筛选</button></div>
    {showFilters && <div className="history-filters">
      <label>类型<select value={type} onChange={(event) => setType(event.target.value)}><option value="all">全部</option><option value="text">文本</option><option value="url">网址</option><option value="image">图片</option></select></label>
      <label>时间<select value={days} onChange={(event) => setDays(event.target.value)}><option value="0">不限</option><option value="1">最近一天</option><option value="2">最近两天</option><option value="7">最近七天</option><option value="30">最近三十天</option></select></label>
      <label>使用状态<select value={usage} onChange={(event) => setUsage(event.target.value)}><option value="all">全部</option><option value="used">已使用</option><option value="unused">未使用</option></select></label>
      <label>来源设备<select value={device} onChange={(event) => setDevice(event.target.value)}><option value="all">所有设备</option>
        {devices.map(([id, name]) => <option key={id} value={id}>{devices.some(([other, same]) => other !== id && same === name) ? `${name}（${id.slice(0, 6)}）` : name}</option>)}
        {device !== 'all' && !devices.some(([id]) => id === device) && <option value={device}>之前选择的设备</option>}</select></label>
      <button type="button" className="plain" onClick={() => { setType('all'); setDays('0'); setUsage('all'); setDevice('all'); }}>重置筛选</button>
    </div>}
    {(error || snapshot?.error || favorites.error) && <p className="error history-alert" role="status">{error || snapshot?.error || favorites.error}</p>}
    {clear.undo}
    {browser.render(groups)}
    {cards.length === 0 && <div className="history-list"><div className="history-empty"><span className="empty-mark"><Archive size={25} /></span><h2>{snapshot ? query || filtered ? '没有匹配的记录' : '这里还没有记录' : '正在打开剪贴板'}</h2>
        <p>{snapshot ? query || filtered ? '换个关键词，或减少筛选条件。' : snapshot.settings.recording ? '复制文字、网址或图片，就会在这里看到。' : '到主窗口的设置开启自动记录。' : ''}</p></div></div>}
    <footer className="history-bottom"><div><strong>{cards.length} 条</strong><span><i className={`dot${snapshot?.settings.recording && !snapshot.paused ? '' : ' offline'}`} />{snapshot?.settings.recording ? snapshot.paused ? '已暂停' : '正在记录' : '未开启记录'}</span>{cards.length > 0 && <kbd title="直接复制">{shortcutRange}</kbd>}</div>
      {snapshot?.settings.recording && <button type="button" className="plain" disabled={busy} onClick={() => void send('history_pause', { paused: !snapshot.paused })}>{snapshot.paused ? <Play size={14} /> : <Pause size={14} />}{snapshot.paused ? '继续' : '暂停'}</button>}
      {clear.button}</footer>
    <span className="sr-only" role="status">{announcement}</span>
    {clear.dialog}
  </main>;
}

const historySections = {
  search: ['searchClipboard'],
  recording: ['recording', 'autoSync', 'imageLimitMb'],
  device: ['deviceName', 'density', 'theme', 'autostart'],
} as const satisfies Record<string, readonly (keyof Settings)[]>;
type HistorySection = keyof typeof historySections;

export function HistorySettings() {
  const { snapshot, error, busy, send, refresh } = useHistory();
  const [draft, setDraft] = useState<Partial<Settings>>({});
  const [feedback, setFeedback] = useState<Partial<Record<HistorySection, PreferenceFeedback>>>({});
  const [saving, setSaving] = useState<HistorySection>();
  const values = snapshot && { ...snapshot.settings, ...draft };
  const update = <Key extends keyof Settings>(section: HistorySection, key: Key, value: Settings[Key]) => {
    setDraft((previous) => ({ ...previous, [key]: value }));
    setFeedback((previous) => ({ ...previous, [section]: undefined }));
  };
  function changed(section: HistorySection) {
    return historySections[section].some((key) => key in draft && draft[key] !== snapshot?.settings[key]);
  }
  async function save(section: HistorySection) {
    if (busy || !snapshot || !values) return;
    const edits = Object.fromEntries(historySections[section].map((key) => [key, values[key]]));
    setSaving(section);
    setFeedback((previous) => ({ ...previous, [section]: undefined }));
    const result = await send('history_settings', { settings: { ...snapshot.settings, ...edits } });
    if (result) {
      setDraft((previous) => Object.fromEntries(Object.entries(previous).filter(([key]) => !Object.hasOwn(edits, key))));
      setFeedback((previous) => ({ ...previous, [section]: { message: '设置已保存' } }));
      setSaving(undefined);
    }
  }
  function sectionStatus(section: HistorySection) {
    return <PreferenceStatus feedback={saving === section && error ? { message: error, failed: true } : feedback[section]} />;
  }
  function saveButton(section: HistorySection, label: string) {
    return <button className="outline" disabled={busy || !changed(section)}>{label}</button>;
  }

  return <>
    <PreferenceGroup id="shortcut-preferences" title="键盘快捷键" icon={<Keyboard size={17} />}>
      {!values && <p className={error ? 'error preference-inset' : 'fine preference-inset'} role={error ? 'alert' : 'status'}>{error || '正在读取剪贴板设置…'}</p>}
      {snapshot && <ShortcutSettings clipboard={{ shortcut: snapshot.settings.shortcut, shortcutError: snapshot.shortcutError }} searchKey={snapshot.settings.searchKey} refreshHistory={refresh} />}
      {values && <form onSubmit={(event) => { event.preventDefault(); void save('search'); }}>
        <PreferenceRow title="搜索剪贴板" description="只影响快捷搜索。收藏始终可搜，剪贴板记录和同步不变。">
          <PreferenceToggle label="搜索剪贴板" checked={values.searchClipboard} disabled={busy} onChange={(checked) => update('search', 'searchClipboard', checked)} />
        </PreferenceRow>
        <div className="preference-footer">{sectionStatus('search')}{saveButton('search', '保存搜索设置')}</div>
      </form>}
    </PreferenceGroup>
    {values && <>
      <PreferenceGroup id="record-preferences" title="剪贴板记录与同步" icon={<Clipboard size={17} />}>
        <form onSubmit={(event) => { event.preventDefault(); void save('recording'); }}>
          <PreferenceRow title="自动记录" description="记录文字、网址和图片。本机未置顶历史保留七天。">
            <PreferenceToggle label="自动记录" checked={values.recording} disabled={busy} onChange={(checked) => update('recording', 'recording', checked)} />
          </PreferenceRow>
          <PreferenceRow title="自动同步到飞牛" description={snapshot?.account ? '仅同步开启后新记录的内容。飞牛保留一天。' : '连接飞牛账号后可开启。'}>
            <PreferenceToggle label="自动同步到飞牛" checked={!!snapshot?.account && values.autoSync} disabled={busy || !snapshot?.account} onChange={(checked) => update('recording', 'autoSync', checked)} />
          </PreferenceRow>
          <PreferenceRow id="image-limit-label" title="单张图片大小上限" description="按 PNG 大小计算，适用于自动记录和导入收藏。">
            <select aria-labelledby="image-limit-label" value={values.imageLimitMb} disabled={busy} onChange={(event) => update('recording', 'imageLimitMb', event.target.value === '5' ? 5 : 3)}><option value="3">3 MB</option><option value="5">5 MB</option></select>
          </PreferenceRow>
          <div className="preference-footer">{sectionStatus('recording')}{saveButton('recording', '保存记录设置')}</div>
        </form>
      </PreferenceGroup>
      <PreferenceGroup id="device-preferences" title="外观与设备" icon={<Monitor size={17} />}>
        <form onSubmit={(event) => { event.preventDefault(); void save('device'); }}>
          <PreferenceRow id="device-name-label" title="设备名称"><input aria-labelledby="device-name-label" required maxLength={80} value={values.deviceName} disabled={busy} onChange={(event) => update('device', 'deviceName', event.target.value)} /></PreferenceRow>
          <PreferenceRow id="density-label" title="历史列表密度"><select aria-labelledby="density-label" value={values.density} disabled={busy} onChange={(event) => update('device', 'density', event.target.value as Settings['density'])}><option value="comfortable">宽松</option><option value="compact">紧凑</option></select></PreferenceRow>
          <PreferenceRow id="theme-label" title="主题"><select aria-labelledby="theme-label" value={values.theme} disabled={busy} onChange={(event) => update('device', 'theme', event.target.value as Settings['theme'])}><option value="system">跟随系统</option><option value="light">浅色</option><option value="dark">深色</option></select></PreferenceRow>
          <PreferenceRow title="开机自启" description="登录系统后在后台运行，不弹出窗口。"><PreferenceToggle label="开机自启" checked={values.autostart} disabled={busy} onChange={(checked) => update('device', 'autostart', checked)} /></PreferenceRow>
          <div className="preference-footer">{sectionStatus('device')}{saveButton('device', '保存设备设置')}</div>
        </form>
      </PreferenceGroup>
    </>}
  </>;
}
