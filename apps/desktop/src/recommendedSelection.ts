import type { RecommendedGroup } from './diskCleanerApi';

const key = 'pinkbin.recommended-selection.v1';
export function restoreRecommendedSelection(planId: string, groups: readonly RecommendedGroup[]) {
  const ids = groups.map(group => group.id);
  return restoreSelection(key, planId, ids, ids);
}
export function restoreSelection(storageKey: string, planId: string, availableIds: readonly string[], defaultIds: readonly string[] = []) {
  const available = new Set(availableIds);
  try {
    const stored = JSON.parse(sessionStorage.getItem(storageKey) || 'null');
    if (stored?.planId === planId) {
      return new Set<string>(Array.isArray(stored.ids) ? stored.ids.filter((id: unknown) => typeof id === 'string' && available.has(id)) : []);
    }
  } catch { return new Set<string>(); }
  return new Set(defaultIds.filter(id => available.has(id)));
}
export function saveRecommendedSelection(planId: string, ids: ReadonlySet<string>) {
  return saveSelection(key, planId, ids);
}
export function saveSelection(storageKey: string, planId: string, ids: ReadonlySet<string>) {
  try { sessionStorage.setItem(storageKey, JSON.stringify({ planId, ids: [...ids] })); return true; }
  catch { return false; }
}
export function selectedRecommendationTotals(groups: readonly RecommendedGroup[], ids: ReadonlySet<string>) {
  return groups.reduce((total, group) => ids.has(group.id) ? { files: total.files + group.file_count, bytes: total.bytes + group.bytes } : total, { files: 0, bytes: 0 });
}
