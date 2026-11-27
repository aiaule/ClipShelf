import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Archive, ArrowLeft, ArrowUpRight, Check, Clipboard, CloudOff, Copy, ImageIcon, Inbox,
  Layers, Monitor, Pencil, Pin, Plus, RefreshCw, Search, Settings, Star, Trash2, X } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { createRoot } from 'react-dom/client';
import './style.css';
import { clipMatches, clipboardCards, HistorySettings, HistoryWindow, pngUrl, useClipboardClear, useClipShelfTheme, useFavoriteImages, useHistory } from './history';
import { QuickSearch } from './quick-search';
import { OcrOverlay } from './ocr';
import { ClipPicture, useClipBrowser } from './clip-browser';
import type { FavoriteImage } from './clip-browser';
import { ClipHoverWindow } from './clip-hover';
import { CaptureNotice, FavoriteSummary, useCaptureSettings } from './quick-capture';
import { PreferenceGroup, PreferenceRow } from './preferences';
import { BookmarkIcon, deviceOnly, favoriteTypes, VisibilityField } from './favorites';
import type { FavoriteKind, Visibility } from './favorites';

type Kind = FavoriteKind | 'inbox';
type View = 'all' | 'favorite' | 'inbox';
type Item = { kind: Kind; title: string; text: string; url: string; iconUrl?: string; tags: string[]; summary?: string; visibility?: Visibility };
type Entry = { id: string; version: number; item: Item | null; remote: Item | null; expiresAt: string | null;
  conflict: boolean; pending: boolean; remoteReady: boolean; recordedAt: string | null; pinned: boolean };
type Profile = { server: string; username: string; accountId: string };
type DraftKind = FavoriteKind | 'image';
type ImageDraft = { png: string; name: string };
type Edit = { id?: string; version: number; item: Omit<Item, 'kind'> & { kind: DraftKind }; tags: string; image?: ImageDraft };
type ImageEdit = { image: FavoriteImage; name: string; visibility: Visibility };
type Connection = { server: string; username: string; password: string };

const views = [
  { id: 'all', name: '全部内容', icon: Layers },
  { id: 'inbox', name: '剪贴板', icon: Clipboard },
  { id: 'favorite', name: '收藏', icon: Star },
] as const;
const descriptions = { all: '随手存下的内容，在这里继续用。', inbox: '自动记录复制的内容。飞牛副本保留 24 小时。', favorite: '书签、文本、图片、本机文件、文件夹和命令都在这里。' };
const emptyItem = (kind: DraftKind): Edit['item'] => ({ kind, title: '', text: '', url: '', tags: [], visibility: deviceOnly(kind) ? 'device' : 'shared' });
const editableKinds: DraftKind[] = ['bookmark', 'note', 'image', 'file', 'folder', 'command'];
const emptyConnection = (): Connection => ({ server: '', username: '', password: '' });
const errorText = (error: unknown) => error instanceof Error ? error.message : String(error);
const itemPreview = (item: Item | null) => item ? item.title || item.text : '已删除';

function App() {
  useClipShelfTheme();
  const [profile, setProfile] = useState<Profile | null>();
  const [items, setItems] = useState<Entry[]>([]);
  const [view, setView] = useState<View>('all');
  const [search, setSearch] = useState('');
  const searchField = useRef<HTMLInputElement>(null);
  const [edit, setEdit] = useState<Edit | null>(null);
  const [choosingImage, setChoosingImage] = useState(false);
  const [imageEdit, setImageEdit] = useState<ImageEdit>();
  const [imageDelete, setImageDelete] = useState<FavoriteImage>();
  const history = useHistory();
  const clear = useClipboardClear(history);
  const favorites = useFavoriteImages();
  const scopedFavorites = view !== 'inbox' ? favorites.images.filter((image) => image.name.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase())) : [];
  scopedFavorites.sort((left, right) => Number(!!right.pinned) - Number(!!left.pinned));
  const [confirmDelete, setConfirmDelete] = useState<Entry | null>(null);
  const [settings, setSettings] = useState(false);
  const [connection, setConnection] = useState(emptyConnection);
  const [busy, setBusy] = useState(false);
  const [mutating, setMutating] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [lastSync, setLastSync] = useState<Date>();
  const [syncError, setSyncError] = useState('');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const syncLock = useRef(false);
  const currentProfile = useRef<Profile | null>(null);
  const modalOpen = useRef(false);
  modalOpen.current = !!(edit || imageEdit || imageDelete || settings || confirmDelete);
  const query = search.trim().toLocaleLowerCase();
  const clips = useMemo(() => clipboardCards(history.snapshot?.records ?? [], items, favorites.images),
    [history.snapshot, items, favorites.images]);
  const clipboardRows = !settings && view !== 'favorite' ? clips.filter((row) => clipMatches(row, query)) : [];
  const groups = [{ name: '置顶', cards: clipboardRows.filter((card) => card.pinned) },
    { name: '剪贴板记录', cards: clipboardRows.filter((card) => !card.pinned) }];

  const refreshItems = useCallback(async () => {
    const snapshot = currentProfile.current;
    try {
      const rows = await invoke<Entry[]>('list_items');
      if (currentProfile.current === snapshot) setItems(rows);
    } catch (failure) {
      if (currentProfile.current === snapshot) setSyncError(errorText(failure));
    }
  }, []);
  const browser = useClipBrowser(groups.flatMap((group) => group.cards), searchField, { refresh: () => {
    void history.refresh(); void favorites.refresh(); void refreshItems();
  } });

  const sync = useCallback(async () => {
    const snapshot = currentProfile.current;
    if (!snapshot || syncLock.current) return;
    syncLock.current = true;
    setSyncing(true);
    try {
      await invoke('sync_items');
      if (currentProfile.current === snapshot) {
        setLastSync(new Date());
        setSyncError('');
      }
    } catch (failure) {
      if (currentProfile.current === snapshot) setSyncError(errorText(failure));
    } finally {
      if (currentProfile.current === snapshot) await refreshItems();
      syncLock.current = false;
      setSyncing(false);
    }
  }, [refreshItems]);

  useEffect(() => {
    if (!isTauri()) { setProfile(null); return; }
    void invoke<Profile | null>('status').then(async (saved) => {
      currentProfile.current = saved;
      await refreshItems();
      setProfile(saved);
    }).catch((failure) => { setError(errorText(failure)); setProfile(null); });
  }, [refreshItems]);

  useEffect(() => {
    if (!isTauri()) return;
    if (profile) void sync();
    const interval = profile ? window.setInterval(sync, 8000) : undefined;
    const refresh = () => void refreshItems();
    const subscriptions = ['favorites-updated', 'inbox-updated'].map((event) => listen(event, refresh)
      .catch((failure) => { setSyncError(errorText(failure)); }));
    window.addEventListener('online', sync);
    return () => {
      window.clearInterval(interval); window.removeEventListener('online', sync);
      for (const subscription of subscriptions) void subscription.then((unlisten) => unlisten?.());
    };
  }, [profile, refreshItems, sync]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(''), 2200);
    return () => window.clearTimeout(timer);
  }, [notice]);

  async function chooseImage() {
    setError(''); setChoosingImage(true);
    try {
      const image = await invoke<ImageDraft | null>('choose_favorite_image');
      if (image) setEdit((before) => before?.item.kind === 'image' ? {
        ...before, image, item: { ...before.item, title: before.item.title || image.name },
      } : before);
    } catch (failure) { setError(errorText(failure)); }
    finally { setChoosingImage(false); }
  }

  async function login(event: FormEvent) {
    event.preventDefault();
    setBusy(true); setError('');
    try {
      if (!isTauri()) throw new Error('请在 ClipShelf 桌面应用中登录');
      const next = await invoke<Profile>('connect', connection);
      currentProfile.current = next;
      setItems([]);
      setProfile(next);
      await refreshItems();
      setConnection(emptyConnection());
      setSettings(false);
    } catch (failure) { setError(errorText(failure)); }
    finally { setBusy(false); }
  }

  async function logout() {
    setBusy(true); setError('');
    try {
      await invoke('disconnect');
      currentProfile.current = null;
      setProfile(null); setItems([]); setSearch(''); setView('all');
      setLastSync(undefined); setSyncError(''); setSettings(false); setConnection(emptyConnection());
      await refreshItems();
    } catch (failure) { setError(errorText(failure)); }
    finally { setBusy(false); }
  }

  async function mutate(action: string, payload: Record<string, unknown>) {
    setError(''); setMutating(true);
    try {
      setItems(await invoke<Entry[]>(action, payload));
      void sync();
      return true;
    } catch (failure) { setError(errorText(failure)); return false; }
    finally { setMutating(false); }
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!edit) return;
    const { id, version, item } = edit;
    if (item.kind === 'image') {
      if (edit.image) await mutateImage('import_favorite_image', { imagePng: edit.image.png, name: item.title, visibility: item.visibility },
        () => { setEdit(null); setNotice('已收藏图片'); });
      return;
    }
    const tags = [...new Set(edit.tags.split(/[,，\n]/).map((tag) => tag.trim()).filter(Boolean))];
    if (await mutate('save_item', { id: id ?? null, version, item: { ...item, title: item.title.trim(), url: item.url.trim(), iconUrl: item.iconUrl?.trim() || null, tags } })) {
      setNotice('已保存到本机');
      setEdit(null);
    }
  }

  function start(kind: DraftKind) {
    setError('');
    setView('favorite');
    setEdit({ version: 0, item: emptyItem(kind), tags: '' });
  }

  function change(entry: Entry, item: Item) {
    if (item.kind === 'inbox') return;
    setError('');
    setEdit({ id: entry.id, version: entry.version, item: { ...item, kind: item.kind }, tags: item.tags.join('，') });
  }

  async function native(action: string, payload: Record<string, unknown>, message?: string) {
    setError('');
    try { await invoke(action, payload); if (message) setNotice(message); }
    catch (failure) { setError(errorText(failure)); }
  }

  async function mutateImage(action: string, payload: Record<string, unknown>, finish: () => void) {
    setError(''); setMutating(true);
    try { await invoke(action, payload); finish(); void favorites.refresh(); }
    catch (failure) { setError(errorText(failure)); }
    finally { setMutating(false); }
  }

  const connectionFields = <form onSubmit={login}>
    <PreferenceRow id="server-address-label" title="服务地址" description={profile ? '更换同一服务的地址时，用原账号重新登录。' : '连接后同步账号内的内容。本机模式里的内容不会自动上传。'}>
      <input aria-labelledby="server-address-label" type="url" required placeholder="http://飞牛地址:8784" value={connection.server}
        onChange={(event) => setConnection({ ...connection, server: event.target.value })} />
    </PreferenceRow>
    <PreferenceRow id="server-account-label" title="账号"><input aria-labelledby="server-account-label" required autoComplete="username" placeholder="部署时创建的账号" value={connection.username}
      onChange={(event) => setConnection({ ...connection, username: event.target.value })} /></PreferenceRow>
    <PreferenceRow id="server-password-label" title="密码"><input aria-labelledby="server-password-label" type="password" required autoComplete="current-password" value={connection.password}
      onChange={(event) => setConnection({ ...connection, password: event.target.value })} /></PreferenceRow>
    <div className="preference-footer">
      {error && <p role="alert" className="error">{error}</p>}
      {profile && <button className="plain" type="button" disabled={busy} onClick={() => { void logout(); }}>退出当前账号</button>}
      <button className="outline" disabled={busy}>{busy ? '正在连接…' : '连接并同步'}</button>
    </div>
  </form>;

  if (profile === undefined) return <main className="loading">正在打开 ClipShelf…</main>;

  const visible = items.filter((entry) => {
    const item = entry.item ?? entry.remote;
    const inbox = item?.kind === 'inbox';
    return (inbox ? entry.conflict && view !== 'favorite' : view !== 'inbox') && (!query || (item &&
      [item.title, item.text, item.url, ...item.tags].some((value) => value.toLocaleLowerCase().includes(query))));
  });
  const selected = views.find((section) => section.id === view)!;
  const pending = items.filter((entry) => entry.pending).length;

  return <div className="app-shell" onKeyDown={browser.onKeyDown}>
    <aside className="sidebar">
      <div className="wordmark"><span><Archive size={20} /></span> ClipShelf</div>
      <nav aria-label="内容分类"><span className="nav-caption">资料库</span>{views.map(({ id, icon: Icon, name }) => <button key={id} className={!settings && view === id ? 'selected' : ''}
        aria-current={!settings && view === id ? 'page' : undefined} onClick={() => { browser.reset(); setSettings(false); setView(id); }}>
        <Icon size={18} />{name}<small>{id === 'inbox' ? clips.length : items.filter((row) => (row.item ?? row.remote)?.kind !== 'inbox').length + favorites.images.length + (id === 'all' ? clips.length : 0)}</small>
      </button>)}<span className="nav-caption nav-caption-tools">工具</span><button onClick={() => void native('show_quick_search', {})}><Search size={18} />快捷搜索</button><button onClick={() => void native('show_history', {})}><Clipboard size={18} />打开剪贴板</button></nav>
      <div className="sidebar-end"><button className={`account${settings ? ' selected' : ''}`} type="button" aria-current={settings ? 'page' : undefined} onClick={() => {
        setError(''); setConnection(profile ? { server: profile.server, username: profile.username, password: '' } : emptyConnection()); setSettings(true);
      }}><span className="avatar">{profile ? profile.username.slice(0, 1).toUpperCase() : <Monitor size={15} />}</span><span>{profile?.username ?? '本机模式'}<small>设置</small></span><Settings size={16} /></button></div>
    </aside>
    {settings ? <main className="shelf"><div className="preferences-page">
      <header className="preferences-header"><div><h1>设置</h1><p className="fine">调整 ClipShelf 在这台电脑上的使用方式。</p></div><button className="outline" disabled={busy} onClick={() => { setSettings(false); setError(''); }}><ArrowLeft size={15} />返回书架</button></header>
      <LocalPreferences />
      <PreferenceGroup id="server-preferences" title="飞牛连接" icon={<Layers size={17} />}>{connectionFields}</PreferenceGroup>
    </div></main> : <main className="shelf">
      <div className="topbar">
        <label className="search"><Search size={17} /><input ref={searchField} aria-label="搜索内容" placeholder={view === 'favorite' ? '搜索收藏' : '搜索文字、网址或标签'} value={search}
          onChange={(event) => { setSearch(event.target.value); browser.reset(); }} />{search && <button className="icon" aria-label="清空搜索" onClick={() => { setSearch(''); browser.reset(); }}><X size={15} /></button>}</label>
        {profile && <button className="outline" onClick={() => { void sync(); void native('history_sync_now', {}); }} disabled={syncing}><RefreshCw className={syncing ? 'spin' : ''} size={16} />{syncing ? '同步中' : '同步'}</button>}
      </div>
      <header className="shelf-heading">
        <div><h1>{query ? '搜索结果' : selected.name}</h1><p>{query ? `找到 ${visible.length + clipboardRows.length + scopedFavorites.length} 条内容` : !profile && view === 'inbox' ? '自动记录复制的内容，仅保存在本机。' : descriptions[view]}</p></div>
        <div className="heading-actions">{view === 'inbox' ? clear.button : <button className="outline" onClick={() => start('bookmark')}><Plus size={17} />新建收藏</button>}</div>
      </header>
      {syncError && <p className="status warn" role="status"><CloudOff size={17} />{syncError}</p>}
      {view !== 'favorite' && (history.error || history.snapshot?.error) && <p className="status warn" role="status"><CloudOff size={17} />{history.error || history.snapshot?.error}</p>}
      {view !== 'favorite' && clear.undo}
      {error && !modalOpen.current && <p className="status error" role="alert">{error}<button className="icon" aria-label="关闭提示" onClick={() => setError('')}><X size={16} /></button></p>}
      {view !== 'inbox' && favorites.error && <p className="status warn" role="status">{favorites.error}</p>}
      {view !== 'favorite' && <section className={clipboardRows.length ? 'items shelf-clips' : undefined} aria-label="剪贴板记录">{browser.render(groups)}</section>}
      {visible.length === 0 && clipboardRows.length === 0 && scopedFavorites.length === 0 && <section className="empty">
        <span className="empty-mark"><selected.icon size={28} strokeWidth={1.5} /></span>
        <h2>{query ? '没找到匹配的内容' : view === 'inbox' ? '剪贴板是空的' : '这里还没有内容'}</h2>
        <p>{query ? '试试另一个关键词，或切到全部内容。' : view === 'inbox' ? '复制文字或图片后，自动记录会出现在这里。' : '新建收藏，或在剪贴板里点星标。'}</p>
        {!query && view !== 'inbox' && <button className="outline" onClick={() => start('bookmark')}><Plus size={15} />新建收藏</button>}
      </section>}
      {(visible.length > 0 || scopedFavorites.length > 0) && <section className="items" aria-label="内容列表">
        <div className="items-caption"><span>{view === 'inbox' ? '待处理的旧记录' : '收藏'}</span><span>{visible.length + scopedFavorites.length} 条</span></div>
        {visible.map((entry) => {
          const item = entry.item ?? entry.remote;
          const type = item && item.kind !== 'inbox' ? favoriteTypes[item.kind] : undefined;
          const Icon = type?.icon ?? Inbox;
          const launches = item?.kind === 'bookmark' || item && deviceOnly(item.kind);
          return <article key={entry.id} className="entry">
            <span className={`type-icon ${item?.kind ?? 'note'}`}>{item?.kind === 'bookmark' ? <BookmarkIcon url={item.iconUrl} page={item.url} size={19} /> : <Icon size={19} />}</span>
            <div className="entry-body">
              <h2>{entry.item ? itemPreview(entry.item) : '待删除内容'}{entry.conflict && <span className="chip conflict">有冲突</span>}
                {entry.pending && !entry.conflict && <span className="chip">待同步</span>}{item?.visibility === 'device' && <span className="chip">仅本机可见</span>}</h2>
              {item?.kind === 'bookmark' ? <p className="url">{item.url}</p> : item?.kind === 'inbox' ? <div className="history-meta">手动发送</div> : item?.title && <p>{item.text}</p>}
              {item?.summary && <FavoriteSummary text={item.summary} />}
              {!!item?.tags.length && <div className="tags">{item.tags.map((tag) => <span key={tag}>{tag}</span>)}</div>}
              {entry.conflict && <div className="conflict-panel"><div>服务端{entry.remoteReady ? <span>{itemPreview(entry.remote)}</span> : <span>等待下载最新版本</span>}</div>
                <div className="entry-actions"><button className="outline" disabled={mutating || !entry.remoteReady} onClick={() => void mutate('resolve_item', { id: entry.id, keepLocal: false })}>用服务端版本</button>
                  <button className="primary" disabled={mutating} onClick={() => void mutate('resolve_item', { id: entry.id, keepLocal: true })}>重新提交本机版本</button></div></div>}
            </div>
            <div className="entry-actions">
              {entry.item && (launches ? <button className="icon" title={type?.action} aria-label={type?.action}
                onClick={() => void (entry.item!.kind === 'bookmark' ? native('open_bookmark', { url: entry.item!.url }) : native('open_favorite', { id: entry.id }))}><ArrowUpRight size={18} /></button> : <button className="icon" title="复制文本" aria-label="复制文本"
                onClick={() => void native('copy_text', { text: entry.item!.text }, '已复制')}><Copy size={17} /></button>)}
              {entry.item && entry.item.kind !== 'inbox' && <button className="icon" title="编辑" aria-label="编辑" onClick={() => change(entry, entry.item!)}><Pencil size={17} /></button>}
              {entry.item && <button className="icon danger" title="删除" aria-label="删除" onClick={() => { setError(''); setConfirmDelete(entry); }}><Trash2 size={17} /></button>}
            </div>
          </article>;
        })}
        {scopedFavorites.map((image) => <article className="entry" key={`image-${image.id}`}>
          <span className="type-icon image"><ImageIcon size={19} /></span>
          <div className="entry-body"><h2>{image.name}{image.visibility === 'device' && <span className="chip">仅本机可见</span>}</h2>
            <ClipPicture id={image.id} favorite name={image.name} /></div>
          <div className="entry-actions">
            <button className="icon" title="复制图片" aria-label="复制图片" onClick={() => void native('image_favorite_copy', { id: image.id }, '已复制')}><Copy size={17} /></button>
            <button className="icon" title="编辑图片" aria-label="编辑图片" onClick={() => { setError(''); setImageEdit({ image, name: image.name, visibility: image.visibility ?? 'shared' }); }}><Pencil size={17} /></button>
            <button className="icon" title={image.pinned ? '取消置顶' : '置顶'} aria-label={image.pinned ? '取消置顶' : '置顶'} aria-pressed={image.pinned}
              onClick={() => void mutateImage('image_favorite_pin', { id: image.id, pinned: !image.pinned }, () => undefined)}><Pin size={17} /></button>
            <button className="icon danger" title="删除收藏图片" aria-label="删除收藏图片" onClick={() => { setError(''); setImageDelete(image); }}><Trash2 size={17} /></button>
          </div>
        </article>)}
      </section>}
      <footer className="footer"><span><span className={syncError ? 'dot offline' : 'dot'} />{syncError ? '本机可继续编辑' : syncing ? '正在同步' : lastSync ? `上次同步 ${lastSync.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })}` : '本机书架'}{pending > 0 ? ` · ${pending} 条待处理` : ''}</span><span><Monitor size={13} />{history.snapshot?.settings.deviceName ?? '本机'}</span></footer>
    </main>}
    {view === 'inbox' && !settings && clear.dialog}
    {notice && <div className="toast" role="status"><Check size={16} />{notice}</div>}
    {imageEdit && <Modal title="编辑图片" close={() => { if (!mutating) { setImageEdit(undefined); setError(''); } }}>
      <form className="stack" onSubmit={(event) => { event.preventDefault(); void mutateImage('image_favorite_rename', {
        id: imageEdit.image.id, name: imageEdit.name,
        visibility: imageEdit.visibility === (imageEdit.image.visibility ?? 'shared') ? null : imageEdit.visibility,
      }, () => { setImageEdit(undefined); setNotice('已保存'); }); }}>
        <label>图片名称<input autoFocus required maxLength={240} value={imageEdit.name} onChange={(event) => setImageEdit({ ...imageEdit, name: event.target.value })} /></label>
        {profile && <VisibilityField value={imageEdit.visibility} onChange={(visibility) => setImageEdit({ ...imageEdit, visibility })} />}
        {error && <p className="error" role="alert">{error}</p>}
        <div className="dialog-actions"><button type="button" className="outline" disabled={mutating} onClick={() => { setImageEdit(undefined); setError(''); }}>取消</button>
          <button className="primary" disabled={mutating}>保存</button></div>
      </form>
    </Modal>}
    {imageDelete && <Modal title="删除收藏图片？" close={() => { if (!mutating) { setImageDelete(undefined); setError(''); } }}>
      <p className="fine">删除收藏不会移除剪贴板里的原图。</p>
      {error && <p className="error" role="alert">{error}</p>}
      <div className="dialog-actions"><button className="outline" disabled={mutating} onClick={() => { setImageDelete(undefined); setError(''); }}>取消</button>
        <button className="primary delete" disabled={mutating} onClick={() => void mutateImage('image_favorite_remove', { id: imageDelete.id }, () => setImageDelete(undefined))}>确认删除</button></div>
    </Modal>}
    {edit && <Modal title={edit.id ? `编辑${favoriteTypes[edit.item.kind].name}` : '新建收藏'} close={() => { if (!mutating && !choosingImage) { setEdit(null); setError(''); } }}>
      <form className="stack" onSubmit={save}>
        {!edit.id && <label>类型<select value={edit.item.kind} disabled={choosingImage || mutating}
          onChange={(event) => { const kind = event.target.value as DraftKind; setError(''); setEdit({ ...edit, image: undefined, item: emptyItem(kind) }); }}>
          {editableKinds.map((kind) => <option key={kind} value={kind}>{favoriteTypes[kind].name}</option>)}</select></label>}
        {edit.item.kind === 'image' && <div className="favorite-image-picker">
          <button type="button" className="outline" disabled={choosingImage || mutating} onClick={() => void chooseImage()}><ImageIcon size={16} />{edit.image ? '更换图片' : '选择图片'}</button>
          {edit.image && <img className="clip-image-draft" src={pngUrl(edit.image.png)} alt="待收藏的图片" />}
        </div>}
        <label>{edit.item.kind === 'image' ? '图片名称' : '标题'}{edit.item.kind === 'note' && '（可选）'}<input autoFocus required={edit.item.kind !== 'note'} maxLength={edit.item.kind === 'image' ? 240 : 512} value={edit.item.title}
          onChange={(event) => setEdit({ ...edit, item: { ...edit.item, title: event.target.value } })} /></label>
        {edit.item.kind === 'bookmark' ? <><label>网址
          <input type="url" required maxLength={4096} placeholder="https://example.com" value={edit.item.url}
          onChange={(event) => setEdit({ ...edit, item: { ...edit.item, url: event.target.value, summary: undefined } })} /></label>
          <label>图标网址（可选）<span className="bookmark-address"><span className="type-icon bookmark" role="img" aria-label="图标预览"><BookmarkIcon url={edit.item.iconUrl} size={20} draft /></span>
            <input type="url" maxLength={4096} placeholder="https://example.com/icon.png" value={edit.item.iconUrl ?? ''}
              onChange={(event) => setEdit({ ...edit, item: { ...edit.item, iconUrl: event.target.value } })} /></span></label></>
          : edit.item.kind === 'folder' || edit.item.kind === 'file' ? <label>{edit.item.kind === 'file' ? '文件完整路径' : '文件夹完整路径'}<input required maxLength={16384} value={edit.item.text}
            onChange={(event) => setEdit({ ...edit, item: { ...edit.item, text: event.target.value } })} /></label>
          : edit.item.kind !== 'image' && <label>{edit.item.kind === 'command' ? '终端命令' : '纯文本'}<textarea required maxLength={16384} rows={7} value={edit.item.text}
          onChange={(event) => setEdit({ ...edit, item: { ...edit.item, text: event.target.value, summary: undefined } })} /></label>}
        {edit.item.summary && <FavoriteSummary text={edit.item.summary} />}
        {edit.item.kind !== 'image' && <label>标签（可选）<input placeholder="用逗号分隔" value={edit.tags}
          onChange={(event) => setEdit({ ...edit, tags: event.target.value })} /></label>}
        {profile && <VisibilityField value={edit.item.visibility} device={deviceOnly(edit.item.kind)}
          onChange={(visibility) => setEdit({ ...edit, item: { ...edit.item, visibility } })} />}
        {error && <p className="error" role="alert">{error}</p>}
        <div className="dialog-actions">
          <button type="button" className="outline" disabled={mutating || choosingImage} onClick={() => { setEdit(null); setError(''); }}>取消</button>
          <button className="primary" disabled={mutating || choosingImage || (edit.item.kind === 'image' && !edit.image)}>保存</button>
        </div>
      </form>
    </Modal>}
    {confirmDelete && <Modal title="删除这条内容？" close={() => { if (!mutating) { setConfirmDelete(null); setError(''); } }}>
      <p className="fine">{!profile ? '这条收藏将从本机移除。' : confirmDelete.item?.visibility === 'device' ? '同步后会移除服务端保存的副本。' : '同步后，另一台电脑也会移除这条内容。'}</p>
      {error && <p className="error" role="alert">{error}</p>}
      <div className="dialog-actions"><button className="outline" disabled={mutating} onClick={() => setConfirmDelete(null)}>取消</button>
        <button className="primary delete" disabled={mutating} onClick={async () => {
          if (await mutate('save_item', { id: confirmDelete.id, version: confirmDelete.version, item: null })) setConfirmDelete(null);
        }}>确认删除</button></div>
    </Modal>}
  </div>;
}

function Modal({ title, close, children }: { title: string; close: () => void; children: React.ReactNode }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);
  return <dialog ref={dialog} onCancel={(event) => { event.preventDefault(); close(); }} aria-label={title}>
    <div className="dialog-head"><h2>{title}</h2><button className="icon" aria-label="关闭" onClick={close}><X size={19} /></button></div>{children}
  </dialog>;
}

function LocalPreferences() {
  const ai = useCaptureSettings();
  return <><HistorySettings />{ai}</>;
}

createRoot(document.getElementById('root')!).render(location.hash === '#search' ? <QuickSearch /> : location.hash === '#history' ? <HistoryWindow /> : location.hash === '#clip-preview' ? <ClipHoverWindow /> : location.hash === '#capture-notice' ? <CaptureNotice /> : location.hash === '#ocr-overlay' ? <OcrOverlay /> : <App />);
