sessionStorage.removeItem('svcd_token');
let BUSY = false;
// The Security page asks for a refresh after the file picker finishes.
let TRUST_AFTER_ADD = null;

function safeReturnTo(value) {
  if (!value || !value.startsWith('/') || value.startsWith('//')) return null;
  try {
    const url = new URL(value, location.origin);
    if (url.origin !== location.origin) return null;
    return url.pathname + url.search + url.hash;
  } catch (_) {
    return null;
  }
}
const RETURN_TO = safeReturnTo(new URLSearchParams(location.search).get('next'));

function $(id) { return document.getElementById(id); }

function pickInstall() { if (!BUSY) $('file').click(); }
function pickTrust(after) { TRUST_AFTER_ADD = after || null; if (!BUSY) $('trustfile').click(); }

function toggleMore(event) {
  if (event) event.stopPropagation();
  const menu = $('moremenu');
  const open = menu.classList.contains('hidden');
  menu.classList.toggle('hidden', !open);
  $('morebtn').setAttribute('aria-expanded', String(open));
}

function closeMore() {
  const menu = $('moremenu');
  if (!menu || menu.classList.contains('hidden')) return;
  menu.classList.add('hidden');
  $('morebtn').setAttribute('aria-expanded', 'false');
}

const PLUGIN_EXPAND_ICON = '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 3H3v5"/><path d="M16 3h5v5"/><path d="M21 16v5h-5"/><path d="M3 16v5h5"/></svg>';
// The store's default icons (#433): the window illustration for a plugin with
// a UI, the terminal one for a headless plugin. A missing image still falls
// back to the plugin's first letter, never to a blank tile.
const DEFAULT_UI_ICON = '/assets/default.svg';
const DEFAULT_HEADLESS_ICON = '/assets/default-headless.svg';
// Row actions are icons now (#441): each button keeps its wording in title and
// aria-label, so the row is compact without losing the accessible name.
const ROW_ACTION_ICONS = {
  config: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.9l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.9-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1-1.5 1.7 1.7 0 0 0-1.9.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.9 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1 1.7 1.7 0 0 0-.3-1.9l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.9.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.9-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.9V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/></svg>',
  shortcut: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/><path d="M15 3h6v6"/><path d="M10 14 21 3"/></svg>',
  export: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3v12"/><path d="m7 10 5 5 5-5"/><path d="M5 21h14"/></svg>',
  logs: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6"/><path d="M8 13h8"/><path d="M8 17h8"/></svg>',
  edit: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/></svg>',
  remove: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 6h18"/><path d="M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6"/><path d="M14 11v6"/></svg>',
  // Flow rows keep the plugin row's icon-only action column (#538).
  play: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 5v14l11-7z"/></svg>',
  pause: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9 5v14"/><path d="M15 5v14"/></svg>',
  resume: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="m10 8 6 4-6 4z"/></svg>',
  retry: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12a9 9 0 1 0 3-6.7"/><path d="M3 3v6h6"/></svg>',
  check: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 12 5 5L20 7"/></svg>',
  detail: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/></svg>',
  graph: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="6" cy="6" r="2.4"/><circle cx="18" cy="6" r="2.4"/><circle cx="12" cy="18" r="2.4"/><path d="m7.9 7.6 2.7 8.4M16.1 7.6l-2.7 8.4"/></svg>',
  history: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l3 2"/></svg>',
  ui: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="4" width="18" height="14" rx="2"/><path d="M8 21h8"/><path d="M12 18v3"/></svg>',
  copy: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/></svg>'
};

const ROOT_FOLDER_ICON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>';
const ROOT_ADD_ICON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><path d="M12 11v6"/><path d="M9 14h6"/></svg>';
const ROOT_REMOVE_ICON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 6l12 12"/><path d="M18 6 6 18"/></svg>';

const PLUGIN_COLLAPSE_ICON = '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 8h5V3"/><path d="M21 8h-5V3"/><path d="M16 21v-5h5"/><path d="M8 21v-5H3"/></svg>';
// 应用行名称后的小折线箭头：展开向右，收起向下。
const PLUGIN_ACCORDION_EXPAND_ICON = '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 5 7 7-7 7"/></svg>';
const PLUGIN_ACCORDION_COLLAPSE_ICON = '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m5 8 7 8 7-8"/></svg>';
// Agent 扩展角标里的白色拼图（#1132）；图形尺寸由外层的 9px 规则决定。
const PLUGIN_AGENT_EXT_BADGE_ICON = '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M19.439 7.85c-.049.322.059.648.289.878l1.568 1.568c.47.47.706 1.087.706 1.704s-.235 1.233-.706 1.704l-1.611 1.611a.98.98 0 0 1-.837.276c-.47-.07-.802-.48-.968-.925a2.501 2.501 0 1 0-3.214 3.214c.446.166.855.497.925.968a.979.979 0 0 1-.276.837l-1.61 1.61a2.404 2.404 0 0 1-1.705.707 2.402 2.402 0 0 1-1.704-.706l-1.568-1.568a1.026 1.026 0 0 0-.877-.29c-.493.074-.84.504-1.02.968a2.5 2.5 0 1 1-3.237-3.237c.464-.18.894-.527.967-1.02a1.026 1.026 0 0 0-.289-.877l-1.568-1.568A2.402 2.402 0 0 1 1.998 12c0-.617.236-1.234.706-1.704L4.23 8.77c.24-.24.581-.353.917-.303.515.077.877.528 1.073 1.01a2.5 2.5 0 1 0 3.259-3.259c-.482-.196-.933-.558-1.01-1.073-.05-.336.062-.676.303-.917l1.525-1.525A2.402 2.402 0 0 1 12 1.998c.617 0 1.234.236 1.704.706l1.568 1.568c.23.23.556.338.877.29.493-.074.84-.504 1.02-.968a2.5 2.5 0 1 1 3.237 3.237c-.464.18-.894.527-.967 1.02Z"/></svg>';
// 一次性（tool-only）插件角标里的白色闪电，和 Agent 扩展角标同尺寸同位置。
const PLUGIN_TOOL_ONLY_BADGE_ICON = '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M13 2 4 14h6l-1 8 9-12h-6l1-8Z"/></svg>';
const PLUGIN_CLOSE_ICON = '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 6l12 12"/><path d="M18 6L6 18"/></svg>';
const PLUGIN_DRAG_ICON = '<svg width="18" height="18" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><circle cx="9" cy="6" r="1.6"/><circle cx="15" cy="6" r="1.6"/><circle cx="9" cy="12" r="1.6"/><circle cx="15" cy="12" r="1.6"/><circle cx="9" cy="18" r="1.6"/><circle cx="15" cy="18" r="1.6"/></svg>';
// Only one plugin window exists at a time; this lets a second open close the
// first cleanly (restoring the page scroll lock and its escape listener).
let PLUGIN_WINDOW_CLOSE = null;
// Desktop client state: the plugin requested by `svc ui --plugin`, and the
// overlay that stays up while the shell starts it and creates its native window.
let DESKTOP_PENDING_PLUGIN = null;
let DESKTOP_BOOT = null;

// The row tile is the row's primary entry: the plugin's own UI when it ships
// one, otherwise its active config. Both missing means the tile is not a
// button at all, so a click has nowhere to go.
function pluginEntry(plugin) {
  if (plugin.hasUI === true) return 'ui';
  if (plugin.hasConfig === true) return 'config';
  return '';
}

function pluginTarget(plugin) {
  const entry = pluginEntry(plugin);
  const name = plugin.displayName || plugin.id;
  if (entry === 'ui') return { entry, title: '打开插件 UI', label: '打开 ' + name + ' 的插件界面' };
  if (entry === 'config') return { entry, title: '打开配置', label: '打开 ' + name + ' 的配置' };
  return { entry: '', title: '没有可打开的界面或配置', label: name + ' 没有可打开的界面或配置' };
}

// 只带 flow 或静态页面的复合应用没有子插件进程可拉起：没有组件时不需要
// start/wait，直接发 ui-token 打开入口页，避免对着 /api/v1/services 空转。
function isProcesslessApp(service) {
  return Boolean(service) && service.isComposite === true &&
    (!Array.isArray(service.components) || service.components.length === 0);
}

// A stopped plugin still has a page, but nothing answers on it yet: opening the
// row's entry starts it first, the same way a desktop window does (#388). The
// row's state can be stale, so the service is read again before deciding.
async function ensureStarted(plugin) {
  if (BUSY) return false;
  const name = plugin.displayName || plugin.id;
  let current;
  try {
    current = await serviceById(plugin.id);
  } catch (error) {
    toast('读取插件状态失败：' + error.message, 'err');
    return false;
  }
  if (!current) {
    toast('找不到插件 ' + plugin.id, 'err');
    return false;
  }
  if (isProcesslessApp(current)) return true;
  if (isToolOnly(current)) return true;
  // `starting` and `stopping` are transitions, not resting states: wait them
  // out, then decide from the settled state. Starting again while one is in
  // flight would race it.
  if (current.state === 'starting' || current.state === 'stopping') {
    lock(true);
    try {
      toast(current.state === 'starting' ? '正在等待 ' + name + ' 就绪…' : '正在等待 ' + name + ' 停止…');
      const started = Date.now();
      while (current.state === 'starting' || current.state === 'stopping') {
        if (Date.now() - started >= 60000) throw new Error('等待插件状态超时');
        await new Promise(function (resolve) { setTimeout(resolve, 500); });
        current = await serviceById(plugin.id);
        if (!current) throw new Error('找不到插件 ' + plugin.id);
      }
    } catch (error) {
      toast('打开失败：' + error.message, 'err');
      return false;
    } finally {
      lock(false);
    }
  }
  if (current.state === 'running') return true;
  lock(true);
  try {
    // 点插件就是直接进界面：列表里的状态标签已经说明状态，不再弹启动提示。
    await api('/api/v1/services/' + encodeURIComponent(plugin.id) + '/start', { method: 'POST' });
    await waitForPlugin(plugin.id, 60000);
    return true;
  } catch (error) {
    toast('启动失败：' + error.message, 'err');
    return false;
  } finally {
    lock(false);
  }
}

async function openPluginEntry(plugin) {
  const entry = pluginEntry(plugin);
  if (entry === 'ui') {
    if (!(await ensureStarted(plugin))) return;
    openPluginUI(plugin);
  } else if (entry === 'config') {
    openConfig(plugin.id);
  }
}

async function openPluginUI(plugin, query) {
  if (BUSY) return;
  // The desktop shell opens a real window per plugin (and starts a stopped
  // plugin first); the browser console keeps its same-origin modal.
  if (typeof window.ipc !== 'undefined') {
    await openPluginNative(plugin, query);
    return;
  }
  lock(true);
  try {
    const body = await api('/api/v1/plugins/' + encodeURIComponent(plugin.id) + '/ui-token', { method: 'POST' });
    showPluginWindow(plugin, query ? body.url + '?' + query : body.url);
  } catch (error) {
    toast('打开失败：' + error.message, 'err');
  } finally {
    lock(false);
  }
}

function desktopClient() {
  return typeof window.ipc !== 'undefined';
}

function showDesktopBoot(plugin, text) {
  if (!DESKTOP_BOOT) {
    const overlay = document.createElement('div');
    overlay.className = 'desktop-boot';
    const card = document.createElement('div');
    card.className = 'desktop-boot-card';
    const spin = document.createElement('div');
    spin.className = 'spin';
    const title = document.createElement('div');
    title.className = 'desktop-boot-title';
    const detail = document.createElement('div');
    detail.className = 'desktop-boot-detail';
    card.appendChild(spin);
    card.appendChild(title);
    card.appendChild(detail);
    overlay.appendChild(card);
    document.body.appendChild(overlay);
    DESKTOP_BOOT = { overlay: overlay, title: title, detail: detail, id: '' };
  }
  DESKTOP_BOOT.id = plugin.id;
  DESKTOP_BOOT.title.textContent = '正在打开 ' + (plugin.displayName || plugin.id);
  DESKTOP_BOOT.detail.textContent = text;
}

function setDesktopBoot(text) {
  if (!desktopClient()) return;
  if (DESKTOP_BOOT) DESKTOP_BOOT.detail.textContent = text;
}

function hideDesktopBoot() {
  if (!DESKTOP_BOOT) return;
  DESKTOP_BOOT.overlay.remove();
  DESKTOP_BOOT = null;
}

async function serviceById(id) {
  const data = await api('/api/v1/services');
  // `/api/v1/services` 把包分成两堆：常驻件在 `services`，tool-only 包
  // （`modes: ["tool"]`，含带页面的那种）在 `packages`。按 id 找就得两堆都找 ——
  // 只查 `services` 会让列表里看得见的 tool-only 插件一点「打开」就报找不到（#1156）。
  return (data.services || []).concat(data.packages || [])
    .filter(function (service) { return service.id === id; })[0] || null;
}

// tool-only 包没有常驻进程可拉起（宿主回 `it has no service to start`）：
// 打开它不需要 start / wait，发 ui-token 就行（#1156）。
function isToolOnly(service) {
  return Boolean(service) && service.toolOnly === true;
}

// A stopped plugin is started on demand. `starting` and `stopping` are
// transitional, so the wait accepts only `running` and reports a failed state
// immediately instead of polling for a minute.
async function waitForPlugin(id, timeout) {
  const started = Date.now();
  for (;;) {
    const service = await serviceById(id);
    if (!service) throw new Error('找不到插件 ' + id);
    if (service.state === 'running') return service;
    if (service.state === 'failed' || service.state === 'backoff') {
      throw new Error('插件启动失败（' + service.state + '）');
    }
    if (Date.now() - started >= timeout) {
      throw new Error('插件启动超时（当前 ' + service.state + '）');
    }
    await new Promise(function (resolve) { setTimeout(resolve, 500); });
  }
}

async function ensurePluginRunning(plugin) {
  const id = plugin.id;
  let current = await serviceById(id);
  if (!current) throw new Error('找不到插件 ' + id);
  if (current.hasUI !== true) throw new Error('插件 ' + id + ' 没有界面');
  if (isProcesslessApp(current)) return current;
  if (isToolOnly(current)) return current;
  if (current.state === 'stopping') {
    setDesktopBoot('正在停止旧实例…');
    const started = Date.now();
    while (current && current.state === 'stopping') {
      if (Date.now() - started >= 60000) throw new Error('等待插件停止超时');
      await new Promise(function (resolve) { setTimeout(resolve, 500); });
      current = await serviceById(id);
    }
    if (!current) throw new Error('找不到插件 ' + id);
  }
  if (current.state !== 'running') {
    // 遮罩只说等待就绪，不在点击插件时显示启动过程。
    await api('/api/v1/services/' + encodeURIComponent(id) + '/start', { method: 'POST' });
    setDesktopBoot('等待插件就绪…');
    current = await waitForPlugin(id, 60000);
  }
  return current;
}

function reportOpenFailure(message) {
  if (!desktopClient()) return;
  window.ipc.postMessage(JSON.stringify({ cmd: 'openfailed', message: String(message) }));
}

async function openPluginNative(plugin, query) {
  lock(true);
  showDesktopBoot(plugin, '正在检查插件状态…');
  try {
    const current = await ensurePluginRunning(plugin);
    setDesktopBoot('正在打开插件界面…');
    const body = await api('/api/v1/plugins/' + encodeURIComponent(current.id) + '/ui-token', { method: 'POST' });
    const url = query ? body.url + '?' + query : body.url;
    window.ipc.postMessage(JSON.stringify({
      cmd: 'open',
      id: current.id,
      url: url,
      title: current.displayName || current.id
    }));
    // The shell acknowledges with `svcdOpenResult`; this fallback only keeps a
    // lost event from leaving the overlay up forever.
    setTimeout(function () {
      if (DESKTOP_BOOT && DESKTOP_BOOT.id === current.id) hideDesktopBoot();
    }, 5000);
  } catch (error) {
    hideDesktopBoot();
    if (String(error.message) === '需要登录') {
      DESKTOP_PENDING_PLUGIN = { id: plugin.id, name: plugin.displayName || plugin.id };
    } else {
      reportOpenFailure(error.message);
      toast('打开失败：' + error.message, 'err');
    }
  } finally {
    lock(false);
  }
}

// One window for everything a row opens: the plugin's own UI and its config
// form. The chrome belongs to the console, so both entry points look and behave
// the same (#370). `form` swaps the body layout; the window head keeps only
// full screen and close, because the config entry lives on the row (#383). No
// window.open, so the plugin page stays on the same origin and a phone never
// loses the console behind it.
function openAppWindow(plugin, options) {
  options = options || {};
  if (PLUGIN_WINDOW_CLOSE) PLUGIN_WINDOW_CLOSE();
  PLUGIN_WINDOW_CLOSE = null;

  const name = plugin.displayName || plugin.id;
  const overlay = document.createElement('div');
  overlay.className = 'plugin-view';
  const panel = document.createElement('div');
  panel.className = 'plugin-window' + (options.form ? ' config' : '');
  panel.setAttribute('role', 'dialog');
  panel.setAttribute('aria-modal', 'true');
  panel.setAttribute('aria-label', name + (options.label || ''));

  const head = document.createElement('div');
  head.className = 'plugin-window-head';
  const icon = document.createElement('img');
  icon.className = 'plugin-window-icon';
  icon.src = plugin.icon || DEFAULT_UI_ICON;
  icon.alt = '';
  head.appendChild(icon);

  const titleBox = document.createElement('div');
  titleBox.className = 'plugin-window-title';
  const title = document.createElement('h2');
  title.textContent = name;
  const sub = document.createElement('p');
  sub.className = 'muted';
  sub.textContent = plugin.id + (plugin.version ? ' · v' + plugin.version : '');
  titleBox.appendChild(title);
  titleBox.appendChild(sub);
  head.appendChild(titleBox);

  const actions = document.createElement('div');
  actions.className = 'plugin-window-actions';
  const full = document.createElement('button');
  full.type = 'button';
  full.className = 'icon-btn plugin-window-full';
  full.title = '全屏';
  full.setAttribute('aria-label', '全屏显示');
  full.innerHTML = PLUGIN_EXPAND_ICON;
  const close = document.createElement('button');
  close.type = 'button';
  close.className = 'icon-btn plugin-window-close';
  close.title = '关闭';
  close.setAttribute('aria-label', '关闭窗口');
  close.innerHTML = PLUGIN_CLOSE_ICON;
  actions.appendChild(full);
  actions.appendChild(close);
  head.appendChild(actions);

  const body = document.createElement('div');
  body.className = 'plugin-window-body' + (options.form ? ' form' : '');
  const foot = document.createElement('div');
  foot.className = 'plugin-window-foot';

  // In full screen the white window head is hidden, so the only chrome left
  // over the plugin is this translucent pill. It floats above the iframe at
  // the top right: exit full screen and close, both reachable without a
  // keyboard.
  const float = document.createElement('div');
  float.className = 'plugin-window-float';
  const floatGrip = document.createElement('span');
  floatGrip.className = 'plugin-window-float-grip';
  floatGrip.title = '拖动';
  floatGrip.setAttribute('aria-hidden', 'true');
  floatGrip.innerHTML = PLUGIN_DRAG_ICON;
  const floatFull = document.createElement('button');
  floatFull.type = 'button';
  floatFull.className = 'plugin-window-float-btn';
  floatFull.title = '退出全屏';
  floatFull.setAttribute('aria-label', '退出全屏显示');
  floatFull.innerHTML = PLUGIN_COLLAPSE_ICON;
  const floatClose = document.createElement('button');
  floatClose.type = 'button';
  floatClose.className = 'plugin-window-float-btn plugin-window-float-close';
  floatClose.title = '关闭';
  floatClose.setAttribute('aria-label', '关闭窗口');
  floatClose.innerHTML = PLUGIN_CLOSE_ICON;
  float.appendChild(floatGrip);
  float.appendChild(floatFull);
  float.appendChild(floatClose);
  body.appendChild(float);

  // Drag the whole pill anywhere except a click on a button. A 4 px
  // threshold keeps "click" and "drag" apart; the default stays the CSS
  // top-right corner until the first real drag.
  let gesture = null;
  let dragging = false;
  let suppressClick = false;
  float.title = '拖动可移动';
  float.addEventListener('click', function (event) {
    if (!suppressClick) return;
    suppressClick = false;
    event.stopPropagation();
    event.preventDefault();
  }, true);
  float.addEventListener('pointerdown', function (event) {
    if (event.button !== 0 || !event.isPrimary) return;
    const rect = float.getBoundingClientRect();
    gesture = {
      id: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      dx: event.clientX - rect.left,
      dy: event.clientY - rect.top
    };
    dragging = false;
  });
  float.addEventListener('pointermove', function (event) {
    if (!gesture || event.pointerId !== gesture.id) return;
    if (!dragging) {
      if (Math.hypot(event.clientX - gesture.x, event.clientY - gesture.y) < 4) return;
      dragging = true;
      float.setPointerCapture(event.pointerId);
      float.classList.add('dragging');
    }
    const width = float.offsetWidth;
    const height = float.offsetHeight;
    const left = Math.max(8, Math.min(event.clientX - gesture.dx, window.innerWidth - width - 8));
    const top = Math.max(8, Math.min(event.clientY - gesture.dy, window.innerHeight - height - 8));
    float.style.left = left + 'px';
    float.style.top = top + 'px';
    float.style.right = 'auto';
    event.preventDefault();
  });
  function endGesture(event) {
    if (!gesture || event.pointerId !== gesture.id) return;
    if (dragging) {
      if (float.hasPointerCapture(event.pointerId)) float.releasePointerCapture(event.pointerId);
      float.classList.remove('dragging');
      suppressClick = true;
      setTimeout(function () { suppressClick = false; }, 0);
    }
    gesture = null;
    dragging = false;
  }
  float.addEventListener('pointerup', endGesture);
  float.addEventListener('pointercancel', endGesture);

  function setFull(on) {
    panel.classList.toggle('full', on);
    overlay.classList.toggle('full', on);
    full.innerHTML = on ? PLUGIN_COLLAPSE_ICON : PLUGIN_EXPAND_ICON;
    full.title = on ? '退出全屏' : '全屏';
    full.setAttribute('aria-label', on ? '退出全屏显示' : '全屏显示');
  }
  full.onclick = function () { setFull(!panel.classList.contains('full')); };
  floatFull.onclick = function () { setFull(false); };
  floatClose.onclick = function () { closeWindow(); };

  // 窄屏默认进入全屏：隐藏白色标题栏，改用悬浮胶囊承载退出全屏与关闭，
  // 让插件页面占满手机屏幕；桌面端保持原来的窗口标题栏。
  const mobileWindow = window.matchMedia
    ? window.matchMedia('(max-width: 760px)')
    : null;
  function onMobileWindowChange(event) {
    if (event.matches) setFull(true);
  }
  if (mobileWindow) {
    if (mobileWindow.matches) setFull(true);
    if (mobileWindow.addEventListener) {
      mobileWindow.addEventListener('change', onMobileWindowChange);
    } else if (mobileWindow.addListener) {
      mobileWindow.addListener(onMobileWindowChange);
    }
  }

  const previousOverflow = document.body.style.overflow;
  document.body.style.overflow = 'hidden';
  function onKey(event) {
    if (event.key !== 'Escape') return;
    // Escape leaves full screen first; a second Escape closes the window.
    if (panel.classList.contains('full')) setFull(false);
    else closeWindow();
  }
  function closeWindow() {
    document.removeEventListener('keydown', onKey);
    if (mobileWindow) {
      if (mobileWindow.removeEventListener) {
        mobileWindow.removeEventListener('change', onMobileWindowChange);
      } else if (mobileWindow.removeListener) {
        mobileWindow.removeListener(onMobileWindowChange);
      }
    }
    document.body.style.overflow = previousOverflow;
    overlay.remove();
    if (PLUGIN_WINDOW_CLOSE === closeWindow) PLUGIN_WINDOW_CLOSE = null;
  }
  close.onclick = closeWindow;
  overlay.onclick = function (event) { if (event.target === overlay) closeWindow(); };
  document.addEventListener('keydown', onKey);

  panel.appendChild(head);
  panel.appendChild(body);
  panel.appendChild(foot);
  overlay.appendChild(panel);
  document.body.appendChild(overlay);
  PLUGIN_WINDOW_CLOSE = closeWindow;
  if (panel.classList.contains('full')) floatClose.focus();
  else close.focus();
  return { body: body, foot: foot, close: closeWindow };
}

function showPluginWindow(plugin, url) {
  const win = openAppWindow(plugin);
  const frame = document.createElement('iframe');
  frame.className = 'plugin-window-frame';
  frame.src = url;
  frame.title = (plugin.displayName || plugin.id) + ' 插件界面';
  const loading = document.createElement('div');
  loading.className = 'plugin-window-loading';
  const spin = document.createElement('span');
  spin.className = 'spin';
  loading.appendChild(spin);
  loading.appendChild(document.createTextNode('正在打开插件界面…'));
  win.body.appendChild(frame);
  win.body.appendChild(loading);
  frame.addEventListener('load', function () { loading.hidden = true; });

  // A plugin page can ask its window to close: same-origin, from this frame
  // only. The store's detail page uses it instead of navigating back to the
  // store's list (#374).
  function onCloseRequest(event) {
    if (!frame.isConnected) {
      window.removeEventListener('message', onCloseRequest);
      return;
    }
    if (event.source !== frame.contentWindow) return;
    if (event.origin !== location.origin) return;
    if (!event.data || event.data.type !== 'svcd:close-plugin-window') return;
    win.close();
    // The page asked to close because an install or upgrade finished: the list
    // behind it still shows the old version, so reload it.
    load();
  }
  window.addEventListener('message', onCloseRequest);
}

function authHeaders(extra) {
  return Object.assign({ 'X-Svcd-Csrf': '1' }, extra || {});
}

function lock(on) {
  BUSY = on;
  $('busymask').classList.toggle('show', on);
}

function toast(message, kind) {
  kind = kind || 'info';
  const box = $('toasts');
  for (const old of Array.from(box.children)) {
    if (old.textContent === message) return;
  }
  const el = document.createElement('div');
  el.className = 'toast ' + kind;
  el.textContent = message;
  el.onclick = function () { el.remove(); };
  box.appendChild(el);
  while (box.children.length > 3) box.firstElementChild.remove();
  setTimeout(function () { el.remove(); }, kind === 'err' ? 8000 : 3000);
}

// The sentence alone, for callers that only need something to show.
async function errorText(response) {
  return (await refusalOf(response)).message;
}

// A refusal as both halves: the sentence to show, and the `error.data` a
// dialog can act on. A body that is not JSON keeps the status only (#328).
async function refusalOf(response) {
  const refusal = { status: response.status, message: 'HTTP ' + response.status, data: null, code: null, path: null };
  try {
    const body = await response.json();
    if (body && body.error) {
      refusal.message = body.error.message || body.error.code || refusal.message;
      refusal.data = body.error.data || null;
      refusal.code = body.error.code || null;
      refusal.path = body.error.path || null;
    }
  } catch (_) {}
  return refusal;
}

// 控制台的每个请求都有截止时间（#550）：daemon 不响应时（升级中、被慢步骤
// 占住、网络卡住），发起请求的那个按钮不能永远留在 disabled 上干等。
const API_TIMEOUT_MS = 15000;
// 少数路由本来就比一次管理调用跑得久：安装包上传要把整个包体传完，升级的
// check/apply 会去下载并校验新包。给它们一条更长的截止，而不是让 15 秒把一次
// 正常的升级判成失败（daemon 那边其实还在继续）。
const API_LONG_TIMEOUT_MS = 120000;

function apiTimeoutError(path, deadline) {
  const error = new Error(
    '请求超时：' + path + ' 在 ' + Math.round(deadline / 1000) + ' 秒内没有响应，请稍后重试'
  );
  // 只有 401 才允许弹登录框。超时是 daemon 的问题，带自己的标记，不能被当成
  // 会话失效。
  error.timeout = true;
  return error;
}

// 带截止时间的 `fetch`。返回同一个 Response，调用方各自保留自己的状态处理；
// 新增的失败只有上面的超时错误。`options.timeout` 可覆盖默认截止（毫秒）。
// 传了 `read` 时，响应体的读取也落在同一条截止里：先回头再卡住的响应体，
// 和根本不回头的 handler 一样会把按钮冻住。
async function boundedFetch(path, options, read) {
  options = options || {};
  const deadline = options.timeout || API_TIMEOUT_MS;
  if (typeof AbortController !== 'function') {
    const response = await fetch(path, options);
    return read ? read(response) : response;
  }
  const controller = new AbortController();
  const timer = setTimeout(function () { controller.abort(); }, deadline);
  const init = Object.assign({}, options, { signal: controller.signal });
  delete init.timeout;
  try {
    const response = await fetch(path, init);
    return read ? await read(response) : response;
  } catch (error) {
    if (error && error.name === 'AbortError') throw apiTimeoutError(path, deadline);
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

async function api(path, options) {
  options = options || {};
  return boundedFetch(path, Object.assign({ credentials: 'same-origin' }, options, {
    headers: authHeaders(options.headers)
  }), async function (response) {
    if (response.status === 401) {
      showLogin();
      throw new Error('需要登录');
    }
    if (!response.ok) {
      const refusal = await refusalOf(response);
      const error = new Error(refusal.message);
      error.status = refusal.status;
      error.data = refusal.data;
      throw error;
    }
    return response.json();
  });
}

function showLogin() {
  $('login').classList.remove('hidden');
  $('main').classList.add('hidden');
  closeConsoleChannel();
  stopEventFallback();
}

// A changed password (settings) or a restart that drops the session (upgrade)
// leaves every subsequent poll answering 401; one handler closes the surface
// and asks for a fresh login.
function sessionExpired() {
  showLogin();
  toast('登录会话已失效，请重新登录', 'info');
}

function showMain() {
  $('login').classList.add('hidden');
  $('main').classList.remove('hidden');
  connectConsole();
  load().then(function () {
    // 能力探针有结果后再恢复 #flows：没有编排能力的构建要退回插件页。
    probeOrchestration().then(applyPageLocation);
    resumeInstallJob();
    if (!DESKTOP_PENDING_PLUGIN) return;
    const pending = DESKTOP_PENDING_PLUGIN;
    DESKTOP_PENDING_PLUGIN = null;
    const service = (LAST_PLUGINS || []).filter(function (item) { return item.id === pending.id; })[0];
    if (service) openPluginUI(service);
    else toast('找不到插件 ' + pending.id, true);
  });
}

const CONSOLE_PREVIEW = location.protocol === 'file:' ||
  new URLSearchParams(location.search).has('preview');
// 一个标签页只有一条 host → client 实时通道：`/api/v1/ws` 推插件、编排、
// 运行列表（#567 删掉了 SSE 回退）。连不上时按 3s/10s/30s 退避重连，
// 断开期间用 10s 慢轮询兜底，不再有第二条事件流。
let CONSOLE_CHANNEL = null;
let CONSOLE_RETRY = 0;
let CONSOLE_RETRY_TIMER = null;
let CONSOLE_FALLBACK_TIMER = null;
let CONSOLE_PING_TIMER = null;
let CONSOLE_WATCHDOG = null;

function connectConsole() {
  if (CONSOLE_PREVIEW) return;
  if (CONSOLE_CHANNEL) return;
  if (typeof WebSocket === 'undefined') {
    startEventFallback();
    return;
  }
  connectConsoleWs();
}

function consoleBackoff() {
  const delay = CONSOLE_RETRY === 0 ? 3000 : CONSOLE_RETRY === 1 ? 10000 : 30000;
  CONSOLE_RETRY = Math.min(CONSOLE_RETRY + 1, 2);
  return delay;
}

// WS 的关闭是浏览器事件，没有自动重连：这里自己按 3s/10s/30s 退避；
// 断开期间由 10s 慢轮询兜底，连接恢复后停掉轮询。
function connectConsoleWs() {
  const scheme = location.protocol === 'https:' ? 'wss://' : 'ws://';
  let socket;
  try {
    socket = new WebSocket(scheme + location.host + '/api/v1/ws');
  } catch (_) {
    startEventFallback();
    CONSOLE_RETRY_TIMER = setTimeout(connectConsole, consoleBackoff());
    return;
  }
  CONSOLE_CHANNEL = socket;
  socket.onopen = function () {
    CONSOLE_RETRY = 0;
    stopEventFallback();
    startConsolePing();
  };
  socket.onmessage = function (event) {
    let message;
    try {
      message = JSON.parse(event.data);
    } catch (_) {
      return;
    }
    armConsoleWatchdog();
    if (message.type === 'snapshot' && message.snapshot) {
      applyConsoleSnapshot(message.snapshot);
    }
  };
  socket.onclose = function () {
    stopConsolePing();
    clearConsoleWatchdog();
    if (CONSOLE_CHANNEL !== socket) return;
    CONSOLE_CHANNEL = null;
    startEventFallback();
    CONSOLE_RETRY_TIMER = setTimeout(connectConsole, consoleBackoff());
  };
  socket.onerror = function () {
    try {
      socket.close();
    } catch (_) {}
  };
}

// 服务端每 30s 发一次 WS ping，浏览器的 pong 是协议层回的，JS 看不到；
// 客户端自己每 25s 发一条 ping，拿到 pong 才重置 75s 看门狗。
function startConsolePing() {
  stopConsolePing();
  armConsoleWatchdog();
  CONSOLE_PING_TIMER = setInterval(function () {
    if (!CONSOLE_CHANNEL || CONSOLE_CHANNEL.readyState !== 1) return;
    CONSOLE_CHANNEL.send('{"type":"ping"}');
  }, 25000);
}

function stopConsolePing() {
  if (!CONSOLE_PING_TIMER) return;
  clearInterval(CONSOLE_PING_TIMER);
  CONSOLE_PING_TIMER = null;
}

function armConsoleWatchdog() {
  clearConsoleWatchdog();
  CONSOLE_WATCHDOG = setTimeout(function () {
    if (!CONSOLE_CHANNEL) return;
    try {
      CONSOLE_CHANNEL.close();
    } catch (_) {}
  }, 75000);
}

function clearConsoleWatchdog() {
  if (!CONSOLE_WATCHDOG) return;
  clearTimeout(CONSOLE_WATCHDOG);
  CONSOLE_WATCHDOG = null;
}

function closeConsoleChannel() {
  if (CONSOLE_RETRY_TIMER) {
    clearTimeout(CONSOLE_RETRY_TIMER);
    CONSOLE_RETRY_TIMER = null;
  }
  stopConsolePing();
  clearConsoleWatchdog();
  const socket = CONSOLE_CHANNEL;
  CONSOLE_CHANNEL = null;
  if (socket) {
    try {
      socket.close();
    } catch (_) {}
  }
}

// 列表只有一条更新路径：首次 `load()` 查询，之后靠同一条通道推快照（#566）。
// 动作成功后通道在线就不回查；只有通道断开时才退回一次查询。
function consoleChannelLive() {
  return CONSOLE_CHANNEL !== null && CONSOLE_CHANNEL.readyState === 1;
}

function refreshAfterAction() {
  if (consoleChannelLive()) return;
  load();
}

function applyConsoleSnapshot(snapshot) {
  if (snapshot.services && typeof applyServicesSnapshot === 'function') {
    applyServicesSnapshot(snapshot.services, snapshot.packages || []);
  }
  if (typeof applyFlowsSnapshot === 'function' &&
      (typeof FLOW_EVENTS_LIVE === 'undefined' || !FLOW_EVENTS_LIVE)) {
    applyFlowsSnapshot(snapshot.flows || [], snapshot.runs || []);
  }
}

function startEventFallback() {
  if (CONSOLE_FALLBACK_TIMER) return;
  CONSOLE_FALLBACK_TIMER = setInterval(function () {
    if (PAGE === 'flows') refreshFlows();
    else if (PAGE === 'plugins') load();
  }, 10000);
}

function stopEventFallback() {
  if (!CONSOLE_FALLBACK_TIMER) return;
  clearInterval(CONSOLE_FALLBACK_TIMER);
  CONSOLE_FALLBACK_TIMER = null;
}

function boot() {
  boundedFetch('/api/v1/services', { credentials: 'same-origin', headers: authHeaders() }).then(function (response) {
    if (response.status === 401) { showLogin(); return; }
    if (RETURN_TO) { location.href = RETURN_TO; return; }
    showMain();
  }).catch(function (error) {
    // 超时不是会话失效：daemon 没应答时不能把人丢到登录框（#550）。启动探针
    // 之前还没有主界面，只能用 toast 说明。
    if (error && error.timeout) {
      toast(error.message, 'err');
      return;
    }
    showLogin();
  });
}

async function login() {
  const password = $('pass').value;
  if (!password) { $('loginMsg').textContent = '请输入密码'; return; }
  try {
    const response = await boundedFetch('/login', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password: password })
    });
    if (!response.ok) { $('loginMsg').textContent = '密码错误'; return; }
    $('pass').value = '';
    $('loginMsg').textContent = '';
    if (RETURN_TO) { location.href = RETURN_TO; return; }
    showMain();
  } catch (error) {
    $('loginMsg').textContent = '登录失败：' + error.message;
  }
}

async function logout() {
  try {
    await boundedFetch('/logout', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'X-Svcd-Csrf': '1' }
    });
  } catch (_) {}
  showLogin();
}

const MARK_COLORS = [
  ['#e8f0ff', '#2f5fcf'],
  ['#e9f7ef', '#1c7a4b'],
  ['#fdf0e3', '#9c5a12'],
  ['#f1edff', '#5744b5'],
  ['#fdeef1', '#ad3c55'],
  ['#e8f6f8', '#146b7b'],
];

// One rule for every icon in the console, matching the store list (#433): the
// plugin's own icon when it has one, otherwise the UI or headless default from
// the catalog's `has_ui`. An installed plugin uses the host's `hasUI`.
function defaultPluginIcon(plugin) {
  const hasUI = plugin && (plugin.has_ui === true || plugin.hasUI === true);
  return hasUI ? DEFAULT_UI_ICON : DEFAULT_HEADLESS_ICON;
}

const STATE_TEXT = {
  running: '运行中', starting: '启动中', stopping: '停止中',
  stopped: '已停止', backoff: '退避重试', failed: '失败'
};

function isUp(state) {
  return state === 'running' || state === 'starting' || state === 'stopping';
}

