import { invoke, isTauri } from '@tauri-apps/api/core';
import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { ShortcutRecorder } from './shortcut-recorder';
import { PreferenceRow, PreferenceStatus, type PreferenceFeedback } from './preferences';

const actions = { clipboard: '打开剪贴板', favorite: '快捷收藏', ocr: '框选取字', search: '快捷搜索' } as const;
type Action = keyof typeof actions;
type Key = { code: string; label: string };
type Binding = { action: Action; prefix: Key; key: Key };
type Status = 'disabled' | 'permission' | 'starting' | 'active' | 'unavailable';
type Preferences = { bindings: Binding[]; status: Status };
type Recording = { action: Action; id: string; ready: Promise<void>; armed: boolean; prefix?: Key };
type SearchKey = 'option' | 'control' | 'shift';
type SearchStatus = 'active' | 'starting' | 'unavailable' | 'ready' | 'permission' | 'unsupported';
type Ordinary = { shortcut: string | null; shortcutError: string | null };
type Draft = { mode: 'ordinary'; value: string | null } | { mode: 'extended'; value?: Binding };

const descriptions = {
  clipboard: '从其他应用呼出剪贴板小窗。',
  favorite: '有选区就收藏文字。Chrome 没有选区时收藏当前网页。',
  ocr: '拖出截图框，在本机识别文字并直接复制。',
  search: '也能从菜单栏或主窗口打开。',
};

const statusLabel: Record<Status, string> = { disabled: '未启用', permission: '待授权', starting: '正在启用', active: '已启用', unavailable: '暂不可用' };
const caps: Record<string, string> = { Backquote: '`', IntlBackslash: '§', IntlYen: '¥', IntlRo: 'ろ', Minus: '-', Equal: '=', BracketLeft: '[', BracketRight: ']', Backslash: '\\', Semicolon: ';', Quote: "'", Comma: ',', Period: '.', Slash: '/', Space: '空格' };

function keycap(event: KeyboardEvent): Key | undefined {
  const { code, key } = event;
  const fallback = caps[code] ?? (/^(Key[A-Z]|Digit[0-9])$/.test(code) ? code.slice(-1) : undefined);
  if (!fallback) return undefined;
  const label = code === 'Space' || Array.from(key).length !== 1 ? fallback : key.toUpperCase();
  return { code, label };
}

export function ShortcutSettings({ clipboard, searchKey, refreshHistory }: { clipboard: Ordinary; searchKey: SearchKey; refreshHistory: () => Promise<void> }) {
  const mac = /Mac/.test(navigator.platform);
  const nativeHotkeys = mac || /Win/i.test(navigator.platform);
  const [preferences, setPreferences] = useState<Preferences>();
  const [ordinary, setOrdinary] = useState<Partial<Record<'favorite' | 'ocr', Ordinary>>>({});
  const [searchStatus, setSearchStatus] = useState<SearchStatus>();
  const [drafts, setDrafts] = useState<Partial<Record<Action, Draft>>>({});
  const [recording, setRecording] = useState<{ action: Action; hint: string }>();
  const [ordinaryRecording, setOrdinaryRecording] = useState(false);
  const [feedback, setFeedback] = useState<Partial<Record<Action, PreferenceFeedback>>>({});
  const [loadError, setLoadError] = useState('');
  const [busy, setBusy] = useState<Action>();
  const session = useRef<Recording | null>(null);
  const revision = useRef(0);

  function stop() {
    const active = session.current;
    if (!active) return;
    session.current = null;
    void active.ready.then(() => invoke('set_shortcut_recording', { recorder: active.id, recording: false }), () => undefined).catch(console.error);
  }

  useEffect(() => {
    if (!isTauri()) return;
    let live = true;
    const failed = (error: unknown) => { if (live) setLoadError(String(error)); };
    for (const [action, command] of [['favorite', 'capture_shortcut_preferences'], ['ocr', 'ocr_preferences']] as const) {
      void invoke<Ordinary>(command).then(value => {
        if (live) setOrdinary(previous => ({ ...previous, [action]: value }));
      }, failed);
    }
    const refresh = () => {
      const ticket = ++revision.current;
      void invoke<Preferences>('extended_hotkey_preferences').then(value => {
        if (live && revision.current === ticket) setPreferences(value);
      }, failed);
      void invoke<SearchStatus>('quick_search_shortcut_status').then(value => {
        if (live && revision.current === ticket) setSearchStatus(value);
      }, failed);
    };
    if (!nativeHotkeys) return () => { live = false; };
    refresh();
    const interval = window.setInterval(refresh, 1200);
    window.addEventListener('focus', refresh);
    const blur = () => { stop(); setRecording(undefined); };
    window.addEventListener('blur', blur);
    return () => { live = false; stop(); window.clearInterval(interval); window.removeEventListener('focus', refresh); window.removeEventListener('blur', blur); };
  }, [nativeHotkeys]);

  function report(action: Action, value?: PreferenceFeedback) { setFeedback(previous => ({ ...previous, [action]: value })); }

  function edit(action: Action, draft: Draft) {
    setDrafts(previous => ({ ...previous, [action]: draft }));
    report(action);
  }

  function cancel() { stop(); setRecording(undefined); }

  function begin(action: Action) {
    if (session.current?.action === action) { cancel(); return; }
    stop();
    const id = crypto.randomUUID();
    const ready = invoke<void>('set_shortcut_recording', { recorder: id, recording: true });
    const current: Recording = { action, id, ready, armed: false };
    session.current = current;
    setRecording({ action, hint: '正在准备录入…' });
    report(action);
    void ready.then(() => {
      if (session.current !== current) return;
      current.armed = true;
      setRecording({ action, hint: '先轻按前缀键，不用长按。按 Esc 取消。' });
    }, error => {
      if (session.current !== current) return;
      cancel();
      report(action, { message: String(error), failed: true });
    });
  }

  function onKeyDown(event: KeyboardEvent<HTMLButtonElement>, action: Action) {
    const current = session.current;
    if (current?.action !== action) return;
    if (event.code === 'Tab') { cancel(); return; }
    event.preventDefault(); event.stopPropagation();
    if (event.code === 'Escape') { cancel(); return; }
    if (!current.armed || event.repeat) return;
    const key = !event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey ? keycap(event) : undefined;
    if (!key) { setRecording({ action, hint: '请选择字母、数字、标点或空格。' }); return; }
    if (!current.prefix) {
      current.prefix = key;
      setRecording({ action, hint: `已选 ${key.label}，按下第二颗键。` });
      return;
    }
    if (current.prefix.code === key.code) {
      setRecording({ action, hint: '第二颗键不能和前缀键相同。' });
      return;
    }
    if (preferences?.bindings.some(binding => binding.action !== action && binding.prefix.code === current.prefix?.code && binding.key.code === key.code)) {
      setRecording({ action, hint: '这个组合已绑定其他功能，请换第二颗键。' });
      return;
    }
    edit(action, { mode: 'extended', value: { action, prefix: current.prefix, key } });
    cancel();
  }

  async function update(action: Action, task: () => Promise<void>) {
    setBusy(action); report(action);
    ++revision.current;
    try {
      await task();
    } catch (error) { report(action, { message: String(error), failed: true }); }
    finally { setBusy(undefined); }
  }

  async function refreshExtended(command = 'extended_hotkey_preferences', payload?: Record<string, unknown>) {
    const value = await invoke<Preferences>(command, payload);
    ++revision.current;
    setPreferences(value);
  }

  function save(action: Action, draft: Draft) {
    return update(action, async () => {
      if (draft.mode === 'extended') {
        await refreshExtended('save_extended_hotkey', { binding: draft.value });
      } else {
        switch (action) {
          case 'clipboard':
            await invoke('save_clipboard_shortcut', { shortcut: draft.value });
            await refreshHistory();
            break;
          case 'search':
            await invoke('save_search_shortcut', { key: draft.value });
            await refreshHistory();
            break;
          case 'favorite':
          case 'ocr':
            await invoke(action === 'favorite' ? 'save_capture_shortcut' : 'set_ocr_shortcut', { shortcut: draft.value });
            setOrdinary(previous => ({ ...previous, [action]: { shortcut: draft.value, shortcutError: null } }));
            break;
        }
        if (nativeHotkeys) await refreshExtended();
      }
      setDrafts(previous => ({ ...previous, [action]: undefined }));
      report(action, { message: '已保存启动方式' });
    });
  }

  return <>
    {loadError && <p className="error preference-inset" role="alert">{loadError}</p>}
    {(Object.keys(actions) as Action[]).filter(action => action !== 'search' || nativeHotkeys).map(action => {
      const regular = action === 'clipboard' ? clipboard : action === 'search' ? { shortcut: searchKey, shortcutError: null } : ordinary[action];
      if (!regular || (nativeHotkeys && !preferences)) return null;
      const binding = preferences?.bindings.find(binding => binding.action === action);
      const original: Draft = binding ? { mode: 'extended', value: binding } : { mode: 'ordinary', value: regular.shortcut };
      const draft = drafts[action] ?? original;
      const active = recording?.action === action;
      const editing = !!recording || ordinaryRecording;
      const canClear = action === 'ocr' || action === 'favorite';
      const configured = draft.mode === 'extended' ? !!draft.value : draft.value !== null || canClear;
      const dirty = draft.mode !== original.mode || (draft.mode === 'extended' && original.mode === 'extended'
        ? draft.value?.prefix.code !== original.value?.prefix.code || draft.value?.key.code !== original.value?.key.code
        : draft.value !== original.value);
      const status = preferences?.status;
      return <PreferenceRow key={action} title={actions[action]} description={action === 'search' && !mac ? '也能从系统托盘或主窗口打开。' : descriptions[action]}>
        <div className="preference-actions">
          {nativeHotkeys && <select aria-label={`${actions[action]}启动方式`} value={draft.mode} disabled={!!busy || editing} onChange={event => edit(action, event.target.value === 'extended' ? { mode: 'extended', value: binding } : { mode: 'ordinary', value: regular.shortcut })}>
            <option value="ordinary">{action === 'search' ? '双按修饰键' : '普通快捷键'}</option>
            <option value="extended">扩展热键</option>
          </select>}
          {draft.mode === 'extended' ? <button type="button" className="outline shortcut-recorder" data-recording={active} aria-label={`${actions[action]}扩展热键`} disabled={!!busy || ordinaryRecording} onBlur={() => { if (session.current?.action === action) cancel(); }} onClick={event => {
            event.currentTarget.focus();
            begin(action);
          }} onKeyDown={event => onKeyDown(event, action)}>
            {active ? '正在录入…' : draft.value ? <><kbd>{draft.value.prefix.label}</kbd><kbd>{draft.value.key.label}</kbd></> : '录入组合'}
          </button> : action === 'search' ? <select aria-label="双按修饰键" value={draft.value ?? searchKey} disabled={!!busy || editing} onChange={event => edit(action, { mode: 'ordinary', value: event.target.value })}>
            <option value="option">{mac ? '⌥ Option' : 'Alt'}</option><option value="control">{mac ? '⌃ Control' : 'Ctrl'}</option><option value="shift">{mac ? '⇧ Shift' : 'Shift'}</option>
          </select> : <ShortcutRecorder id={`${action}-shortcut`} label={actions[action]} value={draft.value} disabled={!!busy || !!recording} onRecordingChange={setOrdinaryRecording} onChange={value => edit(action, { mode: 'ordinary', value })} />}
          <button type="button" className="outline" disabled={!!busy || editing || !configured || (!dirty && !(draft.mode === 'ordinary' && regular.shortcutError))} onClick={() => void save(action, draft)}>保存</button>
          {canClear && !!draft.value && <button type="button" className="plain" disabled={!!busy || editing} onClick={() => edit(action, { mode: 'ordinary', value: null })}>清除</button>}
        </div>
        {dirty && !editing && <small className="fine">{draft.mode === 'ordinary' && !draft.value ? '保存后关闭此快捷键。' : '尚未保存，原启动方式仍然有效。'}</small>}
        {draft.mode === 'extended' && !active && <small className="fine">按住前缀至少 200 毫秒，再按第二颗键。</small>}
        {active && <small className="fine" role="status">{recording.hint}</small>}
        {draft.mode === 'extended' && original.mode === 'extended' && status && <div className="preference-actions">
          <span className="permission-badge" data-active={status === 'active'}>{statusLabel[status]}</span>
          {(status === 'permission' || status === 'unavailable') && <button type="button" className="outline" disabled={!!busy || editing} onClick={() => void update(action, () => refreshExtended('enable_extended_hotkeys'))}>{status === 'permission' ? '请求辅助功能权限' : '重试启用'}</button>}
        </div>}
        {action === 'search' && draft.mode === 'ordinary' && original.mode === 'ordinary' && searchStatus && <div className="preference-actions">
          <span className="permission-badge" data-active={searchStatus === 'active'}>{searchStatus === 'permission' ? '未授权' : searchStatus === 'active' ? '已启用' : searchStatus === 'starting' ? '正在启用' : searchStatus === 'unavailable' ? '暂不可用' : '已授权'}</span>
          {searchStatus !== 'active' && searchStatus !== 'starting' && <button type="button" className="outline" disabled={!!busy || editing} onClick={() => void update(action, () => invoke('enable_quick_search_shortcut'))}>{searchStatus === 'permission' ? '请求输入监控权限' : '启用双按快捷键'}</button>}
        </div>}
        {draft.mode === 'ordinary' && original.mode === 'ordinary' && regular.shortcutError && <p className="error" role="alert">{regular.shortcutError}</p>}
        <PreferenceStatus feedback={feedback[action]} />
      </PreferenceRow>;
    })}
  </>;
}
