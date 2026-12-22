function load() {
  if (BUSY) return Promise.resolve();
  return Promise.all([
    api('/api/v1/services'),
    api('/api/v1/compat').catch(function () { return {}; })
  ]).then(function (result) {
    const data = result[0];
    HOST = result[1] || {};
    const services = (data.services || []).concat(data.packages || []);
    const plugins = services.filter(function (service) { return service.kind === 'plugin'; });
    LAST_PLUGINS = plugins;
    // The catalog source is the host-managed `store` component, not a plugin:
    // it has no UI and cannot be started; `store-ui` is just another row.
    STORE = services.find(function (candidate) {
      return candidate.id === 'store' && candidate.hostManaged === true;
    }) || null;
    if (!STORE && VIEW === 'available') VIEW = 'installed';
    render();
    // A browser refresh clears CATALOG: fetch the store directory once so the
    // 可安装 / 待更新 counts do not sit at an em dash until a tab is clicked. A
    // failed load records CATALOG_ERROR and is not retried by every load(); the
    // user's next 可安装 click can retry it.
    if (STORE && !CATALOG && !CATALOG_LOADING && !CATALOG_ERROR) refreshCatalog();
    return plugins;
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') toast('加载失败：' + error.message, 'err');
    return [];
  });
}

// #558：事件流推来安装列表；保留当前筛选/视图，只更新数据源。
// #561：快照可能因为别的字段（例如 runs）变化而重发；内容没变就不要整表
// 重建——mousedown 与 mouseup 之间换掉按钮会把 click 吞掉。
function applyServicesSnapshot(services, packages) {
  const payload = (services || []).concat(packages || []);
  const key = JSON.stringify(payload);
  if (key === SERVICES_SNAPSHOT) return;
  SERVICES_SNAPSHOT = key;
  const plugins = payload.filter(function (service) {
    return service.kind === 'plugin';
  });
  LAST_PLUGINS = plugins;
  STORE = payload.find(function (candidate) {
    return candidate.id === 'store' && candidate.hostManaged === true;
  }) || null;
  if (!STORE && VIEW === 'available') VIEW = 'installed';
  if (PAGE === 'plugins') render();
}

function renderSummary(plugins) {
  const running = plugins.filter(function (plugin) { return plugin.state === 'running'; }).length;
  $('count').textContent = String(plugins.length);
  $('count').hidden = plugins.length === 0;
  $('summary').textContent = plugins.length === 0 ? '' : running + ' 个运行中';
}

// The last list stays around so a phone turning across the breakpoint can be
// re-rendered into the other action layout without another request.
let LAST_PLUGINS = null;
// 上一份 services 快照的 key；相同的快照不重渲染（#561）。
let SERVICES_SNAPSHOT = null;
let VIEW = 'installed';
let QUERY = '';
let UPDATE_ONLY = false;
let CATALOG = null;
let CATALOG_ERROR = null;
let CATALOG_LOADING = false;
// README is lazy (#431): a detail opens from catalog data alone, and this is
// the cache that keeps reopening the same release from fetching twice.
const CATALOG_DETAIL_CACHE = new Map();
let CATALOG_MORE_SEQ = 0;
let HOST = { platform: '', device: '' };
let STORE = null;
// Every store call is bounded; a stopped or wedged store otherwise holds the
// request until the host's own budget expires and the UI sits on a spinner.
// Five seconds is the operator's rule: past that the section says "try again"
// instead of keeping a click hostage (#447).
const STORE_CALL_TIMEOUT_MS = 5000;
// A saved config only reaches the running plugin after a restart; both editors
// say so with the same words instead of putting a paragraph above the fields
// (#470).
const CONFIG_SAVED_TOAST = '配置已保存，重启插件后生效';
// One detail dialog at a time: a click during the open replaces the previous
// dialog instead of stacking another (#447).
let DETAIL_MODAL = null;
let DETAIL_OPENING = false;
let INSTALL_JOB = null;
let INSTALL_CANCELLING = false;
let QUERY_TIMER = null;
// 复合应用包（#955）的依赖手风琴展开状态：跨快照刷新保留，按应用 id 记。
const EXPANDED_APPS = new Set();

function render() {
  const plugins = LAST_PLUGINS || [];
  if (!STORE && VIEW === 'available') VIEW = 'installed';
  renderTabs(plugins);
  if (VIEW === 'available') renderAvailable(plugins);
  else renderInstalled(plugins);
  renderTopbar();
}

function renderTabs(plugins) {
  const hasStore = STORE !== null;
  const catalogView = VIEW === 'available' || UPDATE_ONLY;
  $('availableTab').hidden = !hasStore;
  $('updatesBtn').hidden = !hasStore;
  const busy = catalogView && CATALOG_LOADING;
  $('catalogRefresh').disabled = busy;
  $('catalogRefresh').classList.toggle('busy', busy);
  const label = UPDATE_ONLY ? '刷新待更新目录' : VIEW === 'available' ? '刷新可安装目录' : '刷新已安装插件';
  $('catalogRefresh').title = busy ? '正在刷新目录…' : label;
  $('catalogRefresh').setAttribute('aria-label', label);
  $('installedTab').textContent = '已安装 ' + plugins.length;
  $('installedTab').classList.toggle('active', VIEW === 'installed');
  $('installedTab').setAttribute('aria-selected', VIEW === 'installed');
  $('availableTab').classList.toggle('active', VIEW === 'available');
  $('availableTab').setAttribute('aria-selected', VIEW === 'available');
  if (hasStore) {
    const rows = availableRows(plugins);
    $('availableTab').textContent = '可安装 ' + (CATALOG ? rows.length : '—');
    const updates = computeUpdates(plugins);
    $('updatesCount').textContent = CATALOG ? String(Object.keys(updates).length) : '—';
    $('updatesBtn').classList.toggle('active', UPDATE_ONLY);
  }
  $('query').placeholder = VIEW === 'available' ? '搜索可安装…' : '搜索已安装…';
  // The phone cards label their columns with ::before rules, so the table has
  // to say which set of columns it is showing: 状态/自启 for the installed
  // list, 大小/平台 for the catalog.
  $('tablewrap').classList.toggle('catalog', VIEW === 'available');
  $('thead').innerHTML = VIEW === 'available'
    ? '<tr><th scope="col">插件</th><th scope="col">版本</th><th scope="col">大小</th><th scope="col">平台</th><th scope="col">操作</th></tr>'
    : '<tr><th scope="col">插件</th><th scope="col">版本</th><th scope="col">状态</th><th scope="col">自启</th><th scope="col">操作</th></tr>';
}

function scheduleQuery(value) {
  QUERY = value;
  clearTimeout(QUERY_TIMER);
  QUERY_TIMER = setTimeout(function () { render(); }, 200);
}

function setView(view) {
  if (view === 'available' && !STORE) return;
  VIEW = view;
  UPDATE_ONLY = false;
  render();
  if (view === 'available' && !CATALOG) refreshCatalog();
}

// The circled refresh is the only refresh now: it reloads whatever list is on
// screen. The installed list comes from `/api/v1/services`; the available and
// pending-update lists both come from the store catalog.
function refreshCurrentView() {
  if (VIEW === 'installed' && !UPDATE_ONLY) {
    const button = $('catalogRefresh');
    if (button) {
      button.disabled = true;
      button.classList.add('busy');
    }
    Promise.resolve(load()).finally(function () {
      renderTabs(LAST_PLUGINS || []);
    });
    return;
  }
  refreshCatalog();
}

function toggleUpdates() {
  if (!STORE) return;
  UPDATE_ONLY = !UPDATE_ONLY;
  if (UPDATE_ONLY) VIEW = 'installed';
  render();
  if (UPDATE_ONLY && !CATALOG) refreshCatalog();
}

function renderInstalled(plugins) {
  LAST_PLUGINS = plugins;
  const updates = computeUpdates(plugins);
  const needle = QUERY.trim().toLowerCase();
  const visible = plugins.filter(function (plugin) {
    if (UPDATE_ONLY && !updates[plugin.id]) return false;
    if (!needle) return true;
    return (plugin.id + ' ' + (plugin.displayName || '')).toLowerCase().indexOf(needle) >= 0;
  });
  const rows = $('rows');
  rows.innerHTML = '';
  $('empty').classList.toggle('hidden', visible.length > 0);
  $('tablewrap').classList.toggle('hidden', visible.length === 0);
  if (visible.length === 0) {
    $('emptyTitle').textContent = UPDATE_ONLY ? '没有待更新的插件' : (needle ? '没有匹配的插件' : '还没有安装任何插件');
    $('emptyHint').textContent = UPDATE_ONLY ? '所有插件都是最新版本；点「待更新」取消过滤。' : (needle ? '换个关键词试试。' : '点右上角的「上传安装」，选一个 .spk 包开始。');
  }
  renderSummary(plugins);
  visible.forEach(function (plugin) {
    const tr = document.createElement('tr');

    const name = document.createElement('td');
    const cell = document.createElement('div');
    cell.className = 'plugin-cell';
    // 复合应用包：只有确实依赖子插件时才显示展开手风琴；只带 flow 的应用没有
    // 可展开的组件，不显示这个按钮。
    const componentCount = Array.isArray(plugin.components) ? plugin.components.length : 0;
    // The tint comes from the id, so a plugin keeps the same colour between
    // reloads; the letter is its own mark, not a stand-in for an icon it lacks.
    const mark = document.createElement('div');
    mark.className = 'plugin-mark';
    mark.textContent = (plugin.displayName || plugin.id).trim().slice(0, 1).toUpperCase();
    let hash = 0;
    for (const unit of plugin.id) hash = (hash * 31 + unit.codePointAt(0)) % 997;
    const markColor = MARK_COLORS[hash % MARK_COLORS.length];
    mark.style.setProperty('--mark-bg', markColor[0]);
    mark.style.setProperty('--mark-ink', markColor[1]);
    // The tile carries the row's primary action: the plugin UI when it has one,
    // the config as the fallback. With neither it is disabled, so a click is a
    // no-op instead of a toast about a page that does not exist.
    const tile = document.createElement('button');
    tile.type = 'button';
    tile.className = 'plugin-mark-button';
    const target = pluginTarget(plugin);
    const agentExtensions = plugin.agentExtensions && plugin.agentExtensions.count > 0
      ? plugin.agentExtensions
      : null;
    const extensionTip = agentExtensions ? agentExtensionTooltip(agentExtensions) : '';
    const extensionCount = agentExtensions ? agentExtensions.count : 0;
    const toolOnly = plugin.toolOnly === true;
    const toolTip = toolOnly
      ? '一次性插件：每次调用起一个短命进程；没有常驻服务'
      : '';
    const detailTips = [extensionTip, toolTip].filter(Boolean).join('\n');
    const accessibleLabel = target.label +
      (extensionCount ? '，包含 ' + extensionCount + ' 个 Agent 扩展' : '') +
      (toolOnly ? '，一次性插件' : '');
    tile.disabled = !target.entry;
    tile.title = detailTips ? target.title + '\n' + detailTips : target.title;
    tile.setAttribute('aria-label', accessibleLabel);
    if (target.entry) tile.setAttribute('aria-haspopup', 'dialog');
    tile.onclick = function () { openPluginEntry(plugin); };
    // The package's own icon when it ships one; otherwise the same default the
    // store list picks for this plugin. The letter is only the broken-image
    // last resort.
    const icon = document.createElement('img');
    icon.className = 'plugin-mark plugin-icon';
    icon.src = plugin.icon || defaultPluginIcon(plugin);
    icon.alt = '';
    icon.loading = 'lazy';
    icon.referrerPolicy = 'no-referrer';
    icon.onerror = function () { icon.replaceWith(mark); };
    tile.appendChild(icon);
    // #1132：只表示“这个插件声明了 Agent 扩展”，不表示扩展已经启用；
    // 启用状态由 Agent 设置 → 扩展管理，宿主这里不提供开关。
    if (agentExtensions) {
      const extBadge = document.createElement('span');
      extBadge.className = 'plugin-agent-ext-badge';
      extBadge.setAttribute('aria-hidden', 'true');
      extBadge.innerHTML = PLUGIN_AGENT_EXT_BADGE_ICON;
      tile.appendChild(extBadge);
    }
    // 一次性（tool-only）插件用图标角标表示每次调用起一个短命进程；
    // 说明留在 tooltip 与无障碍标签里，不再在 id 后显示“一次性”文字。
    if (toolOnly) {
      const toolBadge = document.createElement('span');
      toolBadge.className = 'plugin-tool-badge';
      toolBadge.setAttribute('aria-hidden', 'true');
      toolBadge.innerHTML = PLUGIN_TOOL_ONLY_BADGE_ICON;
      tile.appendChild(toolBadge);
    }
    cell.appendChild(tile);

    const main = document.createElement('div');
    main.className = 'plugin-main';
    const nameLine = document.createElement('div');
    nameLine.className = 'plugin-name-line';
    // The name is the same entry as the tile: one row, one primary target.
    const strong = document.createElement(target.entry ? 'button' : 'div');
    strong.className = 'plugin-name' + (target.entry ? ' plugin-name-link' : '');
    if (target.entry) {
      strong.type = 'button';
      strong.title = detailTips ? target.title + '\n' + detailTips : target.title;
      strong.setAttribute('aria-label', accessibleLabel);
      strong.setAttribute('aria-haspopup', 'dialog');
      strong.onclick = function () { openPluginEntry(plugin); };
    }
    strong.textContent = plugin.displayName || plugin.id;
    nameLine.appendChild(strong);
    // 展开/折叠依赖子插件的箭头跟在名称后面，比左侧大按钮更紧凑。
    if (plugin.isComposite === true && componentCount > 0) {
      const expanded = EXPANDED_APPS.has(plugin.id);
      const toggle = document.createElement('button');
      toggle.type = 'button';
      toggle.className = 'accordion-toggle';
      toggle.innerHTML = expanded ? PLUGIN_ACCORDION_COLLAPSE_ICON : PLUGIN_ACCORDION_EXPAND_ICON;
      toggle.title = expanded ? '收起依赖子插件' : '展开依赖子插件';
      toggle.setAttribute('aria-expanded', String(expanded));
      toggle.setAttribute('aria-label', (expanded ? '收起 ' : '展开 ') + (plugin.displayName || plugin.id) + ' 的依赖子插件');
      toggle.onclick = function (event) {
        event.stopPropagation();
        toggleAppComponents(plugin.id);
      };
      nameLine.appendChild(toggle);
    }
    main.appendChild(nameLine);
    // The second line is the id plus the plugin root it sits on: the number is
    // its position in the configured root list (1-based, the order the settings
    // page shows). The full path is long enough to ruin a row, so it only shows
    // up in the tip.
    const where = document.createElement('div');
    where.className = 'install-root';
    where.textContent = plugin.id;
    const badge = document.createElement('span');
    badge.className = 'root-index';
    badge.textContent = plugin.installRootIndex ? String(plugin.installRootIndex) : '';
    badge.hidden = !plugin.installRootIndex;
    where.appendChild(badge);
    if (plugin.installDir) where.title = '安装位置：' + plugin.installDir;
    main.appendChild(where);
    cell.appendChild(main);
    name.appendChild(cell);
    tr.appendChild(name);

    const version = document.createElement('td');
    version.className = 'version';
    if (plugin.version) {
      version.appendChild(versionButton(plugin.version, function () { openInstalledDetail(plugin); },
        '查看 ' + (plugin.displayName || plugin.id) + ' 的详情'));
    }
    const update = updates[plugin.id];
    if (update && update.variant && update.variant.version) {
      const link = document.createElement('button');
      link.type = 'button';
      link.className = 'version-link';
      link.textContent = '→ ' + update.variant.version;
      link.title = '更新到 ' + update.variant.version;
      link.setAttribute('aria-label', '更新 ' + (plugin.displayName || plugin.id) + ' 到 ' + update.variant.version);
      link.onclick = function () { installCatalog(update.row, update.variant); };
      version.appendChild(document.createTextNode(' '));
      version.appendChild(link);
    }
    tr.appendChild(version);

    const running = isUp(plugin.state);
    const bad = plugin.state === 'failed' || plugin.state === 'backoff';
    const state = document.createElement('td');
    const stateTag = document.createElement('span');
    if (toolOnly) {
      // A one-shot package has no supervised process, so "已停止" would be a
      // false statement. Its only real switch is enabled/disabled.
      const on = plugin.enabled === true;
      stateTag.className = 'tag click ' + (on ? 'on' : 'off');
      stateTag.textContent = on ? '已启用' : '已禁用';
      stateTag.title = on ? '点击禁用' : '点击启用';
      stateTag.onclick = function () { act(on ? 'disable' : 'enable', plugin.id); };
    } else {
      stateTag.className = 'tag click ' + (bad ? 'bad' : running ? 'on' : 'off');
      stateTag.textContent = STATE_TEXT[plugin.state] || plugin.state;
      stateTag.title = running ? '点击停止' : '点击启动';
      stateTag.onclick = function () { act(running ? 'stop' : 'start', plugin.id); };
    }
    state.appendChild(stateTag);
    tr.appendChild(state);

    // The switch fills from the left when it is on; the click is the same
    // enable/disable call the text tag used to make (#441). A one-shot package
    // has no boot to arm, so the column is empty for it: its 状态 tag is the
    // on/off switch.
    const auto = document.createElement('td');
    if (toolOnly) {
      auto.textContent = '—';
      auto.title = '一次性插件没有开机自启';
    } else {
      const autoSwitch = document.createElement('button');
      autoSwitch.type = 'button';
      autoSwitch.className = 'autostart-switch' + (plugin.enabled ? ' on' : '');
      autoSwitch.setAttribute('role', 'switch');
      autoSwitch.setAttribute('aria-checked', String(Boolean(plugin.enabled)));
      autoSwitch.setAttribute('aria-label', '开机自启：' + (plugin.enabled ? '开' : '关'));
      autoSwitch.title = plugin.enabled ? '点击关闭自启' : '点击开启自启';
      autoSwitch.onclick = function () { act(plugin.enabled ? 'disable' : 'enable', plugin.id); };
      auto.appendChild(autoSwitch);
    }
    tr.appendChild(auto);

    // Entering the app belongs to the name/tile (#370). Its config is a
    // management action, first in the row, and only for a plugin that ships one
    // (#383).
    const actions = document.createElement('td');
    const actionRow = document.createElement('div');
    actionRow.className = 'actions';
    if (plugin.hasConfig === true) {
      actionRow.appendChild(rowActionButton({
        label: '配置',
        icon: 'config',
        title: '编辑这个插件的配置',
        run: function () { openConfig(plugin.id); }
      }));
    }
    if (desktopClient() && plugin.hasUI === true) {
      actionRow.appendChild(rowActionButton({
        label: '快捷方式',
        icon: 'shortcut',
        title: '在桌面创建这个插件的快捷方式',
        run: function () { createShortcut(plugin.id, plugin.displayName || plugin.id); }
      }));
    }
    actionRow.appendChild(rowActionButton({
      label: '导出',
      icon: 'export',
      title: '签名安装包 + 当前活动配置（.spkb）',
      run: function () { exportPlugin(plugin.id, 'backup'); }
    }));
    actionRow.appendChild(rowActionButton({ label: '日志', icon: 'logs', title: '查看这个插件的日志', run: function () { openLogs(plugin.id); } }));
    actionRow.appendChild(rowActionButton({ label: '删除', icon: 'remove', danger: true, title: '卸载这个插件', run: function () { removePlugin(plugin.id); } }));
    actions.appendChild(actionRow);
    tr.appendChild(actions);

    rows.appendChild(tr);
    if (plugin.isComposite === true && componentCount > 0 && EXPANDED_APPS.has(plugin.id)) {
      (plugin.components || []).forEach(function (component) {
        rows.appendChild(componentRow(plugin, component));
      });
    }
  });
}

// Agent 扩展的悬停提示：列出限定 id、类型与权限，说明启用入口在 Agent 自己
// 的设置页，宿主角标不提供启用开关。
function agentExtensionTooltip(extensions) {
  const lines = ['Agent 扩展（在 Agent 设置 → 扩展中启用）：'];
  for (const extension of extensions.extensions || []) {
    const permissions = Array.isArray(extension.permissions) && extension.permissions.length
      ? '权限：' + extension.permissions.join('、')
      : '权限：无';
    lines.push('- ' + (extension.qualifiedId || extension.id) +
      ' [' + (extension.type || '未知类型') + '] ' + permissions);
  }
  return lines.join('\n');
}

function toggleAppComponents(id) {
  if (EXPANDED_APPS.has(id)) EXPANDED_APPS.delete(id);
  else EXPANDED_APPS.add(id);
  renderInstalled(LAST_PLUGINS || []);
}

// 手风琴的一行子插件：状态/版本/配置/UI（有 ui 时）/操作入口。条目按当前
// 应用自己的配置与实例展示，即使同一安装载荷也被别的应用共享。
function componentRow(app, component) {
  const tr = document.createElement('tr');
  tr.className = 'plugin-component-row';
  const name = document.createElement('td');
  const cell = document.createElement('div');
  cell.className = 'plugin-component-cell';
  const branch = document.createElement('span');
  branch.className = 'plugin-component-branch';
  branch.setAttribute('aria-hidden', 'true');
  branch.textContent = '└';
  cell.appendChild(branch);
  const main = document.createElement('div');
  main.className = 'plugin-component-main';
  const title = document.createElement('div');
  title.className = 'plugin-component-name';
  title.textContent = component.displayName || component.dep || component.id || '';
  main.appendChild(title);
  const sub = document.createElement('div');
  sub.className = 'install-root';
  sub.textContent = (component.dep || component.id || '') + (component.error ? ' · ' + component.error : '');
  main.appendChild(sub);
  cell.appendChild(main);
  name.appendChild(cell);
  tr.appendChild(name);

  const version = document.createElement('td');
  version.className = 'version';
  version.textContent = component.version || '—';
  tr.appendChild(version);

  const state = document.createElement('td');
  const stateTag = document.createElement('span');
  const bad = component.state === 'failed' || component.state === 'backoff';
  const running = isUp(component.state);
  stateTag.className = 'tag ' + (bad ? 'bad' : running ? 'on' : 'off');
  stateTag.textContent = STATE_TEXT[component.state] || component.state || '未知';
  if (component.error) stateTag.title = component.error;
  state.appendChild(stateTag);
  tr.appendChild(state);

  const auto = document.createElement('td');
  auto.textContent = '—';
  auto.title = '子插件由宿主组件运行时按应用配置拉起，没有独立自启开关';
  tr.appendChild(auto);

  const actions = document.createElement('td');
  const actionRow = document.createElement('div');
  actionRow.className = 'actions';
  if (component.hasConfig === true) {
    actionRow.appendChild(rowActionButton({
      label: '配置',
      icon: 'config',
      title: '编辑应用 ' + app.id + ' 对 ' + component.dep + ' 的配置',
      run: function () {
        if (component.hasConfigSchema === true) openCompositeConfig(app, component.dep);
        else openComponentRawConfig(app, component);
      }
    }));
  }
  if (component.hasUI === true) {
    actionRow.appendChild(rowActionButton({
      label: '界面',
      icon: 'ui',
      title: '打开 ' + (component.displayName || component.dep) + ' 的页面（按此应用的配置实例路由）',
      run: function () { openComponentUI(app, component); }
    }));
  }
  actionRow.appendChild(rowActionButton({
    label: '日志',
    icon: 'logs',
    title: '查看 ' + component.dep + ' 在此应用下的实例日志',
    run: function () { openComponentLogs(app.id, component.dep, component.displayName || component.dep); }
  }));
  actions.appendChild(actionRow);
  tr.appendChild(actions);
  return tr;
}

