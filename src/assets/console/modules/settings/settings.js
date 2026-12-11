// Plugin roots are a list, and the list *is* the priority order (#298): a root
// is added or removed, never rewritten. Re-typing an occupied path is the move
// the host refuses with a 409, and a typo is corrected by removing the row and
// adding the right one. The default root and every root that still holds
// plugins cannot be removed; the host refuses the same removal server-side.
function pluginRootsField(entry, mark, unmark) {
  const wrap = document.createElement('div');
  wrap.className = 'roots root-editor';
  const rows = [];
  // The add field is created after the first rows, yet it must stay the last
  // thing in the list: every row is inserted before it (null until it exists).
  let draft = null;
  const roots = Array.isArray(entry.roots) ? entry.roots : [];
  const initial = roots
    .map(function (root) { return String(root.path || '').trim(); })
    .filter(function (path) { return path; })
    .join(',');

  function sync() {
    const joined = rows.map(function (item) { return item.path; }).join(',');
    if (joined === initial) unmark(entry.key);
    else mark(entry.key, joined);
  }

  function addRow(path, plugins, locked, isDefault) {
    const row = document.createElement('div');
    row.className = 'root-row';

    const icon = document.createElement('span');
    icon.className = 'root-icon';
    icon.innerHTML = ROOT_FOLDER_ICON;
    row.appendChild(icon);

    const text = document.createElement('span');
    text.className = 'root-row-path';
    text.textContent = path;
    text.title = path;
    row.appendChild(text);

    if (isDefault) {
      const flag = document.createElement('span');
      flag.className = 'roots-note root-flag';
      flag.textContent = '默认';
      row.appendChild(flag);
    }

    if (plugins > 0) {
      const note = document.createElement('span');
      note.className = 'roots-note';
      note.textContent = plugins + ' 个插件';
      row.appendChild(note);
    }

    const item = { row: row, path: path };
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'root-remove';
    remove.innerHTML = ROOT_REMOVE_ICON;
    remove.setAttribute('aria-label', '删除根 ' + path);
    remove.onclick = function () {
      if (locked) return;
      const at = rows.indexOf(item);
      if (at >= 0) rows.splice(at, 1);
      row.remove();
      sync();
    };
    remove.title = locked
      ? (plugins > 0 ? '还有插件在这个根上，先移走或卸载' : '宿主自己的根，不能删')
      : '不再使用这个根';
    remove.disabled = locked;
    row.appendChild(remove);

    if (draft) wrap.insertBefore(row, draft);
    else wrap.appendChild(row);
    rows.push(item);
    return item;
  }

  roots.forEach(function (root) {
    const path = String(root.path || '').trim();
    if (!path) return;
    const plugins = Number(root.plugins || 0);
    // The default root is the host's own: dropping it would silently change
    // where an install lands when nothing is configured.
    addRow(path, plugins, Boolean(root.default) || plugins > 0, Boolean(root.default));
  });

  // A typed path becomes a row when it is added, and from then on it is a path
  // like any other. Nothing half-typed can reach the document. The field is
  // appended once and every row lands above it, so the input stays at the end
  // of the list no matter where the root came from (#467).
  draft = document.createElement('div');
  draft.className = 'root-add';
  const field = document.createElement('span');
  field.className = 'root-add-field';
  const addIcon = document.createElement('span');
  addIcon.className = 'root-add-icon';
  addIcon.innerHTML = ROOT_ADD_ICON;
  const input = document.createElement('input');
  input.type = 'text';
  input.placeholder = '/mnt/sd/svcd/plugins';
  field.appendChild(addIcon);
  field.appendChild(input);
  const add = button('+ 新增根', 'ghost', function () {
    const path = input.value.trim();
    if (!path) return;
    if (rows.some(function (item) { return item.path === path; })) {
      toast('这个根已经在列表里');
      return;
    }
    input.value = '';
    addRow(path, 0, false);
    sync();
  });
  input.onkeydown = function (event) {
    if (event.key === 'Enter') {
      event.preventDefault();
      add.click();
    }
  };
  add.className = 'ghost root-add-btn';
  draft.appendChild(field);
  draft.appendChild(add);
  wrap.appendChild(draft);
  return wrap;
}

function openSettings(group, onClose) {
  if (BUSY) return;
  closeMore();
  lock(true);
  api('/api/v1/settings').then(function (data) {
    lock(false);
    showSettingsModal(data, group, onClose);
  }).catch(function (error) {
    lock(false);
    toast('读取设置失败：' + error.message, 'err');
  });
}

const CORE_PACKAGE_ICON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 8 12 3 3 8v8l9 5 9-5z"/><path d="m3 8 9 5 9-5"/><path d="M12 13v8"/></svg>';

/// 系统组件：宿主托管的 core 包。只列与升级，不给启停/卸载。
///
/// 它们不是插件（ADR-0050），所以在设置里单独一页：插件页看不到它们，这里
/// 也不提供启停/卸载，只有版本和升级入口。
///
/// 最新版本来自插件商店的只读目录（`search(kind=core)`，ADR-0050「商店只有
/// 检索」）：商店只给目录，升级本身仍走宿主自己的 install job
/// （`POST /api/v1/installs`，`domain: "core"`）。只有目录版本严格更新时才
/// 显示升级按钮；目录拿不到——没装商店、旧商店不认 `kind=core`、商店起不来
/// ——只是没有升级入口，已装组件照常列出。
function systemComponentsPage() {
  const page = document.createElement('div');
  page.className = 'settings-card system-core-card';
  const head = document.createElement('div');
  head.className = 'system-core-head';
  const headText = document.createElement('div');
  headText.className = 'system-core-headtext';
  const title = document.createElement('h2');
  title.textContent = '系统组件';
  const count = document.createElement('span');
  count.className = 'system-core-count';
  count.hidden = true;
  title.appendChild(count);
  headText.appendChild(title);
  const hint = document.createElement('p');
  hint.className = 'muted system-core-hint';
  hint.textContent = '宿主托管：未安装的可以安装；有更新版本时可以升级；它们不出现在插件列表里。';
  headText.appendChild(hint);
  head.appendChild(headText);
  page.appendChild(head);
  const list = document.createElement('div');
  list.className = 'system-core-list';
  const loading = document.createElement('p');
  loading.className = 'system-core-loading muted';
  loading.textContent = '读取中…';
  list.appendChild(loading);
  page.appendChild(list);
  // One row shape for both states: an installed core and a catalog offer
  // differ in their actions and their state word, not in how the row is
  // built. The actions call back with the button (for its busy/disabled
  // state) and the identity line (where a failure note stays on its row).
  function buildRow(spec) {
    const item = document.createElement('div');
    item.className = 'system-core-row' + (spec.catalogOnly ? ' is-available' : '');

    const glyph = document.createElement('span');
    glyph.className = 'system-core-glyph';
    glyph.setAttribute('aria-hidden', 'true');
    glyph.textContent = (spec.name || spec.id || '?').slice(0, 1).toUpperCase();
    item.appendChild(glyph);

    const identity = document.createElement('div');
    identity.className = 'system-core-identity';
    const titleLine = document.createElement('div');
    titleLine.className = 'system-core-title';
    const name = document.createElement('span');
    name.className = 'system-core-name';
    name.textContent = spec.name || spec.id;
    titleLine.appendChild(name);
    const version = document.createElement('span');
    version.className = 'system-core-version';
    version.textContent = 'v' + (spec.version || '?');
    titleLine.appendChild(version);
    identity.appendChild(titleLine);
    // 第二行只放附带事实（包大小 / 已是最新）。主标题已经是 id，再重复一遍
    // 没有信息量；读屏靠 metaLabel 知道这个数字是包大小。
    if (spec.meta) {
      const meta = document.createElement('span');
      meta.className = 'system-core-ref';
      meta.textContent = spec.meta;
      if (spec.metaLabel) meta.setAttribute('aria-label', spec.metaLabel);
      identity.appendChild(meta);
    }
    item.appendChild(identity);

    const state = document.createElement('span');
    state.className = 'system-core-state ' + (spec.tone || 'off');
    state.textContent = spec.stateText;
    item.appendChild(state);

    if (spec.actions && spec.actions.length) {
      const actions = document.createElement('div');
      actions.className = 'system-core-actions';
      spec.actions.forEach(function (action) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = action.kind === 'primary' ? 'small' : 'ghost small';
        btn.textContent = action.label;
        btn.disabled = Boolean(action.disabled);
        if (action.title) btn.title = action.title;
        if (action.onClick && !btn.disabled) {
          btn.onclick = function () { action.onClick(btn, identity); };
        }
        actions.appendChild(btn);
      });
      item.appendChild(actions);
    }
    return item;
  }

  function render(cores, latest) {
    list.textContent = '';
    const available = latest || {};
    const installed = {};
    cores.forEach(function (service) { installed[service.id] = true; });
    // The list is one place for both states: what this host already runs and
    // what the store offers but the host has not installed yet (ADR-0050: a
    // release's `core/` directory and the generic install job are the two
    // delivery paths). A row's state tells the two apart.
    const pending = Object.keys(available).filter(function (id) {
      return !installed[id];
    }).sort();
    if (!cores.length && !pending.length) {
      const empty = document.createElement('div');
      empty.className = 'system-core-empty';
      const art = document.createElement('span');
      art.className = 'empty-art system-core-empty-art';
      art.innerHTML = CORE_PACKAGE_ICON;
      art.setAttribute('aria-hidden', 'true');
      empty.appendChild(art);
      const emptyTitle = document.createElement('p');
      emptyTitle.className = 'system-core-empty-title';
      emptyTitle.textContent = '没有可用的系统组件';
      empty.appendChild(emptyTitle);
      const emptyHint = document.createElement('p');
      emptyHint.className = 'muted';
      emptyHint.textContent = '商店里有系统组件时它们会出现在这里；已安装的只能升级。';
      empty.appendChild(emptyHint);
      list.appendChild(empty);
      return;
    }
    count.textContent = String(cores.length + pending.length);
    count.hidden = false;
    cores.forEach(function (service) {
      // Only a strictly newer catalog version is an upgrade. Equal means the
      // build is current; older means the catalog cannot roll a core back
      // (ADR-0050), so neither is an action.
      const available = latest ? latest[service.id] : null;
      const newer = Boolean(available) &&
        compareVersions(available.facts.version, service.version) > 0;
      // 只有宿主读出来的当前版本 payload 大小才算这一行的大小。目录行里的
      // size 是「最新版本」的包，升级场景下和行上的旧版本对不上，不混用。
      const size = Number(service.size) > 0 ? Number(service.size) : 0;
      const sizeText = size > 0 ? settingsBytesText(size) : '';
      const actions = [];
      // A system component owns its config like a plugin does (ADR-0050); the
      // edit surface is the same schema form, opened from this row. Saving
      // restarts the component on the host, which is how it applies.
      if (service.hasConfig === true) {
        actions.push({
          label: '配置',
          onClick: function () { openConfig(service.id); },
        });
      }
      // 只有严格更新的目录版本才出现「升级」；已是最新时这一行没有升级入口。
      if (newer) {
        actions.push({
          label: '升级',
          kind: 'primary',
          onClick: function (upgrade, identity) {
            systemCoreUpgrade(service, available, identity, upgrade, load);
          },
        });
      }
      // Hide the action, not just disable it; keep the reason visible so
      // "no button" does not read as a rendering bug.
      const metaParts = [];
      if (sizeText) metaParts.push(sizeText);
      if (available && !newer) metaParts.push('已是最新');
      list.appendChild(buildRow({
        id: service.id,
        name: service.id,
        version: service.version,
        meta: metaParts.join(' · '),
        metaLabel: sizeText ? '包大小 ' + sizeText : '',
        stateText: service.toolOnly === true ? '已安装' : settingsSystemStateText(service.state),
        tone: service.toolOnly === true ? 'on' : settingsSystemStateTone(service.state),
        actions: actions,
      }));
    });
    pending.forEach(function (id) {
      const facts = available[id].facts;
      const size = Number(facts.size) > 0 ? Number(facts.size) : 0;
      const sizeText = size > 0 ? settingsBytesText(size) : '';
      list.appendChild(buildRow({
        id: facts.id,
        name: facts.id,
        version: facts.version,
        meta: sizeText,
        metaLabel: sizeText ? '包大小 ' + sizeText : '',
        catalogOnly: true,
        stateText: '未安装',
        tone: 'off',
        actions: [{
          label: '安装',
          kind: 'primary',
          onClick: function (install, identity) {
            systemCoreInstall(facts, identity, install, load);
          },
        }],
      }));
    });
  }

  function load() {
    // The installed list must not wait on the catalog: a stopped or old store
    // would hold the page on "读取中…" for its whole budget. Paint first, then
    // fill the upgrade buttons in when (and if) the catalog answers.
    return api('/api/v1/services').then(function (body) {
      const services = body.services || [];
      // The sheet can open before the plugins module's boot load finishes; this
      // page already has the services list, so name the store from the same
      // fact instead of reporting "no upgrade source" for an installed one.
      if (!STORE) {
        STORE = services.find(function (service) {
          return service.id === 'store' && service.hostManaged === true;
        }) || null;
      }
      const cores = Array.isArray(body.cores)
        ? body.cores.filter(function (service) {
            return service.hostManaged === true;
          })
        : services.filter(function (service) {
            return service.hostManaged === true;
          });
      render(cores, null);
      return systemCoreCatalog().then(function (latest) {
        if (latest) render(cores, latest);
      });
    }).catch(function (error) {
      list.textContent = '';
      const failed = document.createElement('p');
      failed.className = 'system-core-error';
      failed.textContent = '读取系统组件失败：' + error.message;
      list.appendChild(failed);
    });
  }

  load();
  return page;
}

/// The core packages the store's read-only catalog offers this host, newest per
/// id. `null` means "no upgrade source" — no store core, or a failed lookup —
/// which is a normal state, not an error.
function systemCoreCatalog() {
  if (!STORE) return Promise.resolve(null);
  // The store is a core component: it cannot be started, and a failed lookup is
  // "no upgrade source", not an error for the installed components.
  return storeSearch('core').then(function (body) {
    return catalogIndex(body.items);
  }).catch(function () {
    return null;
  });
}

/// Start the host install job for one core. The store only hands over bytes;
/// the job owns the transaction, the signature gate and the rollback.
function systemCoreUpgrade(service, available, identity, button, reload, action) {
  const installing = action === 'install';
  const facts = available.facts;
  if (!facts.size) {
    toast(installing ? '目录缺少包大小，无法安装' : '目录缺少包大小，无法升级', 'err');
    return;
  }
  button.disabled = true;
  button.textContent = installing ? '安装中…' : '升级中…';
  const note = systemCoreNote(identity, '正在下载并安装 v' + facts.version + '…');
  const body = {
    source: 'catalog',
    store: STORE.id,
    id: facts.id,
    name: facts.name,
    version: facts.version,
    platform: facts.platform,
    size: facts.size,
    strategy: 'replace',
    domain: 'core'
  };
  if (facts.device) body.device = facts.device;
  const failed = function (message) {
    note.textContent = (installing ? '安装失败：' : '升级失败：') + message;
    note.classList.add('err');
    button.disabled = false;
    button.textContent = installing ? '安装' : '升级';
  };
  followInstallJob(body, {
    done: function (job) {
      toast('系统组件 ' + service.id + (installing ? ' 已安装 v' : ' 已升级到 v') + (job.version || facts.version), 'ok');
      reload();
    },
    failed: function (job) {
      failed(job.error || job.message || '未知原因');
    },
    error: function (error) {
      failed(error.message);
    }
  });
}

/// Install one system component the store offers but the host does not run
/// yet. Same transaction as an upgrade; the copy and the enabled marker are the
/// only differences (the host writes `enabled` on a fresh core install).
function systemCoreInstall(facts, identity, button, reload) {
  systemCoreUpgrade({ id: facts.id }, { facts: facts }, identity, button, reload, 'install');
}

/// The inline line under one component's name: a failed upgrade has to stay on
/// the row it belongs to.
function systemCoreNote(identity, text) {
  const note = document.createElement('span');
  note.className = 'system-core-note';
  note.textContent = text;
  identity.appendChild(note);
  return note;
}

/// The short state label; the raw state names are the host's wire words.
function settingsSystemStateText(state) {
  const labels = {
    running: '运行中',
    starting: '启动中',
    stopped: '已停止',
    stopping: '停止中',
    failed: '失败',
    degraded: '降级',
  };
  return labels[state] || state || '未知';
}

/// The pill's colour follows the same state table as its word: one place to
/// add a state, so the label and the tone cannot disagree.
function settingsSystemStateTone(state) {
  if (state === 'running') return 'on';
  if (state === 'failed' || state === 'degraded') return 'bad';
  return 'off';
}

function settingsValueText(value, kind) {
  if (value === null || value === undefined) return '-';
  if (typeof value === 'boolean') return value ? '开' : '关';
  if (kind === 'bytes') return settingsBytesText(value);
  return String(value);
}

// Byte facts read at a glance ("512.0 MiB"), not as raw counts. The probe rows
// are read-only facts, and a count nobody can size up is not a fact you can use.
function settingsBytesText(value) {
  const bytes = Number(value);
  if (!Number.isFinite(bytes) || bytes <= 0) return String(value);
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let size = bytes;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return (unit === 0 ? String(size) : size.toFixed(1)) + ' ' + units[unit];
}

// The document accepts all of these spellings for a boolean (see parse_bool in
// platform/settings.rs); the form must not treat "false" as "on".
function settingsBool(value) {
  if (typeof value === 'boolean') return value;
  const text = String(value === null || value === undefined ? '' : value).trim().toLowerCase();
  if (text === 'true' || text === '1' || text === 'on' || text === 'yes') return true;
  if (text === 'false' || text === '0' || text === 'off' || text === 'no') return false;
  return null;
}

function settingsBoolValue(entry) {
  const current = settingsBool(entry.value);
  const effective = settingsBool(entry.effective);
  return (current === null ? effective : current) === false ? 'off' : 'on';
}

// A checkbox styled as a switch: a two-option select works but reads as a
// form, not as a state. The document accepts "on"/"off" as the wire spelling.
function settingsSwitch(entry, mark, unmark) {
  const label = document.createElement('label');
  label.className = 'switch';
  const input = document.createElement('input');
  input.type = 'checkbox';
  input.checked = settingsBoolValue(entry) === 'on';
  input.setAttribute('aria-label', entry.label || entry.key);
  const track = document.createElement('span');
  track.className = 'track';
  const state = document.createElement('span');
  state.className = 'switch-state';
  state.textContent = input.checked ? '开' : '关';
  const initial = input.checked;
  input.onchange = function () {
    state.textContent = input.checked ? '开' : '关';
    if (input.checked === initial) unmark(entry.key);
    else mark(entry.key, input.checked ? 'on' : 'off');
  };
  label.appendChild(input);
  label.appendChild(track);
  label.appendChild(state);
  return label;
}

const SETTINGS_SOURCE_TEXT = {
  env: '环境变量覆盖',
  file: '来自文件',
  derived: '默认/派生'
};

function settingsTipLine(label, text) {
  const line = document.createElement('div');
  line.className = 'tip-line';
  const tag = document.createElement('span');
  tag.className = 'tip-tag';
  tag.textContent = label + '：';
  line.appendChild(tag);
  line.appendChild(document.createTextNode(text || '-'));
  return line;
}

function hideSettingsTip() {
  const tip = $('tip');
  tip.hidden = true;
  tip.textContent = '';
}

// One tip element serves the settings sheet and the plugin config sheet: the
// caller only picks the key line and the label/value pairs below it.
function showTip(anchor, key, lines) {
  const tip = $('tip');
  tip.textContent = '';
  if (key) {
    const head = document.createElement('div');
    head.className = 'tip-key';
    head.textContent = key;
    tip.appendChild(head);
  }
  lines.forEach(function (line) {
    if (line[1] === undefined || line[1] === null || line[1] === '') return;
    tip.appendChild(settingsTipLine(line[0], line[1]));
  });
  tip.hidden = false;
  const gap = 8;
  const rect = anchor.getBoundingClientRect();
  const width = tip.offsetWidth;
  const height = tip.offsetHeight;
  let left = rect.left + rect.width / 2 - width / 2;
  left = Math.max(gap, Math.min(left, window.innerWidth - width - gap));
  let top = rect.bottom + gap;
  if (top + height > window.innerHeight - gap) top = rect.top - height - gap;
  tip.style.left = left + 'px';
  tip.style.top = Math.max(gap, top) + 'px';
}

function showSettingsTip(anchor, entry, extra) {
  const lines = [
    ['说明', entry.doc],
    ['推荐', entry.recommend],
    ['默认', entry.default]
  ];
  if (entry.source && entry.source !== 'derived') {
    lines.push(['来源', SETTINGS_SOURCE_TEXT[entry.source] || '']);
  }
  if (extra) lines.push(['注意', extra]);
  showTip(anchor, entry.key, lines);
}

function settingsHelp(entry, extra) {
  const help = document.createElement('button');
  help.type = 'button';
  help.className = 'help';
  help.textContent = '?';
  help.setAttribute('aria-label', (entry.label || entry.key) + '（' + entry.key + '）的说明');
  help.setAttribute('aria-describedby', 'tip');
  help.addEventListener('mouseenter', function () { showSettingsTip(help, entry, extra); });
  help.addEventListener('mouseleave', hideSettingsTip);
  help.addEventListener('focus', function () { showSettingsTip(help, entry, extra); });
  help.addEventListener('blur', hideSettingsTip);
  help.addEventListener('click', function (event) {
    event.stopPropagation();
    showSettingsTip(help, entry, extra);
  });
  return help;
}

function settingsLabel(entry, extra) {
  const label = document.createElement('div');
  label.className = 'setting-label';
  const name = document.createElement('span');
  name.className = 'setting-name';
  name.textContent = entry.label || entry.key;
  label.appendChild(name);
  label.appendChild(settingsHelp(entry, extra));
  return label;
}

function showSettingsModal(data, initialGroup, onClose) {
  const modal = document.createElement('div');
  modal.className = 'modal';
  const panel = document.createElement('div');
  panel.className = 'panel sheet';

  const head = document.createElement('div');
  head.className = 'sheet-head';
  const title = document.createElement('h1');
  title.textContent = '设置';
  head.appendChild(title);

  const body = document.createElement('div');
  body.className = 'sheet-body';

  const changes = {};
  let passwordMismatch = false;
  let status = null;
  let restarting = false;
  const groups = [];
  const byGroup = {};
  data.keys.forEach(function (entry) {
    if (!byGroup[entry.group]) {
      byGroup[entry.group] = [];
      groups.push(entry.group);
    }
    byGroup[entry.group].push(entry);
  });

  function mark(key, value) {
    changes[key] = value;
    markTabs();
  }

  // A row editor can wander back to where it started; then there is nothing to
  // save, and writing the line anyway would restart the daemon for no reason.
  function unmark(key) {
    delete changes[key];
    markTabs();
  }

  function field(entry) {
    const row = document.createElement('div');
    row.className = 'setting';
    row.appendChild(settingsLabel(entry));

    const control = document.createElement('div');
    control.className = 'setting-control';
    if (!entry.editable) {
      const value = document.createElement('span');
      value.className = 'readonly';
      value.textContent = settingsValueText(entry.effective, entry.kind);
      control.appendChild(value);
    } else if (entry.kind === 'bool') {
      control.appendChild(settingsSwitch(entry, mark, unmark));
    } else if (entry.kind === 'enum') {
      // The server owns the choices: a key the console does not know about
      // must not inherit another key's list (flow_runs_store once fell back to
      // the log levels).
      const options = Array.isArray(entry.options) ? entry.options : [];
      const labels = entry.key === 'close_action'
        ? { tray: '只关窗口（托盘保留）', hide: '关窗口并移除托盘', quit: '连同进程退出' }
        : {};
      const select = document.createElement('select');
      options.forEach(function (option) {
        const item = document.createElement('option');
        item.value = option;
        item.textContent = labels[option] || option;
        select.appendChild(item);
      });
      let current = entry.value || entry.effective || options[0];
      if (entry.key === 'close_action') {
        current = { '1': 'tray', '2': 'hide', '3': 'quit' }[current] || current;
      }
      select.value = options.indexOf(current) === -1 ? options[0] : current;
      select.onchange = function () { mark(entry.key, select.value); };
      control.appendChild(select);
    } else if (entry.key === 'plugins_dir') {
      control.appendChild(pluginRootsField(entry, mark, unmark));
    } else {
      const input = document.createElement('input');
      input.type = 'text';
      input.value = entry.value === null || entry.value === undefined ? '' : entry.value;
      input.placeholder = String(entry.effective === null ? '' : settingsValueText(entry.effective, entry.kind));
      input.oninput = function () { mark(entry.key, input.value === '' ? null : input.value); };
      control.appendChild(input);
    }
    row.appendChild(control);
    return row;
  }

  function passwordField(entry) {
    const row = document.createElement('div');
    row.className = 'setting';
    row.appendChild(settingsLabel(entry, '改密码后旧登录会话失效；清除密码后非回环监听会退回 127.0.0.1。'));

    const control = document.createElement('div');
    control.className = 'setting-control';
    const first = document.createElement('input');
    first.type = 'password';
    first.placeholder = '新密码';
    const second = document.createElement('input');
    second.type = 'password';
    second.placeholder = '确认密码';
    const pair = document.createElement('div');
    pair.className = 'password-pair';
    pair.appendChild(first);
    pair.appendChild(second);
    const clearLabel = document.createElement('label');
    clearLabel.className = 'check';
    const clear = document.createElement('input');
    clear.type = 'checkbox';
    clearLabel.appendChild(clear);
    clearLabel.appendChild(document.createTextNode('清除密码'));
    control.appendChild(pair);
    control.appendChild(clearLabel);
    row.appendChild(control);

    function refresh() {
      delete changes.auth_passwd;
      passwordMismatch = false;
      if (clear.checked) {
        mark('auth_passwd', null);
        return;
      }
      if (!first.value && !second.value) return;
      if (first.value !== second.value) {
        passwordMismatch = true;
        return;
      }
      mark('auth_passwd', first.value);
    }
    first.oninput = refresh;
    second.oninput = refresh;
    clear.onchange = refresh;
    return row;
  }

  // One page per group, all rendered up front and only shown or hidden: an
  // unsaved edit in another tab survives every switch (#297). The strip keeps
  // the order the payload gave, which is the Group order in config_doc.
  const tabs = document.createElement('div');
  tabs.className = 'sheet-tabs';
  const pages = {};
  const tabButtons = {};

  let save = null;

  function showTab(group) {
    Object.keys(tabButtons).forEach(function (name) {
      tabButtons[name].classList.toggle('active', name === group);
      pages[name].classList.toggle('active', name === group);
    });
    // About and 系统组件 are read-only, so their footer offers no save unless
    // another tab still has an edit the operator needs to commit.
    if (save) {
      const readOnly = group === '关于' || group === '系统组件';
      save.hidden = readOnly && Object.keys(changes).length === 0;
    }
    // A tip pinned to a field on the tab we are leaving would float over this
    // one.
    hideSettingsTip();
  }

  // A dot on every tab that owns a pending edit: the sheet hides whole pages,
  // so without it "保存" could commit something the operator never saw.
  function markTabs() {
    Object.keys(tabButtons).forEach(function (group) {
      const entries = byGroup[group] || [];
      const dirty = entries.some(function (entry) {
        return Object.prototype.hasOwnProperty.call(changes, entry.key);
      });
      tabButtons[group].classList.toggle('changed', dirty);
    });
    if (status && !restarting) {
      const count = Object.keys(changes).length;
      status.textContent = count ? '有 ' + count + ' 项待保存' : '没有待保存的改动';
    }
  }

  // Trusted signing keys are a security setting, not a toolbar action: the
  // list is what an operator audits, and removing a key changes what installs.
  function trustCard() {
    const card = document.createElement('div');
    card.className = 'settings-card trust-card';

    const head = document.createElement('div');
    head.className = 'trust-head';
    const text = document.createElement('div');
    const title = document.createElement('h2');
    title.textContent = '信任公钥';
    const hint = document.createElement('p');
    hint.className = 'muted';
    hint.textContent = '安装包签名校验用；删除后，用该密钥签名的包会被拒绝。';
    text.appendChild(title);
    text.appendChild(hint);
    head.appendChild(text);

    const list = document.createElement('div');
    list.className = 'trust-list';

    const foot = document.createElement('p');
    foot.className = 'trust-foot';

    const refresh = function () {
      list.textContent = '';
      const loading = document.createElement('div');
      loading.className = 'trust-empty';
      loading.textContent = '正在读取公钥…';
      list.appendChild(loading);
      api('/api/v1/trust').then(function (data) {
        const keys = Array.isArray(data.keys) ? data.keys : [];
        list.textContent = '';
        if (!keys.length) {
          const empty = document.createElement('div');
          empty.className = 'trust-empty';
          empty.textContent = '还没有添加公钥；安装本地构建的包前，先把它的签名公钥加进来。';
          list.appendChild(empty);
        }
        keys.forEach(function (keyId) {
          const row = document.createElement('div');
          row.className = 'trust-row';
          const key = document.createElement('code');
          key.className = 'trust-key';
          key.textContent = keyId;
          key.title = keyId;
          row.appendChild(key);
          const remove = button('删除', 'danger', function () {
            removeTrust(keyId, refresh);
          });
          remove.title = '删除这个信任公钥';
          row.appendChild(remove);
          list.appendChild(row);
        });
        foot.textContent = data.directory ? '目录：' + data.directory : '';
        foot.hidden = !data.directory;
      }).catch(function (error) {
        list.textContent = '';
        const failed = document.createElement('div');
        failed.className = 'trust-error';
        failed.textContent = '读取公钥失败：' + error.message;
        list.appendChild(failed);
        foot.hidden = true;
      });
    };

    const add = button('添加公钥', 'ghost', function () { pickTrust(refresh); });
    add.title = '选择一个 .pub 公钥文件';
    head.appendChild(add);

    card.appendChild(head);
    card.appendChild(list);
    card.appendChild(foot);
    refresh();
    return card;
  }

  groups.forEach(function (group) {
    const tab = document.createElement('button');
    tab.type = 'button';
    tab.textContent = group;
    tab.onclick = function () { showTab(group); };
    tabs.appendChild(tab);
    tabButtons[group] = tab;

    const page = document.createElement('div');
    page.className = 'settings-tab';
    const card = document.createElement('div');
    card.className = 'settings-card';
    byGroup[group].forEach(function (entry) {
      card.appendChild(entry.kind === 'password-hash' ? passwordField(entry) : field(entry));
    });
    page.appendChild(card);
    if (group === '安全') page.appendChild(trustCard());
    body.appendChild(page);
    pages[group] = page;
  });
  // The last page is about the host itself: version, source and the places to
  // read or report. It is not a settings group, so it is registered by hand and
  // never carries a pending-edit dot.
  const aboutGroup = '关于';
  const aboutTab = document.createElement('button');
  aboutTab.type = 'button';
  aboutTab.textContent = aboutGroup;
  aboutTab.onclick = function () { showTab(aboutGroup); };
  tabs.appendChild(aboutTab);
  tabButtons[aboutGroup] = aboutTab;

  const aboutPage = document.createElement('div');
  aboutPage.className = 'settings-tab';
  const about = document.createElement('div');
  about.className = 'settings-card about-card';

  const aboutHead = document.createElement('div');
  aboutHead.className = 'about-head';
  const aboutIcon = document.createElement('img');
  aboutIcon.src = '/assets/favicon.svg';
  aboutIcon.alt = '';
  aboutIcon.width = 52;
  aboutIcon.height = 52;
  const aboutText = document.createElement('div');
  const aboutTitle = document.createElement('h2');
  aboutTitle.textContent = 'svcd';
  const aboutSub = document.createElement('p');
  aboutSub.className = 'muted';
  aboutSub.textContent = '本机插件守护进程';
  const aboutVersion = document.createElement('span');
  aboutVersion.className = 'about-version';
  aboutVersion.textContent = '版本读取中…';
  aboutText.appendChild(aboutTitle);
  aboutText.appendChild(aboutSub);
  aboutText.appendChild(aboutVersion);
  aboutHead.appendChild(aboutIcon);
  aboutHead.appendChild(aboutText);
  about.appendChild(aboutHead);

  // The build's optional features, straight from /api/v1/version. The settings
  // tabs already follow them; this line answers "what can this binary do?".
  const aboutFeatures = document.createElement('p');
  aboutFeatures.className = 'about-features';
  aboutFeatures.hidden = true;
  about.appendChild(aboutFeatures);

  const aboutDesc = document.createElement('p');
  aboutDesc.className = 'about-desc';
  aboutDesc.textContent = '在一台机器上安装、启停、配置和导出插件；插件页面、日志与配置都由它托管。';
  about.appendChild(aboutDesc);

  const aboutLinks = document.createElement('div');
  aboutLinks.className = 'about-links';
  [
    ['开源项目', 'https://github.com/webxxxxx/plugin-manager'],
    ['插件仓库', 'https://github.com/webxxxxx/plugins'],
    ['使用文档', 'https://github.com/webxxxxx/plugin-manager/blob/main/README.md'],
    ['问题反馈', 'https://github.com/webxxxxx/plugin-manager/issues'],
    ['版本发布', 'https://github.com/webxxxxx/plugin-manager/releases'],
    ['许可证', 'https://github.com/webxxxxx/plugin-manager/blob/main/LICENSE']
  ].forEach(function (item) {
    const link = document.createElement('a');
    link.className = 'about-link';
    link.href = item[1];
    link.target = '_blank';
    link.rel = 'noopener';
    link.appendChild(document.createTextNode(item[0]));
    const arrow = document.createElement('span');
    arrow.className = 'about-arrow';
    arrow.setAttribute('aria-hidden', 'true');
    arrow.textContent = '↗';
    link.appendChild(arrow);
    aboutLinks.appendChild(link);
  });
  about.appendChild(aboutLinks);

  const aboutFoot = document.createElement('p');
  aboutFoot.className = 'about-foot';
  aboutFoot.textContent = 'Apache-2.0 许可；版本与提交信息可在「版本发布」查看。';
  about.appendChild(aboutFoot);

  aboutPage.appendChild(about);
  body.appendChild(aboutPage);
  pages[aboutGroup] = aboutPage;

  // 宿主托管的 core 包（ADR-0050）：单独一页，不混在「关于」的末尾。它讲的是
  // 本机的安全边界（哪些宿主托管的包在跑、版本是多少），所以跟在「安全」
  // 后面；「关于」仍然收尾。没有「安全」分组时退回分组末尾（关于之前）。
  const systemsGroup = '系统组件';
  const systemsTab = document.createElement('button');
  systemsTab.type = 'button';
  systemsTab.textContent = systemsGroup;
  systemsTab.onclick = function () { showTab(systemsGroup); };
  const securityAt = groups.indexOf('安全');
  const afterSecurity = securityAt >= 0 ? (groups[securityAt + 1] || null) : null;
  const tabAnchor = afterSecurity ? tabButtons[afterSecurity] : aboutTab;
  tabs.insertBefore(systemsTab, tabAnchor);
  tabButtons[systemsGroup] = systemsTab;
  const systemsPage = document.createElement('div');
  systemsPage.className = 'settings-tab';
  systemsPage.appendChild(systemComponentsPage());
  body.insertBefore(systemsPage, afterSecurity ? pages[afterSecurity] : aboutPage);
  pages[systemsGroup] = systemsPage;

  boundedFetch('/api/v1/version', { credentials: 'same-origin', headers: authHeaders() })
    .then(function (response) { return response.ok ? response.json() : null; })
    .then(function (value) {
      aboutVersion.textContent = value && value.version ? 'v' + value.version : '版本未知';
      const features = value && Array.isArray(value.features) ? value.features : [];
      aboutFeatures.textContent = '构建特性：' + (features.length ? features.join('、') : 'none');
      aboutFeatures.hidden = false;
    })
    .catch(function () { aboutVersion.textContent = '版本未知'; });

  const actions = document.createElement('div');
  actions.className = 'sheet-foot';
  status = document.createElement('span');
  status.className = 'sheet-status';
  status.textContent = '没有待保存的改动';
  actions.appendChild(status);
  let restartTimer = null;
  let elapsed = 0;
  function stopPolling() {
    if (restartTimer) { clearInterval(restartTimer); restartTimer = null; }
  }
  let closeNotified = false;
  function closeModal() {
    stopPolling();
    hideSettingsTip();
    modal.remove();
    if (closeNotified) return;
    closeNotified = true;
    if (typeof onClose === 'function') onClose();
  }
  function waitForRestart() {
    restarting = true;
    status.textContent = '正在重启…';
    stopPolling();
    restartTimer = setInterval(function () {
      elapsed += 500;
      boundedFetch('/api/v1/version', { credentials: 'same-origin', headers: authHeaders() })
        .then(function (response) {
          if (response.status === 401) {
            // The restart applied a new password: this session is gone. Stop
            // polling instead of hammering the endpoint with 401s.
            closeModal();
            sessionExpired();
            return;
          }
          if (response.ok) {
            stopPolling();
            location.reload();
          }
        })
        .catch(function () {});
      if (elapsed > 30000) {
        stopPolling();
        status.textContent = '30 秒未重启，请检查日志';
      }
    }, 500);
  }
  save = button('保存', '', function () {
    if (passwordMismatch) {
      toast('两次输入的密码不一致', 'err');
      return;
    }
    const values = {};
    Object.keys(changes).forEach(function (key) { values[key] = changes[key]; });
    if (Object.keys(values).length === 0) {
      toast('没有改动');
      return;
    }
    save.disabled = true;
    boundedFetch('/api/v1/settings', {
      method: 'PUT',
      credentials: 'same-origin',
      headers: authHeaders({ 'Content-Type': 'application/json' }),
      body: JSON.stringify({ values: values })
    }).then(async function (response) {
      if (!response.ok) throw new Error(await errorText(response));
      return response.json();
    }).then(function (result) {
      save.disabled = false;
      if (result.restarting) {
        waitForRestart();
      } else {
        toast(result.hint || '已保存，重启 daemon 后生效', 'ok');
        closeModal();
      }
    }).catch(function (error) {
      save.disabled = false;
      toast('保存失败：' + error.message, 'err');
    });
  });
  const close = button('关闭', 'ghost', closeModal);
  modal.onclick = function (event) { if (event.target === modal) close(); };
  actions.appendChild(close);
  actions.appendChild(save);
  panel.appendChild(head);
  panel.appendChild(tabs);
  panel.appendChild(body);
  panel.appendChild(actions);
  modal.appendChild(panel);
  document.body.appendChild(modal);
  // Choose the first tab only now that the footer exists: showTab hides 保存
  // on read-only pages, and before this point there is no button to hide (#643).
  if (initialGroup && pages[initialGroup]) showTab(initialGroup);
  else if (groups.length) showTab(groups[0]);
}

function openUpgrade() {
  if (BUSY) return;
  closeMore();
  lock(true);
  api('/api/v1/upgrade/check', { timeout: API_LONG_TIMEOUT_MS }).then(function (data) {
    lock(false);
    showUpgradeModal(data);
  }).catch(function (error) {
    lock(false);
    toast('检查更新失败：' + error.message, 'err');
  });
}

function showUpgradeModal(data) {
  let timer = null;
  const dialog = openDialog({
    width: '460px',
    maxWidth: '90vw',
    title: '检查更新',
    onClose: function () {
      if (timer) { clearInterval(timer); timer = null; }
    }
  });
  const status = document.createElement('p');
  status.className = 'dialog-hint';
  if (!data.store) {
    status.textContent = '没有安装 store 系统组件，无法在线检查更新。先到「设置 → 系统组件」安装 store，或用 `svcd upgrade --file <归档>` 离线升级。';
  } else {
    status.textContent = '当前 svcd ' + data.current + ' → 最新 ' + (data.latest || '未知') +
      (data.newer ? '（有新版本）' : (data.latest === data.current ? '（已是最新）' : '（当前比线上新，可降级）'));
  }
  dialog.body.appendChild(status);
  if (data.store) {
    // The notes row loads only when expanded, exactly like the detail page's
    // section; the dialog itself stays a version comparison.
    const changelog = document.createElement('div');
    changelog.className = 'upgrade-changelog';
    dialog.body.appendChild(changelog);
    attachCoreChangelog(changelog);
  }
  if (data.store && data.newer) {
    const apply = button('升级并重启', '', function () {
      apply.disabled = true;
      status.textContent = '正在下载并校验升级包…';
      boundedFetch('/api/v1/upgrade/apply', {
        method: 'POST',
        credentials: 'same-origin',
        headers: authHeaders(),
        // 下载并校验新包可能比一次管理调用久；15 秒会把正常的升级判成失败。
        timeout: API_LONG_TIMEOUT_MS
      }).then(async function (response) {
        if (response.status === 401) {
          dialog.close();
          sessionExpired();
          return null;
        }
        if (!response.ok) throw new Error(await errorText(response));
        return response.json();
      }).then(function (result) {
        if (!result) return;
        if (!result.restarting) {
          status.textContent = result.hint || '已升级，重启 daemon 后生效';
          return;
        }
        status.textContent = '正在重启…新版本 ' + result.version;
        const started = Date.now();
        timer = setInterval(function () {
          boundedFetch('/api/v1/version', { credentials: 'same-origin', headers: authHeaders() })
            .then(function (response) {
              if (response.status === 401) {
                // An upgrade restart can drop the session just like a
                // settings restart; stop instead of answering 401 every 500ms.
                dialog.close();
                sessionExpired();
                return null;
              }
              return response.ok ? response.json() : null;
            })
            .then(function (value) {
              if (value && value.version === result.version) {
                clearInterval(timer);
                timer = null;
                location.reload();
              }
            })
            .catch(function () {});
          if (Date.now() - started > 120000) {
            clearInterval(timer);
            timer = null;
            status.textContent = '升级后 2 分钟内没有回来；检查 `svcd status` 与日志。';
          }
        }, 500);
      }).catch(function (error) {
        apply.disabled = false;
        status.textContent = '升级失败：' + error.message;
      });
    });
    dialog.actions.appendChild(apply);
  }
  dialog.actions.appendChild(button('关闭', 'ghost', function () { dialog.close(); }));
}

