import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './env';

export function revealInExplorer(path: string): Promise<void> {
  return isTauri ? invoke('reveal_in_explorer', { path }) : Promise.resolve();
}
