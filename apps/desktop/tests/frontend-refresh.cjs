const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const ts = require('typescript');
const storage = new Map();
globalThis.sessionStorage = {
  getItem: key => storage.get(key) ?? null,
  setItem: (key, value) => storage.set(key, String(value)),
  removeItem: key => storage.delete(key)
};
globalThis.localStorage = {
  getItem: () => null,
  setItem() {}
};
globalThis.document = {
  activeElement: null,
  body: {
    style: {}
  },
  getElementById: () => null,
  addEventListener() {},
  removeEventListener() {}
};
globalThis.window = {
  innerWidth: 1280,
  setInterval: () => 1,
  clearInterval() {},
  addEventListener() {},
  removeEventListener() {}
};

function source(file, dependencies = {}) {
  const mod = {
    exports: {}
  };
  const text = ts.transpileModule(fs.readFileSync(path.join(__dirname, '../src', file), 'utf8'), {
    fileName: file,
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.ReactJSX,
      target: ts.ScriptTarget.ES2022
    }
  }).outputText;
  new Function('require', 'module', 'exports', text)(name => {
    if (Object.hasOwn(dependencies, name)) return dependencies[name];
    throw new Error('Missing test import ' + name + ' in ' + file);
  }, mod, mod.exports);
  return mod.exports;
}

function hooks() {
  const state = [];
  let cursor = 0;
  let jobs = [];
  const same = (a, b) => a && b && a.length === b.length && a.every((v, i) => Object.is(v, b[i]));
  const react = {
    useState(init) {
      const i = cursor++;
      if (!state[i]) state[i] = {
        value: typeof init === 'function' ? init() : init
      };
      return [state[i].value, v => state[i].value = typeof v === 'function' ? v(state[i].value) : v];
    },
    useRef(value) {
      const i = cursor++;
      if (!state[i]) state[i] = {
        current: value
      };
      return state[i];
    },
    useEffect(fn, deps) {
      const i = cursor++;
      if (!same(state[i]?.deps, deps)) {
        const old = state[i];
        state[i] = {
          deps
        };
        jobs.push(() => {
          old?.cleanup?.();
          state[i].cleanup = fn();
        });
      }
    },
    useMemo(fn, deps) {
      const i = cursor++;
      if (!same(state[i]?.deps, deps)) state[i] = {
        deps,
        value: fn()
      };
      return state[i].value;
    },
    useCallback(fn, deps) {
      return react.useMemo(() => fn, deps);
    }
  };
  return {
    react,
    render(fn) {
      cursor = 0;
      return fn();
    },
    effects() {
      const work = jobs;
      jobs = [];
      work.forEach(job => job());
    },
    dispose() {
      state.forEach(s => s?.cleanup?.());
    }
  };
}
const jsx = (type, props, key) => ({
  type,
  props,
  key
});
const runtime = {
  jsx,
  jsxs: jsx,
  Fragment: 'fragment'
};
const icons = new Proxy({}, {
  get: (_, name) => 'icon-' + String(name)
});

function text(node) {
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(text).join('');
  return node?.props ? text(node.props.children) : '';
}

function find(node, test) {
  if (Array.isArray(node)) {
    for (const n of node) {
      const hit = find(n, test);
      if (hit) return hit;
    }
  } else if (node?.props) {
    if (test(node)) return node;
    return find(node.props.children, test);
  }
}
const flush = () => new Promise(resolve => setImmediate(resolve));

async function settle(h, render) {
  let view;
  for (let i = 0; i < 5; i++) {
    view = h.render(render);
    h.effects();
    await flush();
  }
  return view;
}
const selection = source('recommendedSelection.ts');
const views = source('cleanupViewState.ts');
const body = {
  file_count: 1,
  scanned_bytes: 42,
  scanned_files: 1,
  scanned_directories: 1,
  denied_directories: 0,
  protected_directories: 0,
  linked_entries: 0,
  cancelled: false,
  limited: false
};
const cachePlan = {
  plan_id: 'cache-same',
  created_at: new Date().toISOString(),
  warnings: [],
  rules: [{
    id: 'chrome',
    title: 'Chrome',
    description: '',
    consequence: '',
    status: 'ready',
    bytes: 42,
    file_count: 1,
    samples: [],
    retention_days: 0
  }]
};
const diskPlan = {
  scan_mode: 'full',
  plan_id: 'disk-same',
  scan_id: 'disk-id',
  created_at: new Date().toISOString(),
  stats: body,
  warnings: [],
  recommended: {
    groups: [],
    file_count: 0,
    bytes: 0,
    blocked_apps: [],
    limited: false,
    warning: null
  },
  groups: [{
    id: 'temp',
    title: '临时文件',
    risk: 'review',
    file_count: 1,
    bytes: 42,
    entries: [{
      id: 'file-0',
      category: 'temp',
      title: 'owned.tmp',
      size: 42,
      path: 'D:\\owned.tmp',
      modified: new Date().toISOString(),
      default_selected: false
    }]
  }]
};
const cacheSession = {
  scan_id: 'cache-id',
  status: 'completed',
  preview: cachePlan,
  error: null
};
const diskSession = {
  scan_id: 'disk-id',
  scan_mode: 'full',
  drive_ids: ['D:\\'],
  status: 'completed',
  preview: diskPlan,
  progress: null,
  error: null
};
let starts = 0;
const cacheApi = {
  getCacheCleanupScan: async () => cacheSession,
  listCleanupHistory: async () => ({
    records: [],
    warnings: []
  }),
  startCacheCleanupScan: async () => {
    starts++;
    throw Error('unexpected scan');
  }
};
const diskApi = {
  getDiskCleanupScan: async () => diskSession,
  getDiskCleanupExecution: async () => null,
  listCleanupDrives: async () => [{
    id: 'D:\\',
    label: 'D',
    available_bytes: 100,
    total_bytes: 200
  }],
  onDiskProgress: async () => () => {},
  startDiskCleanupScan: async () => {
    starts++;
    throw Error('unexpected scan');
  }
};
const appStub = () => null;

function cacheModule(h) {
  return source('components/CacheCleaner.tsx', {
    react: h.react,
    'react/jsx-runtime': runtime,
    'react-dom': {
      createPortal: el => el
    },
    'lucide-react': icons,
    '../format': {
      formatBytes: n => n + 'B'
    },
    '../env': {
      isTauri: true
    },
    './cacheCleaner.css': {},
    './DiskCleaner': {
      DiskCleaner: appStub
    },
    '../cleanupViewState': views,
    '../recommendedSelection': selection,
    '../cacheCleanerApi': cacheApi,
    '../diskCleanerApi': diskApi
  });
}

function fakeStore(init) {
  let value;
  const listeners = new Set();
  const set = next => {
    const before = value;
    value = {
      ...value,
      ...(typeof next === 'function' ? next(value) : next)
    };
    listeners.forEach(fn => fn(value, before));
  };
  value = init(set);
  const use = select => select(value);
  use.getState = () => value;
  use.subscribe = fn => {
    listeners.add(fn);
    return () => listeners.delete(fn);
  };
  return use;
}
const treeState = source('treeViewState.ts');

function appModule(h, state = {
  root: null,
  restoring: false
}) {
  return source('App.tsx', {
    react: h.react,
    'react/jsx-runtime': runtime,
    'lucide-react': icons,
    '@tauri-apps/plugin-dialog': {
      open: async () => null
    },
    './env': {
      isTauri: true
    },
    './store': {
      useStore: sel => sel(state)
    },
    './components/TreeView': {
      TreeView: appStub
    },
    './components/ChatPanel': {
      ChatPanel: appStub
    },
    './components/Settings': {
      Settings: appStub
    },
    './components/Splitter': {
      Splitter: appStub
    },
    './components/Logo': {
      Logo: appStub
    },
    './components/CacheCleaner': {
      CacheCleaner: appStub
    },
    './components/ErrorBoundary': {
      ErrorBoundary: appStub
    },
    './format': {
      formatBytes: n => n + 'B'
    },
    './advisorClient': {
      loadSettings: () => ({}),
      isConfigured: () => false
    },
    './appInfo': {
      loadAppInfo: async () => ({
        version: 'test',
        build_date: 'test'
      })
    },
    './useScanSession': {
      useScanSession: () => ({
        pickedPath: 'D:\\',
        scanning: false,
        restoring: state.restoring
      })
    },
    './treeViewState': treeState,
    './diskCleanerApi': diskApi,
    './cacheCleanerApi': cacheApi,
    './cleanupViewState': views
  });
}

function treeFixture() {
  const file = path => ({ path, name: path, size: 1, file_count: 1, is_dir: false, children: [] });
  const dir = (path, children) => ({ ...file(path), is_dir: true, children });
  return dir('/scan', ['keep', 'gone', 'changed'].map(name =>
    dir('/scan/' + name, [file('/scan/' + name + '/file')])
  ));
}

// Render the actual rows and click their carets, keeping storage across fresh hook instances.
function mountTree(props) {
  const h = hooks();
  const { TreeView } = source('components/TreeView.tsx', {
    react: h.react, 'react/jsx-runtime': runtime, 'lucide-react': icons,
    '../treeViewState': treeState, '../format': { formatBytes: String, formatCount: String },
    '../api': {}, './ContextMenu': { ContextMenu: appStub },
  });
  function rows() {
    const tree = h.render(() => TreeView(props));
    h.effects();
    const visible = new Map();
    function visit(element) {
      const row = element.type(element.props);
      visible.set(element.props.node.path, find(row, n => n.props.className === 'caret'));
      const children = row.props.children[1];
      if (Array.isArray(children)) children.forEach(visit);
    }
    visit(find(tree, n => n.props.node === props.root));
    return visible;
  }
  return {
    rows,
    toggle(path) { rows().get(path).props.onClick({ stopPropagation() {} }); },
    dispose: h.dispose,
  };
}

async function testTreeRefresh() {
  const root = treeFixture();
  const state = { root, rootKey: 'first', restoring: false };
  let h = hooks();
  let app = appModule(h, state);
  const treeElement = async () => find(await settle(h, () => app.default()), n => n.props.root === state.root && !!state.root);
  const first = await treeElement();
  let tree = mountTree(first.props);
  for (const dir of root.children) tree.toggle(dir.path);
  assert.ok(tree.rows().has('/scan/keep/file'));
  tree.dispose();
  h.dispose();

  // During F5, the backend has not returned the root yet.
  h = hooks();
  Object.assign(state, { root: null, restoring: true });
  app = appModule(h, state);
  await settle(h, () => app.default());
  const restoredRoot = { ...root, children: [
    root.children[0], { ...root.children[2], is_dir: false, children: [] },
  ] };
  Object.assign(state, { root: restoredRoot, restoring: false });
  tree = mountTree((await treeElement()).props);
  assert.ok(tree.rows().has('/scan/keep/file'));
  tree.dispose();

  // Reintroducing directories cannot resurrect the pruned expansion flags.
  state.root = root;
  tree = mountTree((await treeElement()).props);
  const paths = tree.rows();
  assert.ok(paths.has('/scan/keep/file'));
  assert.ok(!paths.has('/scan/gone/file'));
  assert.ok(!paths.has('/scan/changed/file'));
  tree.toggle(root.path);
  assert.deepEqual([...tree.rows().keys()], [root.path]);
  tree.dispose();
  tree = mountTree((await treeElement()).props);
  assert.deepEqual([...tree.rows().keys()], [root.path]);
  tree.dispose();

  state.rootKey = 'second';
  const second = await treeElement();
  assert.notEqual(second.key, first.key);
  tree = mountTree(second.props);
  assert.deepEqual([...tree.rows().keys()], [root.path, ...root.children.map(n => n.path)]);
  tree.toggle('/scan/keep');
  assert.ok(tree.rows().has('/scan/keep/file'));
  tree.dispose();
  state.root = null;
  await settle(h, () => app.default());
  state.root = root;
  tree = mountTree((await treeElement()).props);
  assert.ok(!tree.rows().has('/scan/keep/file'));
  tree.dispose();
  h.dispose();
  console.log('PASS tree expansion survives F5, prunes stale directories and resets on a new or cleared snapshot');
}

async function main() {
  views.saveCleanupView({
    open: true,
    view: 'scan'
  });
  selection.saveSelection('pinkbin.cache-selection.v1', cachePlan.plan_id, new Set());
  let h = hooks(),
    c = cacheModule(h);
  let view = await settle(h, () => c.CacheCleaner({
    onClose() {}
  }));
  let nav = find(view, n => n.type === 'nav');
  assert.equal(find(nav, n => n.type === 'button' && n.props['aria-pressed']).props.children, '常用缓存');
  assert.equal(find(view, n => n.type === 'button' && text(n).includes('直接删除')).props.disabled, true);
  h.dispose();
  h = hooks();
  c = cacheModule(h);
  view = await settle(h, () => c.CacheCleaner({
    onClose() {}
  }));
  assert.equal(find(find(view, n => n.type === 'nav'), n => n.type === 'button' && n.props['aria-pressed']).props.children, '常用缓存');
  assert.ok(text(view).includes('Chrome'));
  assert.equal(find(view, n => n.type === 'button' && text(n).includes('直接删除')).props.disabled, true);
  h.dispose();
  console.log('PASS cache result, original tab and empty selection survive remount without rescanning');
  views.saveCleanupView({
    open: true,
    view: 'history'
  });
  h = hooks();
  c = cacheModule(h);
  view = await settle(h, () => c.CacheCleaner({
    onClose() {}
  }));
  assert.equal(find(find(view, n => n.type === 'nav'), n => n.type === 'button' && n.props['aria-pressed']).props.children, '清理记录');
  h.dispose();
  console.log('PASS history tab reopens and loads records');
  views.saveCleanupView({
    open: true,
    view: 'disk'
  });
  selection.saveSelection('pinkbin.disk-selection.v1', diskPlan.plan_id, new Set(['file-0', 'invalid-file']));
  h = hooks();
  const disk = source('components/DiskCleaner.tsx', {
    react: h.react,
    'react/jsx-runtime': runtime,
    'lucide-react': icons,
    '../diskCleanerApi': diskApi,
    '../format': {
      formatBytes: n => n + 'B'
    },
    './diskCleaner.css': {},
    '../sharedScanEvents': {
      onSharedScanInvalidated: async () => () => {}
    },
    '../recommendationGroups': {
      groupRecommendations: () => []
    },
    '../recommendedSelection': selection
  });
  view = await settle(h, () => disk.DiskCleaner({
    active: true,
    onBusy() {},
    registerCancel() {},
    onComplete() {}
  }));
  assert.ok(text(view).includes('owned.tmp'));
  assert.equal(find(view, n => n.type === 'input' && n.props.checked).props.checked, true);
  assert.ok(text(view).includes('人工已选 1 个文件'));
  assert.equal(find(view, n => n.type === 'button' && text(n) === '直接删除').props.disabled, false);
  h.dispose();
  assert.deepEqual([...selection.restoreSelection('pinkbin.disk-selection.v1', 'different-plan', ['file-0'])], []);
  console.log('PASS disk results and valid manual selection restore only for their original plan');
  h = hooks();
  const app = appModule(h);
  view = await settle(h, () => app.default());
  assert.ok(find(view, n => n.type === appStub && typeof n.props.onClose === 'function'));
  h.dispose();
  assert.equal(starts, 0);
  console.log('PASS completed cleanup opens immediately after App reload without restarting jobs');
  const store = source('store.ts', {
    zustand: {
      create: fakeStore
    }
  }).useStore;
  store.getState().pushChatTurn({
    id: 'overview',
    role: 'assistant',
    text: 'completed overview',
    overviewKey: 'same-scan'
  });
  store.getState().pushChatTurn({
    id: 'pending',
    role: 'assistant',
    text: 'waiting',
    pending: true,
    requestStartedAt: 1
  });
  store.getState().setChatBusy(true);
  const restored = source('store.ts', {
    zustand: {
      create: fakeStore
    }
  }).useStore;
  assert.equal(restored.getState().chat.busy, false);
  assert.equal(restored.getState().chat.turns[0].text, 'completed overview');
  assert.equal(restored.getState().chat.turns[1].pending, false);
  assert.equal(restored.getState().chat.turns[1].failed, true);
  let requests = 0;
  const root = {
    name: 'D',
    path: 'D:\\',
    size: 42,
    file_count: 1,
    is_dir: true,
    top_extensions: [],
    children: []
  };
  restored.getState().setRoot(root, 'same-scan');
  h = hooks();
  const chat = source('components/ChatPanel.tsx', {
    react: h.react,
    'react/jsx-runtime': runtime,
    'lucide-react': icons,
    'react-markdown': appStub,
    'remark-gfm': appStub,
    '../env': {
      isTauri: true
    },
    '../store': {
      useStore: restored
    },
    '../format': {
      formatBytes: n => n + 'B'
    },
    '../advisorClient': {
      overviewChat: async () => {
        requests++;
        return 'new overview';
      }
    },
    './ReplyTiming': {
      ReplyTiming: appStub
    }
  });
  await settle(h, () => chat.ChatPanel());
  assert.equal(requests, 0);
  restored.getState().setRoot({
    ...root,
    path: 'E:\\'
  }, 'new-scan');
  await settle(h, () => chat.ChatPanel());
  assert.equal(requests, 1);
  h.dispose();
  assert.ok(!storage.get('pinkbin.chat-session.v1').includes('top_extensions'));
  console.log('PASS finished overview survives reload, interrupted request stops waiting, new scans still get one overview');
  await testTreeRefresh();
}
main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
