import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Check, CircleAlert, Sparkles } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useClipShelfTheme } from './history';
import { PreferenceGroup, PreferenceRow, PreferenceStatus, PreferenceToggle, type PreferenceFeedback } from './preferences';

type AiSettings = { enabled: boolean; baseUrl: string; model: string };
type Preferences = { ai: AiSettings; hasKey: boolean };
type Notice = { id: number; message: string; error: boolean };

export function useCaptureSettings() {
  const [values, setValues] = useState<Preferences>();
  const [key, setKey] = useState('');
  const [clearKey, setClearKey] = useState(false);
  const [busy, setBusy] = useState(false);
  const [aiFeedback, setAiFeedback] = useState<PreferenceFeedback>();
  const refresh = () => invoke<Preferences>('capture_preferences');
  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    void refresh().then((data) => { if (active) setValues(data); },
      (error: unknown) => { if (active) setAiFeedback({ message: String(error), failed: true }); });
    return () => { active = false; };
  }, []);

  async function run(task: () => Promise<void>, message: string) {
    setBusy(true); setAiFeedback(undefined);
    try { await task(); setAiFeedback({ message }); }
    catch (error) { setAiFeedback({ message: String(error), failed: true }); }
    finally { setBusy(false); }
  }

  return <PreferenceGroup id="capture-ai-preferences" title="AI 整理" icon={<Sparkles size={17} />}>
    {values ? <form onSubmit={(event) => {
        event.preventDefault();
        if (busy) return;
        void run(async () => {
          await invoke('save_capture_ai', { ai: values.ai, apiKey: clearKey ? '' : key.trim() || null });
          const current = await refresh();
          setValues(current);
          setKey(''); setClearKey(false);
        }, 'AI 设置已保存');
      }}>
        <PreferenceRow title="收藏时用 AI 整理" description="选中文字或公开正文会发给模型。读不到正文时，只发送网页标题和域名生成标签。">
          <PreferenceToggle label="收藏时用 AI 整理" checked={values.ai.enabled} disabled={!!busy}
            onChange={(enabled) => setValues({ ...values, ai: { ...values.ai, enabled } })} />
        </PreferenceRow>
        <PreferenceRow id="ai-endpoint-label" title="接口地址"><input aria-labelledby="ai-endpoint-label" type="url" required={values.ai.enabled} disabled={!!busy} value={values.ai.baseUrl}
          onChange={(event) => setValues({ ...values, ai: { ...values.ai, baseUrl: event.target.value } })} /></PreferenceRow>
        <PreferenceRow id="ai-model-label" title="模型"><input aria-labelledby="ai-model-label" required={values.ai.enabled} disabled={!!busy} maxLength={256} value={values.ai.model}
          onChange={(event) => setValues({ ...values, ai: { ...values.ai, model: event.target.value } })} /></PreferenceRow>
        <PreferenceRow id="ai-key-label" title="API 密钥" description="仅保存在本机系统钥匙串。"><input aria-labelledby="ai-key-label" type="password" autoComplete="off" disabled={!!busy || clearKey} value={key} maxLength={4096}
          placeholder={values.hasKey ? '已保存，留空不修改' : '未设置'} onChange={(event) => setKey(event.target.value)} />
          {values.hasKey && <label className="preference-inline-check"><input type="checkbox" checked={clearKey} disabled={!!busy}
            onChange={(event) => setClearKey(event.target.checked)} />保存时清除密钥</label>}
        </PreferenceRow>
        <div className="preference-footer">
          <PreferenceStatus feedback={aiFeedback} />
          <button className="plain" type="button" disabled={!!busy} onClick={() => void run(() => invoke('test_capture_ai'), '连接成功，已收到标题、摘要和标签')}>测试已保存的连接</button>
          <button className="outline" disabled={!!busy}>保存 AI 设置</button>
        </div>
    </form> : aiFeedback ? <PreferenceStatus feedback={aiFeedback} /> : <p className="fine preference-inset">正在读取 AI 设置…</p>}
  </PreferenceGroup>;
}

export function CaptureNotice() {
  useClipShelfTheme();
  const [notice, setNotice] = useState<Notice | null>(null);
  useEffect(() => {
    let active = true;
    let version = 0;
    const load = () => {
      const current = ++version;
      void invoke<Notice | null>('capture_notice').then((value) => {
        if (active && version === current) setNotice(value);
      }).catch(console.error);
    };
    const subscription = listen('capture-notice-changed', load).then((stop) => {
      if (active) load();
      return stop;
    });
    return () => { active = false; void subscription.then((stop) => stop()).catch(console.error); };
  }, []);
  useEffect(() => {
    if (!notice) return;
    void invoke('present_capture_notice', { id: notice.id, visible: true }).catch(console.error);
    const timer = window.setTimeout(() => {
      void invoke('present_capture_notice', { id: notice.id, visible: false }).catch(console.error);
      setNotice((current) => current?.id === notice.id ? null : current);
    }, 3100);
    return () => window.clearTimeout(timer);
  }, [notice]);
  if (!notice) return null;
  return <div className="capture-notice" role="status">{notice.error ? <CircleAlert size={18} /> : <Check size={18} />}<span>{notice.message}</span></div>;
}

export function FavoriteSummary({ text }: { text: string }) {
  return <details className="favorite-summary">
    <summary><Sparkles size={14} />AI 摘要</summary><p>{text}</p>
  </details>;
}
