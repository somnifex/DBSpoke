import { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react';
import { api, desktop, type Preferences } from './api';

export const defaults: Preferences = {
  silentAutoStart: false, closeBehavior: 'exit', minimizeToTray: false, alwaysShowTrayIcon: false, backgroundReminder: true,
  theme: 'system', density: 'compact', fontSize: 14, uiFontSize: 14, tabSize: 2, wrapLines: false, reduceMotion: false,
  readOnlyDefault: false, rememberRecent: true, recent: [], sidebarWidth: 248, sidebarOpen: true,
  resultsSize: 45, labels: {}, grantTemplates: [],
};
export const PreferencesContext = createContext(defaults);
export function useTargetName(profile: {id: string; name: string}) {
  const environment = useContext(PreferencesContext).labels[profile.id]?.environment;
  return environment ? `【${environment}】${profile.name}` : profile.name;
}
type Change = Partial<Preferences> | ((current: Preferences) => Partial<Preferences>);

// 只允许一次写入在途，拖动分隔条和连续修改只需追加最后一份快照。
export function usePreferences() {
  const [value, setValue] = useState(defaults);
  const [error, setError] = useState('');
  const [ready, setReady] = useState(!desktop);
  const [saving, setSaving] = useState(false);
  const current = useRef(defaults);
  const writing = useRef(false);
  const loading = useRef(false);
  const version = useRef<number | undefined>(undefined);
  const load = useCallback(async () => {
    if (!desktop || writing.current || loading.current) return;
    loading.current = true;
    version.current = undefined;
    setReady(false);
    setError('');
    try {
      const snapshot = await api.preferences();
      version.current = snapshot.revision;
      setValue(current.current = snapshot.preferences);
      setError('');
      setReady(true);
    } catch (failure) {
      setError('设置读取失败。' + String(failure));
    } finally {
      loading.current = false;
    }
  }, []);
  useEffect(() => { void load(); }, [load]);
  const save = useCallback(async () => {
    if (writing.current || version.current === undefined) return false;
    writing.current = true;
    setSaving(true);
    try {
      let snapshot;
      do {
        snapshot = current.current;
        version.current = await api.savePreferences(snapshot, version.current);
      } while (snapshot !== current.current);
      setError('');
      return true;
    } catch (failure) {
      setError('设置已临时生效，未能保存。' + String(failure));
      return false;
    } finally {
      writing.current = false;
      setSaving(false);
    }
  }, []);
  const update = useCallback((change: Change) => {
    if (desktop && version.current === undefined) return;
    const patch = typeof change === 'function' ? change(current.current) : change;
    if (Object.entries(patch).every(([key, next]) => current.current[key as keyof Preferences] === next)) return;
    const next = { ...current.current, ...patch };
    if (!next.rememberRecent) next.recent = [];
    setValue(current.current = next);
    void save();
  }, [save]);
  const rememberClose = useCallback(async (behavior: 'exit' | 'tray') => {
    if (writing.current || version.current === undefined) return false;
    setValue(current.current = { ...current.current, closeBehavior: behavior });
    return await save() && current.current.closeBehavior === behavior;
  }, [save]);
  return { value, update, rememberClose, ready, saving, error, reload: load, retry: ready ? save : load };
}
