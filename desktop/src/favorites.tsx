import { invoke } from '@tauri-apps/api/core';
import { Bookmark, File, Folder, ImageIcon, StickyNote, Terminal } from 'lucide-react';
import { useEffect, useState } from 'react';

export type Visibility = 'shared' | 'device';
export type FavoriteKind = 'bookmark' | 'note' | 'folder' | 'command' | 'file';

export const favoriteTypes = {
  bookmark: { name: '书签', action: '打开网页', icon: Bookmark },
  note: { name: '常用文本', action: '复制文本', icon: StickyNote },
  image: { name: '图片', action: '复制图片', icon: ImageIcon },
  folder: { name: '文件夹', action: '打开文件夹', icon: Folder },
  file: { name: '本机文件', action: '打开文件', icon: File },
  command: { name: '命令', action: '在终端运行', icon: Terminal },
} as const;

export const deviceOnly = (kind: string) => kind === 'folder' || kind === 'command' || kind === 'file';

export function VisibilityField({ value = 'shared', onChange, device = false }: {
  value?: Visibility; onChange: (value: Visibility) => void; device?: boolean;
}) {
  return <label>可见范围<select value={device ? 'device' : value} disabled={device}
    onChange={(event) => onChange(event.target.value as Visibility)}>
    <option value="shared">所有设备可见</option><option value="device">仅本机可见</option>
  </select></label>;
}

const icons = new Map<string, Promise<string | null>>();

function iconAddress(url?: string, discover = false) {
  if (!url) return;
  try {
    const address = new URL(url);
    if (!['https:', 'http:'].includes(address.protocol) || address.username || address.password) return;
    address.hash = '';
    if (discover) address.search = '';
    return address.href;
  } catch { return; }
}

export function BookmarkIcon({ url, page, size, draft = false }: { url?: string; page?: string; size: number; draft?: boolean }) {
  const direct = iconAddress(url);
  const address = direct ?? iconAddress(page, true);
  const discover = !direct;
  const cacheKey = `${discover ? 'page' : 'icon'}:${address}`;
  const [loaded, setLoaded] = useState<{ key: string; image: string }>();
  useEffect(() => {
    if (!address) return;
    let active = true;
    const timer = window.setTimeout(() => {
      let pending = icons.get(cacheKey);
      if (!pending) {
        pending = invoke<string | null>('bookmark_icon', { url: address, discover }).catch(() => null).then((image) => {
          if (!image) icons.delete(cacheKey);
          return image;
        });
        icons.set(cacheKey, pending);
      }
      void pending.then((image) => { if (active && image) setLoaded({ key: cacheKey, image }); });
    }, draft ? 400 : 0);
    return () => { active = false; window.clearTimeout(timer); };
  }, [address, cacheKey, discover, draft]);
  return loaded && loaded.key === cacheKey ? <img className="bookmark-icon" src={loaded.image} width={size} height={size} alt="" />
    : <Bookmark size={size} aria-hidden="true" />;
}
