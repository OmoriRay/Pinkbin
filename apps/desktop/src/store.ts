import { create } from 'zustand';
import type { Node } from './types';

export interface ChatTurn {
  id: string;
  role: 'user' | 'assistant' | 'system';
  text: string;
  pending?: boolean;
  failed?: boolean;
  requestStartedAt?: number;
  durationMs?: number;
  overviewKey?: string;
}

export interface ChatSession {
  turns: ChatTurn[];
  busy: boolean;
}

interface AppState {
  root: Node | null;
  rootKey: string | null;
  selectedPath: string | null;
  chat: ChatSession;

  setRoot: (n: Node | null, key?: string) => void;
  selectPath: (p: string | null) => void;
  pushChatTurn: (t: ChatTurn) => void;
  patchChatTurn: (id: string, patch: Partial<ChatTurn>) => void;
  setChatBusy: (b: boolean) => void;
  resetChat: () => void;
  clearScan: () => void;
}

const chatKey = 'pinkbin.chat-session.v1';
function restoreChat(): ChatSession {
  try {
    const saved = JSON.parse(sessionStorage.getItem(chatKey) || 'null');
    if (Array.isArray(saved) && saved.every(turn =>
      typeof turn?.id === 'string' && typeof turn.text === 'string'
      && ['user', 'assistant', 'system'].includes(turn.role),
    )) {
      return { busy: false, turns: saved.map(turn => turn.pending
        ? { ...turn, pending: false, failed: true, text: '刷新中断了这次 AI 请求，请重新发送。', requestStartedAt: undefined }
        : turn) };
    }
  } catch { /* Missing or unreadable session data starts a new conversation. */ }
  return { turns: [], busy: false };
}

export const useStore = create<AppState>((set) => ({
  root: null,
  rootKey: null,
  selectedPath: null,
  chat: restoreChat(),

  setRoot: (root, key) => set({ root, rootKey: root ? key ?? null : null }),
  selectPath: (selectedPath) => set({ selectedPath }),
  pushChatTurn: (t) => set((s) => ({ chat: { ...s.chat, turns: [...s.chat.turns, t] } })),
  patchChatTurn: (id, patch) =>
    set((s) => ({
      chat: {
        ...s.chat,
        turns: s.chat.turns.map((t) => (t.id === id ? { ...t, ...patch } : t)),
      },
    })),
  setChatBusy: (b) => set((s) => ({ chat: { ...s.chat, busy: b } })),
  resetChat: () => set({ chat: { turns: [], busy: false } }),
  clearScan: () => set({ root: null, rootKey: null, selectedPath: null }),
}));

useStore.subscribe((state, previous) => {
  if (state.chat.turns === previous.chat.turns) return;
  try { sessionStorage.setItem(chatKey, JSON.stringify(state.chat.turns)); }
  catch { console.warn('无法暂存对话，刷新后可能需要重新提问。'); }
});
