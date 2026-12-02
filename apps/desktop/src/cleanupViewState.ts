export type CleanupView = 'disk' | 'scan' | 'history';
interface CleanupViewState { open: boolean; view: CleanupView }
const key = 'pinkbin.cleanup-view.v1';

export function loadCleanupView(): CleanupViewState | null {
  try {
    const saved = JSON.parse(sessionStorage.getItem(key) || 'null');
    return typeof saved?.open === 'boolean' && ['disk', 'scan', 'history'].includes(saved.view)
      ? { open: saved.open, view: saved.view }
      : null;
  } catch { return null; }
}

export function saveCleanupView(change: Partial<CleanupViewState>) {
  try {
    const current = loadCleanupView() ?? { open: false, view: 'disk' };
    sessionStorage.setItem(key, JSON.stringify({ ...current, ...change }));
  } catch { console.warn('无法暂存清理页签，刷新后可能需要重新打开。'); }
}
