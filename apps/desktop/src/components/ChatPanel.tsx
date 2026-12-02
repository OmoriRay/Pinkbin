import { useEffect, useRef, useState } from 'react';
import { Send, X, MessageSquare, Sparkles, Folder, File, ImagePlus } from 'lucide-react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { isTauri } from '../env';
import { useStore } from '../store';
import { formatBytes } from '../format';
import { freeChat, overviewChat } from '../advisorClient';
import type { Node } from '../types';
import { ReplyTiming } from './ReplyTiming';

function errorText(error: unknown): string {
  return (error instanceof Error ? error.message : String(error)).replace(/^Error:\s*/i, '');
}

function uid() {
  return Math.random().toString(36).slice(2);
}

function findNodeByPath(root: Node | null, path: string): Node | null {
  if (!root) return null;
  if (root.path === path) return root;
  for (const c of root.children) {
    const f = findNodeByPath(c, path);
    if (f) return f;
  }
  return null;
}

function describeNode(node: Node) {
  return {
    path: node.path,
    name: node.name,
    size: formatBytes(node.size),
    is_dir: node.is_dir,
    file_count: node.file_count,
    top_extensions: node.top_extensions.slice(0, 6),
    sample_children: node.children.slice(0, 8).map(child => ({
      name: child.name, size: formatBytes(child.size), is_dir: child.is_dir,
    })),
  };
}

interface DroppedFile {
  path: string;
  name: string;
  scanPath?: string;
  snapshot?: ReturnType<typeof describeNode>;
}

function buildOverviewSummary(root: Node) {
  const flatten = (n: Node, depth: number, out: { path: string; name: string; size: number; depth: number; is_dir: boolean }[]) => {
    if (depth > 0) {
      out.push({ path: n.path, name: n.name, size: n.size, depth, is_dir: n.is_dir });
    }
    if (depth < 2) {
      for (const c of n.children ?? []) flatten(c, depth + 1, out);
    }
  };
  const all: { path: string; name: string; size: number; depth: number; is_dir: boolean }[] = [];
  flatten(root, 0, all);
  all.sort((a, b) => b.size - a.size);
  const top = all.slice(0, 25).map((x) => ({
    path: x.path,
    name: x.name,
    size_human: formatBytes(x.size),
    size_bytes: x.size,
    depth: x.depth,
    kind: x.is_dir ? 'dir' : 'file',
  }));
  return {
    root: root.path,
    total_size_human: formatBytes(root.size),
    total_files: root.file_count,
    top_entries: top,
  };
}

export function ChatPanel() {
  const root = useStore((s) => s.root);
  const rootKey = useStore((s) => s.rootKey);
  const chat = useStore((s) => s.chat);
  const pushTurn = useStore((s) => s.pushChatTurn);
  const patchTurn = useStore((s) => s.patchChatTurn);
  const setBusy = useStore((s) => s.setChatBusy);
  const resetChat = useStore((s) => s.resetChat);

  const [input, setInput] = useState('');
  const [pendingDrops, setPendingDrops] = useState<DroppedFile[]>([]);
  const [pendingImages, setPendingImages] = useState<{ id: string; name: string; dataUrl: string; mimeType: string }[]>([]);
  const [dropping, setDropping] = useState(false);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const scrollerRef = useRef<HTMLDivElement>(null);
  const overviewFiredFor = useRef(new WeakSet<Node>());
  const overviewKeys = useRef(new Map<string, number>());
  const requestInFlight = useRef(false);

  // Wait for an ongoing conversation request, then summarize each scan once.
  useEffect(() => {
    if (!root || chat.busy || requestInFlight.current) return;
    if (rootKey) {
      const keys = overviewKeys.current;
      if (keys.has(rootKey) || chat.turns.some(turn => turn.overviewKey === rootKey)) return;
      const now = Date.now();
      // Remember identities only, never another copy of a tree or AI response.
      // Old identities cannot be returned by the backend after its 15-minute TTL.
      for (const [key, at] of keys) if (now - at > 15 * 60 * 1000) keys.delete(key);
      keys.set(rootKey, now);
      if (keys.size > 256) keys.delete(keys.keys().next().value!);
    } else {
      if (overviewFiredFor.current.has(root)) return;
      overviewFiredFor.current.add(root);
    }
    void runOverview(root, rootKey);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [root, rootKey, chat.busy]);

  useEffect(() => {
    scrollerRef.current?.scrollTo({ top: scrollerRef.current.scrollHeight, behavior: 'smooth' });
  }, [chat.turns.length, chat.busy]);

  const runOverview = async (r: Node, key: string | null) => {
    if (requestInFlight.current) return;
    requestInFlight.current = true;
    const requestStartedAt = performance.now();
    setBusy(true);
    const turnId = uid();
    pushTurn({
      id: turnId,
      role: 'assistant',
      text: `已扫描 ${r.path}（${formatBytes(r.size)}，${r.file_count.toLocaleString()} 个文件），正在生成总览…`,
      pending: true,
      requestStartedAt,
      overviewKey: key ?? undefined,
    });
    try {
      const summary = buildOverviewSummary(r);
      const reply = await overviewChat(summary);
      patchTurn(turnId, { text: reply, pending: false, durationMs: performance.now() - requestStartedAt });
    } catch (e) {
      patchTurn(turnId, {
        text: `未能生成总览：${errorText(e)}`,
        pending: false,
        failed: true,
        durationMs: performance.now() - requestStartedAt,
      });
    } finally {
      requestInFlight.current = false;
      setBusy(false);
    }
  };

  const askFollowUp = async () => {
    if (chat.busy || requestInFlight.current) return;
    const text = input.trim();
    if (!text && pendingDrops.length === 0 && pendingImages.length === 0) return;
    requestInFlight.current = true;
    const requestStartedAt = performance.now();
    setInput('');
    const drops = pendingDrops.slice();
    const images = pendingImages.slice();
    setPendingDrops([]);
    setPendingImages([]);

    const dropDesc = drops.length > 0 ? `（关于：${drops.map((d) => d.path).join('、')}）` : '';
    const imgDesc = images.length > 0 ? `（带 ${images.length} 张图片）` : '';
    const userText = [text, dropDesc, imgDesc].filter(Boolean).join('\n');
    pushTurn({ id: uid(), role: 'user', text: userText });
    setBusy(true);
    const turnId = uid();
    pushTurn({ id: turnId, role: 'assistant', text: '等待回复…', pending: true, requestStartedAt });

    try {
      const ctx = drops.map(drop => {
        const current = findNodeByPath(root, drop.path);
        if (current) return { ...describeNode(current), source: '当前扫描快照' };
        if (drop.snapshot) {
          return { ...drop.snapshot, source: '拖入时的旧扫描快照，当前扫描未核对', scan_path: drop.scanPath };
        }
        return { path: drop.path, name: drop.name, source: '用户拖入的路径，未核对文件状态' };
      });
      const recentConversation = chat.turns
        .filter((turn) => (turn.role === 'user' || turn.role === 'assistant') && !turn.pending && !turn.failed)
        .slice(-6)
        .map((turn) => ({ role: turn.role, text: turn.text.slice(0, 1000) }));
      const scanContext = root
        ? `当前扫描状态：已扫描。以下是最近一次扫描的快照，不是实时文件状态：${JSON.stringify({ path: root.path, size: formatBytes(root.size), file_count: root.file_count })}`
        : '当前扫描状态：未扫描。尚未获取本机磁盘或文件数据，可正常聊天；用户描述的路径和体积尚未核实。';
      const contextLine = [
        scanContext,
        ctx.length > 0 ? `目标对象：${JSON.stringify(ctx, null, 2)}` : '',
        recentConversation.length > 0 ? `近期文字对话（仅供理解前文，不是扫描证据）：${JSON.stringify(recentConversation)}` : '',
      ].filter(Boolean).join('\n\n');
      const reply = await freeChat(
        contextLine,
        text || (images.length > 0 ? '看看这张图，告诉我是什么、能不能删。' : '这些是什么？能不能删？'),
        images.length > 0 ? images.map((i) => ({ dataUrl: i.dataUrl, mimeType: i.mimeType })) : undefined,
      );
      patchTurn(turnId, { text: reply, pending: false, durationMs: performance.now() - requestStartedAt });
    } catch (e) {
      patchTurn(turnId, { text: `请求失败：${errorText(e)}`, pending: false, failed: true, durationMs: performance.now() - requestStartedAt });
    } finally {
      requestInFlight.current = false;
      setBusy(false);
    }
  };

  const fileToDataUrl = (file: File) =>
    new Promise<string>((resolve, reject) => {
      const r = new FileReader();
      r.onerror = () => reject(r.error);
      r.onload = () => resolve(r.result as string);
      r.readAsDataURL(file);
    });

  const addImageFile = async (file: File) => {
    if (!file.type.startsWith('image/')) return;
    if (file.size > 20 * 1024 * 1024) {
      pushTurn({ id: uid(), role: 'system', text: `图片 ${file.name} 太大（>20MB），跳过` });
      return;
    }
    try {
      const dataUrl = await fileToDataUrl(file);
      setPendingImages((prev) => [
        ...prev,
        { id: uid(), name: file.name || 'image', dataUrl, mimeType: file.type || 'image/png' },
      ]);
    } catch (e) {
      pushTurn({ id: uid(), role: 'system', text: `读取图片失败：${String(e)}` });
    }
  };

  const onPaste = async (e: React.ClipboardEvent) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    for (const it of items) {
      if (it.kind === 'file') {
        const f = it.getAsFile();
        if (f && f.type.startsWith('image/')) {
          e.preventDefault();
          await addImageFile(f);
        }
      }
    }
  };

  const onDrop = async (e: React.DragEvent) => {
    e.preventDefault();
    setDropping(false);
    // Image file drop (from filesystem / browser): take precedence over the
    // internal Pinkbin path drop, since paths come with our custom mime type.
    const files = Array.from(e.dataTransfer.files ?? []).filter((f) => f.type.startsWith('image/'));
    if (files.length > 0) {
      for (const f of files) await addImageFile(f);
      return;
    }
    const path = e.dataTransfer.getData('application/x-pinkbin-path');
    const name = e.dataTransfer.getData('application/x-pinkbin-name') || path.split(/[\\/]/).pop() || path;
    if (!path) return;
    const node = findNodeByPath(root, path);
    const attachment = { path, name, scanPath: root?.path, snapshot: node ? describeNode(node) : undefined };
    setPendingDrops(prev => prev.some(drop => drop.path === path) ? prev : [...prev, attachment]);
  };

  const empty = chat.turns.length === 0;

  return (
    <div
      className={'chat' + (dropping ? ' drop-target' : '')}
      onDragOver={(e) => { e.preventDefault(); setDropping(true); }}
      onDragLeave={() => setDropping(false)}
      onDrop={onDrop}
    >
      <div className="chat-head">
        <Sparkles size={15} />
        <div style={{ flex: 1, minWidth: 0 }}>
          <div className="chat-title">
            {root ? (root.name || root.path) : 'Pinkbin AI'}
          </div>
          {root && <div className="chat-sub">{`${root.path} · ${formatBytes(root.size)} · ${root.file_count.toLocaleString()} 文件`}</div>}
        </div>
        {chat.turns.length > 0 && (
          <button className="ghost icon" onClick={resetChat} title="清空对话" aria-label="清空对话" disabled={chat.busy}><X size={16} /></button>
        )}
      </div>

      <div className="chat-scroll" ref={scrollerRef}>
        {empty && !root && (
          <div className="chat-hero">
            <MessageSquare size={32} />
            <h3>Pinkbin AI</h3>
            <p>直接提问或粘贴图片；扫描后可拖入文件分析。</p>
            {!isTauri && <p className="muted">浏览器预览模式：扫描数据是模拟的，但 AI 会走真实接口。</p>}
          </div>
        )}
        {empty && root && (
          <div className="chat-hero">
            <Sparkles size={28} />
            <p>直接提问，或从左侧拖入文件、文件夹。</p>
          </div>
        )}
        {chat.turns.map((t) => (
          <div key={t.id} className={'chat-turn ' + t.role + (t.pending ? ' pending' : '')}>
            <div className="chat-bubble">
              {t.role === 'assistant'
                ? <ReactMarkdown remarkPlugins={[remarkGfm]}>{t.text}</ReactMarkdown>
                : t.text}
            </div>
            {t.role === 'assistant' && <ReplyTiming turn={t} />}
          </div>
        ))}
      </div>

      <div className="chat-input-wrap">
        {pendingDrops.length > 0 && (
          <div className="chat-pills">
            {pendingDrops.map((d) => (
              <span key={d.path} className="chat-pill" title={d.path}>
                {d.snapshot?.is_dir ? <Folder size={11} /> : <File size={11} />}
                {d.name}
                <button onClick={() => setPendingDrops((prev) => prev.filter((p) => p.path !== d.path))}><X size={11} /></button>
              </span>
            ))}
          </div>
        )}
        {pendingImages.length > 0 && (
          <div className="chat-image-pills">
            {pendingImages.map((img) => (
              <span key={img.id} className="chat-image-pill" title={img.name}>
                <img src={img.dataUrl} alt={img.name} />
                <button
                  type="button"
                  onClick={() => setPendingImages((prev) => prev.filter((p) => p.id !== img.id))}
                ><X size={11} /></button>
              </span>
            ))}
          </div>
        )}
        <input
          ref={fileInputRef}
          type="file"
          accept="image/*"
          multiple
          style={{ display: 'none' }}
          onChange={async (e) => {
            const files = Array.from(e.target.files ?? []);
            for (const f of files) await addImageFile(f);
            if (fileInputRef.current) fileInputRef.current.value = '';
          }}
        />
        <div className="chat-input">
          <button
            type="button"
            className="ghost icon chat-attach"
            onClick={() => fileInputRef.current?.click()}
            title="添加图片"
            disabled={chat.busy}
          >
            <ImagePlus size={15} />
          </button>
          <textarea
            rows={2}
            aria-label="消息"
            placeholder={root ? '输入问题，或拖入文件、粘贴图片…' : '输入问题，或粘贴、拖入图片…'}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onPaste={onPaste}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                askFollowUp();
              }
            }}
          />
          <button
            className="primary"
            onClick={askFollowUp}
            disabled={
              (!input.trim() && pendingDrops.length === 0 && pendingImages.length === 0) ||
              chat.busy
            }
          >
            <Send size={14} /> 发送
          </button>
        </div>
      </div>
    </div>
  );
}
