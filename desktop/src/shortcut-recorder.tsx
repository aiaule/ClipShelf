import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useEffect, useRef, useState, type KeyboardEvent } from 'react';

const modifierKey = /^(Alt|Control|Meta|Shift)(Left|Right)$/;
const shortcutKey = /^(Key[A-Z]|Digit[0-9]|F([1-9]|1[0-9]|2[0-4])|Arrow(Down|Left|Right|Up)|Numpad([0-9]|Add|Decimal|Divide|Enter|Equal|Multiply|Subtract)|Backquote|Backslash|Backspace|BracketLeft|BracketRight|Comma|Delete|End|Enter|Equal|Escape|Home|Insert|Minus|PageDown|PageUp|Period|Quote|Semicolon|Slash|Space|Tab)$/;
const isMac = /Mac/.test(navigator.platform);
const macKeys: Record<string, string> = { ctrl: '⌃', control: '⌃', alt: '⌥', option: '⌥', shift: '⇧', cmd: '⌘', command: '⌘', super: '⌘' };
const nativeKeys: Record<string, string> = { shift: 'Shift', control: 'Ctrl', alt: 'Alt', super: isMac ? 'Cmd' : 'Super' };

export function ShortcutRecorder({ id, label, value, disabled, onChange, onRecordingChange }: {
  id: string; label: string; value: string | null; disabled?: boolean;
  onChange: (shortcut: string) => void; onRecordingChange: (recording: boolean) => void;
}) {
  const [recording, setRecording] = useState(false);
  const [invalid, setInvalid] = useState(false);
  const [error, setError] = useState('');
  const current = useRef({ onChange, onRecordingChange });
  current.current = { onChange, onRecordingChange };
  function arm(next: boolean) {
    setRecording(next);
    onRecordingChange(next);
    setInvalid(false);
    setError('');
  }

  useEffect(() => {
    if (!recording) return;
    const recorder = crypto.randomUUID();
    let active = true;
    const subscription = listen<[string, string]>('shortcut-recorded', ({ payload: [source, key] }) => {
      if (!active || source !== recorder || document.activeElement?.id !== id) return;
      const shortcut = key.split('+').map((part) => nativeKeys[part] ?? part.replace(/^(Key|Digit)/, '')).join('+');
      current.current.onChange(shortcut);
      setRecording(false);
      current.current.onRecordingChange(false);
    });
    const armed = subscription.then(async () => {
      if (active) await invoke('set_shortcut_recording', { recorder, recording: true });
    });
    void armed.catch((failure) => { if (active) setError(String(failure)); });
    return () => {
      active = false;
      void subscription.then((stop) => stop()).catch(console.error);
      void armed.finally(() => invoke('set_shortcut_recording', { recorder, recording: false })).catch(console.error);
    };
  }, [id, recording]);
  function onKeyDown(event: KeyboardEvent<HTMLButtonElement>) {
    if (!recording) return;
    const modifiers = [event.ctrlKey && 'Ctrl', event.altKey && 'Alt', event.shiftKey && 'Shift', event.metaKey && (isMac ? 'Cmd' : 'Super')].filter(Boolean);
    if (event.code === 'Tab' && !event.ctrlKey && !event.altKey && !event.metaKey) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.repeat || event.nativeEvent.isComposing || modifierKey.test(event.code)) return;
    if (event.code === 'Escape' && !modifiers.length) { arm(false); return; }
    if (!modifiers.length || !shortcutKey.test(event.code) || event.getModifierState('AltGraph')) {
      setInvalid(true);
      return;
    }
    onChange([...modifiers, event.code.replace(/^(Key|Digit)/, '')].join('+'));
    arm(false);
  }

  return <div className="shortcut-entry">
    <button id={id} type="button" className="outline shortcut-recorder" disabled={disabled} data-recording={recording}
      aria-label={`${label}，${recording ? '正在录入' : value ?? '录入快捷键'}`} aria-describedby={recording ? `${id}-hint` : undefined}
      onBlur={() => { if (recording) arm(false); }} onKeyDown={onKeyDown} onClick={(event) => {
        event.currentTarget.focus();
        arm(!recording);
      }}>{recording ? '正在录入…' : value ? value.split('+').map((key, index) => <kbd key={index}>{(isMac && macKeys[key.toLowerCase()]) || key.replace(/^(Key|Digit)(?=[A-Z0-9]$)/, '')}</kbd>) : '录入快捷键'}</button>
    {recording && <small className={error ? 'error' : 'fine'} id={`${id}-hint`} role="status">{error || (invalid ? '请同时按住修饰键和一个可用按键。' : '按下组合键，按 Esc 取消。')}</small>}
  </div>;
}
