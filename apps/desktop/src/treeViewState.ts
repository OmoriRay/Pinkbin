import type { Node } from './types';

const key = 'pinkbin.tree-expansion.v1';

export function restoreTreeExpansion(root: Node, rootKey: string | null): Set<string> {
  const initial = new Set(root.is_dir ? [root.path] : []);
  if (!rootKey) return initial;
  let wanted: Set<string>;
  try {
    const saved = JSON.parse(sessionStorage.getItem(key) || 'null');
    if (saved?.rootKey !== rootKey || !Array.isArray(saved.paths)) return initial;
    wanted = new Set(saved.paths);
  } catch { return initial; }

  const expanded = new Set<string>();
  function visit(node: Node) {
    if (!node.is_dir) return;
    if (wanted.delete(node.path)) expanded.add(node.path);
    if (wanted.size) node.children.forEach(visit);
  }
  visit(root);
  return expanded;
}

export function saveTreeExpansion(rootKey: string | null, paths: ReadonlySet<string> = new Set()) {
  try {
    if (rootKey) sessionStorage.setItem(key, JSON.stringify({ rootKey, paths: [...paths] }));
    else sessionStorage.removeItem(key);
  } catch { console.warn('无法暂存文件树的展开状态。'); }
}
