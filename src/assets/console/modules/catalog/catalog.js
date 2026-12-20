function versionParts(value) {
  const text = String(value || '').replace(/^v/, '');
  const dash = text.indexOf('-');
  const core = dash >= 0 ? text.slice(0, dash) : text;
  const pre = dash >= 0 ? text.slice(dash + 1) : '';
  return { nums: core.split('.').map(function (part) { return parseInt(part, 10) || 0; }), pre: pre };
}

function compareVersions(left, right) {
  const a = versionParts(left);
  const b = versionParts(right);
  for (let index = 0; index < 3; index += 1) {
    if (a.nums[index] !== b.nums[index]) return a.nums[index] > b.nums[index] ? 1 : -1;
  }
  if (a.pre && !b.pre) return -1;
  if (!a.pre && b.pre) return 1;
  if (a.pre === b.pre) return 0;
  return a.pre > b.pre ? 1 : -1;
}

function pickVariant(row, device) {
  const variants = row.variants || [];
  if (!variants.length) return null;
  if (device) {
    const exact = variants.find(function (variant) { return variant.device === device; });
    if (exact) return exact;
  }
  const generic = variants.find(function (variant) { return !variant.device; });
  return generic || variants[0];
}

/// The install body's facts for one catalog row, projected once. The store's
/// row shape (a `variants[]` per id/version/platform, or the flat row the #617
/// draft sketched) must not leak into every caller.
function installFacts(row, variant) {
  const id = variant.id || row.id;
  const version = variant.version || row.version;
  return {
    id: id,
    name: variant.name || row.name || id,
    version: version,
    platform: variant.platform || row.platform || '',
    device: variant.device || '',
    size: Number(variant.size_bytes || variant.size || 0)
  };
}

/// One entry per install id: the newest catalog row this host can install.
///
/// A row groups the variants that share an id, a version and a platform, so the
/// row is the install slot; `pickVariant` picks the device build or the
/// portable one. The entry keeps the row, that variant and the install facts.
function catalogIndex(rows) {
  const index = {};
  (rows || []).forEach(function (row) {
    const variant = pickVariant(row, HOST.device || '') || row;
    const facts = installFacts(row, variant);
    if (!facts.id || !facts.version) return;
    const current = index[facts.id];
    if (current && compareVersions(facts.version, current.facts.version) <= 0) return;
    index[facts.id] = { row: row, variant: variant, facts: facts };
  });
  return index;
}

function computeUpdates(plugins) {
  const index = catalogIndex(CATALOG && CATALOG.items);
  const updates = {};
  plugins.forEach(function (plugin) {
    const entry = index[plugin.id];
    if (!entry) return;
    const device = (plugin.devices && plugin.devices[0]) || '';
    const variant = pickVariant(entry.row, device);
    if (!variant) return;
    const latest = variant.version || entry.row.version;
    if (compareVersions(latest, plugin.version) > 0) {
      updates[plugin.id] = { row: entry.row, variant: variant };
    }
  });
  return updates;
}

function availableRows(plugins) {
  if (!CATALOG) return [];
  const installed = {};
  plugins.forEach(function (plugin) { installed[plugin.id] = true; });
  const needle = QUERY.trim().toLowerCase();
  const rows = [];
  (CATALOG.items || []).forEach(function (row) {
    const variants = row.variants || [];
    if (variants.some(function (variant) { return installed[variant.id]; })) return;
    const variant = pickVariant(row, HOST.device || '');
    if (!variant) return;
    const hay = (row.name + ' ' + (variant.id || '') + ' ' + (variant.display_name || '') + ' ' + (variant.summary || '')).toLowerCase();
    if (needle && hay.indexOf(needle) < 0) return;
    rows.push({ row: row, variant: variant });
  });
  return rows;
}

function markNode(id, name, iconUrl, entry) {
  const mark = document.createElement('div');
  mark.className = 'plugin-mark';
  mark.textContent = (name || id || '?').trim().slice(0, 1).toUpperCase();
  let hash = 0;
  for (const unit of String(id)) hash = (hash * 31 + unit.codePointAt(0)) % 997;
  const color = MARK_COLORS[hash % MARK_COLORS.length];
  mark.style.setProperty('--mark-bg', color[0]);
  mark.style.setProperty('--mark-ink', color[1]);
  // Same source order as the store list (#433): the catalog's own icon, then
  // the UI/headless default. The tinted letter only stands in when the image
  // itself fails.
  const image = document.createElement('img');
  image.className = 'plugin-mark plugin-icon';
  image.src = iconUrl || defaultPluginIcon(entry);
  image.alt = '';
  image.loading = 'lazy';
  image.referrerPolicy = 'no-referrer';
  image.onerror = function () { image.replaceWith(mark); };
  return image;
}

function renderAvailable(plugins) {
  const rowsElement = $('rows');
  rowsElement.innerHTML = '';
  const rows = availableRows(plugins);
  $('count').textContent = String(rows.length);
  $('count').hidden = false;
  $('summary').textContent = CATALOG ? ('在线目录' + (CATALOG.source ? ' · ' + CATALOG.source : '')) : '';
  if (!CATALOG) {
    $('tablewrap').classList.add('hidden');
    $('empty').classList.remove('hidden');
    $('emptyTitle').textContent = CATALOG_LOADING ? '正在加载目录…' : '目录不可用';
    $('emptyHint').textContent = CATALOG_ERROR || (CATALOG_LOADING ? '正在从插件商店读取目录。' : '点「可安装」重试。');
    if (!CATALOG_LOADING && !CATALOG_ERROR) refreshCatalog();
    return;
  }
  if (rows.length === 0) {
    $('tablewrap').classList.add('hidden');
    $('empty').classList.remove('hidden');
    $('emptyTitle').textContent = QUERY.trim() ? '没有匹配的插件' : '没有可安装的插件';
    $('emptyHint').textContent = QUERY.trim() ? '换个关键词试试。' : '目录里的插件都已安装，或当前平台没有可用的包。';
    return;
  }
  $('tablewrap').classList.remove('hidden');
  $('empty').classList.add('hidden');
  rows.forEach(function (item) {
    const row = item.row;
    const variant = item.variant;
    const display = variant.display_name || row.name;
    const id = variant.id || row.name;
    const tr = document.createElement('tr');

    const name = document.createElement('td');
    const cell = document.createElement('div');
    cell.className = 'plugin-cell';
    // The icon and the name are the row's primary target in the catalog: both
    // open the detail dialog, the same one 详情 and the version number do
    // (#447). The installed list keeps them pointing at the plugin's own entry.
    const tile = document.createElement('button');
    tile.type = 'button';
    tile.className = 'plugin-mark-button';
    tile.title = '查看 ' + display + ' 的详情';
    tile.setAttribute('aria-label', '查看 ' + display + ' 的详情');
    tile.setAttribute('aria-haspopup', 'dialog');
    tile.onclick = function () { openCatalogDetail(row, variant); };
    tile.appendChild(markNode(id, display, variant.icon_url, variant));
    cell.appendChild(tile);
    const main = document.createElement('div');
    main.className = 'plugin-main';
    const strong = document.createElement('button');
    strong.type = 'button';
    strong.className = 'plugin-name plugin-name-link';
    strong.title = '查看 ' + display + ' 的详情';
    strong.setAttribute('aria-label', '查看 ' + display + ' 的详情');
    strong.setAttribute('aria-haspopup', 'dialog');
    strong.onclick = function () { openCatalogDetail(row, variant); };
    strong.textContent = display;
    main.appendChild(strong);
    // The catalog row already names the plugin; its internal id under the name
    // was noise, so only the summary stays (#441).
    if (variant.summary) {
      const description = document.createElement('div');
      description.className = 'catalog-desc';
      description.textContent = variant.summary;
      description.title = variant.summary;
      main.appendChild(description);
    }
    cell.appendChild(main);
    name.appendChild(cell);
    tr.appendChild(name);

    const version = document.createElement('td');
    version.className = 'version';
    if (row.version) {
      version.appendChild(versionButton(row.version, function () { openCatalogDetail(row, variant); },
        '查看 ' + display + ' 的详情'));
    }
    tr.appendChild(version);

    const size = document.createElement('td');
    size.className = 'catalog-meta';
    size.textContent = variant.size || '';
    tr.appendChild(size);

    const platform = document.createElement('td');
    platform.className = 'catalog-meta';
    platform.textContent = (row.platform || '') + (variant.device ? ' · ' + variant.device : '');
    tr.appendChild(platform);

    const actions = document.createElement('td');
    const wrap = document.createElement('div');
    wrap.className = 'catalog-actions';
    wrap.appendChild(button('安装', '', function () { requestCatalogInstall(row, variant); }));
    wrap.appendChild(button('详情', 'ghost', function () { openCatalogDetail(row, variant); }));
    actions.appendChild(wrap);
    tr.appendChild(actions);
    rowsElement.appendChild(tr);
  });
}

/// One capability call through the host's registry seam (#645).
///
/// The store is a host-managed core package: there is no UI token to mint and
/// no plugin to start. A missing core is a deployment state, not an error
/// path of its own: `api` throws the host's readable message and the catalog
/// renders it; the settings page installs/upgrades the component.
async function storeCall(name, args, timeoutMs) {
  return api('/api/v1/call', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name: name, arguments: args || {} }),
    timeout: timeoutMs || STORE_CALL_TIMEOUT_MS
  });
}

/// Every page of one store search. The store pages by count, and the console
/// caps a directory at ten pages, so a caller gets the first page's metadata
/// plus the concatenated items and keeps whatever fields it needs.
async function storeSearch(kind, fresh) {
  const args = {
    kind: kind,
    page: 1,
    scope: 'device',
    platform: HOST.platform || undefined,
    device: HOST.device || undefined,
    // `cache: false` makes the store sync the remote catalog before it
    // answers (#59), so an explicit refresh ends with the newest listing. Only
    // the first page carries it: the rest read the cache the sync just wrote.
    cache: fresh ? false : undefined
  };
  const first = await storeCall('store.search', args);
  let items = (first && first.items) || [];
  const pages = Math.min(Number((first && first.pages) || 1), 10);
  for (let page = 2; page <= pages; page += 1) {
    const next = await storeCall('store.search', Object.assign({}, args, { page: page }));
    items = items.concat((next && next.items) || []);
  }
  return Object.assign({}, first || {}, { items: items });
}

async function refreshCatalog() {
  if (!STORE || CATALOG_LOADING) return;
  CATALOG_LOADING = true;
  CATALOG_ERROR = null;
  render();
  try {
    CATALOG = await storeSearch('plugin', true);
  } catch (error) {
    CATALOG = null;
    CATALOG_ERROR = error.message;
  } finally {
    CATALOG_LOADING = false;
    render();
  }
}

const INSTALL_PHASE_TEXT = {
  queued: '排队中',
  downloading: '下载中',
  installing: '安装中',
  done: '已安装',
  failed: '安装失败',
  cancelled: '已取消'
};

function installJobPercent(job) {
  if (job.phase === 'installing') return 100;
  const total = Number(job.total);
  if (!(total > 0)) return null;
  const percent = Math.round((Number(job.downloaded) || 0) * 100 / total);
  return Math.max(0, Math.min(100, percent));
}

function hideJob() {
  INSTALL_CANCELLING = false;
  const panel = $('installJob');
  if (panel) panel.hidden = true;
}

function showJob(job) {
  const panel = $('installJob');
  if (!panel) return;
  const phase = job.phase || 'queued';
  panel.hidden = false;
  panel.classList.toggle('installing', phase === 'installing');
  const name = [job.name || job.plugin || '', job.version || ''].filter(Boolean).join(' ');
  $('installJobName').textContent = name || '安装任务';
  $('installJobPhase').textContent = INSTALL_PHASE_TEXT[phase] || '安装中';
  const percent = installJobPercent(job);
  const indeterminate = percent === null || phase === 'queued' || phase === 'installing';
  panel.classList.toggle('indeterminate', indeterminate);
  const track = $('installJobTrack');
  const fill = $('installJobFill');
  if (indeterminate) {
    fill.style.width = '';
    track.removeAttribute('aria-valuenow');
    track.setAttribute('aria-valuetext', INSTALL_PHASE_TEXT[phase] || '安装中');
  } else {
    fill.style.width = percent + '%';
    track.setAttribute('aria-valuenow', String(percent));
    track.removeAttribute('aria-valuetext');
  }
  const size = [];
  if (!indeterminate) size.push(percent + '%');
  if (phase === 'installing') size.push('下载完成');
  else if (Number(job.total) > 0) {
    size.push(settingsBytesText(job.downloaded || 0) + ' / ' + settingsBytesText(job.total));
  } else if (Number(job.downloaded) > 0) {
    size.push(settingsBytesText(job.downloaded));
  }
  $('installJobSize').textContent = size.join(' · ');
  const cancel = $('installJobCancel');
  cancel.disabled = INSTALL_CANCELLING || phase === 'installing';
  cancel.textContent = INSTALL_CANCELLING ? '正在取消…' : '取消';
  cancel.title = phase === 'installing'
    ? '安装已经交给宿主，无法取消'
    : INSTALL_CANCELLING
      ? '正在取消，等待宿主清理下载缓存'
      : '取消安装并清理已下载的文件';
  panel.title = name ? name + ' · ' + (INSTALL_PHASE_TEXT[phase] || '安装中') : '';
}

// DELETE only stops the transaction before the host hands the file to
// plugin.install. The host clears its temp package and tells the store to drop
// its transfer, so a cancelled job leaves no downloaded bytes behind.
function cancelInstallJob() {
  if (!INSTALL_JOB || INSTALL_CANCELLING || INSTALL_JOB.phase === 'installing') return;
  const id = INSTALL_JOB.job;
  if (!id) return;
  INSTALL_CANCELLING = true;
  showJob(INSTALL_JOB);
  boundedFetch('/api/v1/installs/' + encodeURIComponent(id), {
    method: 'DELETE',
    credentials: 'same-origin',
    headers: authHeaders()
  }).then(async function (response) {
    if (response.status === 401) {
      INSTALL_JOB = null;
      hideJob();
      sessionExpired();
      return null;
    }
    if (response.status === 404) {
      INSTALL_JOB = null;
      hideJob();
      toast('安装任务已结束', 'info');
      load();
      return null;
    }
    if (!response.ok) throw new Error(await errorText(response));
    return response.json();
  }).then(function (result) {
    if (!result) return;
    if (result.job) {
      INSTALL_JOB = result.job;
      showJob(result.job);
    }
  }).catch(function (error) {
    INSTALL_CANCELLING = false;
    if (!INSTALL_JOB) return;
    showJob(INSTALL_JOB);
    toast('取消失败：' + error.message, 'err');
  });
}

// A page reload does not stop the daemon's job; pick the active one back up.
function resumeInstallJob() {
  if (INSTALL_JOB) return;
  api('/api/v1/installs').then(function (data) {
    const active = (data.jobs || []).find(function (job) {
      return job.phase !== 'done' && job.phase !== 'failed' && job.phase !== 'cancelled';
    });
    if (!active) return;
    INSTALL_CANCELLING = false;
    INSTALL_JOB = active;
    showJob(active);
    render();
    pollInstallJob(active.job, installJobHandlers());
  }).catch(function () {});
}

/// The plugin page's half of an install job: the progress panel and the list
/// refresh on a terminal phase. The shared driver owns the wire protocol only.
function installJobHandlers(extra) {
  return Object.assign({
    update: function (job) {
      INSTALL_JOB = job;
      showJob(job);
    },
    done: function (job) {
      INSTALL_JOB = null;
      hideJob();
      toast('已安装 ' + job.name + ' ' + job.version, 'ok');
      load().then(function () {
        if (STORE) {
          CATALOG = null;
          refreshCatalog();
        }
      });
    },
    failed: function (job) {
      const cancelled = job.phase === 'cancelled';
      const name = [job.name || '', job.version || ''].filter(Boolean).join(' ');
      INSTALL_JOB = null;
      hideJob();
      toast(cancelled ? '已取消 ' + name : '安装失败：' + (job.error || job.message || ''), cancelled ? 'info' : 'err');
      load();
    },
    error: function (error, phase) {
      // The login card is the failure signal on a dead session; the state must
      // still be released so the button comes back after the next login.
      INSTALL_JOB = null;
      hideJob();
      if (phase === 'login') return;
      toast((phase === 'poll' ? '安装状态读取失败：' : '安装失败：') + error.message, 'err');
    }
  }, extra || {});
}

/// Start one catalog install and follow the host job to a terminal phase.
///
/// The caller owns the body and the visible state; this owns the standard POST
/// envelope, the 507 refusal hook, the poll cadence and the 401/404
/// projections. Handlers: `started(job)`, `update(job)`, `done(job)`,
/// `failed(job)`, `error(error, phase)` (`'start'`, `'poll'` or `'login'` —
/// all required), and an optional `refused(refusal)` for the space precheck.
function followInstallJob(body, handlers) {
  boundedFetch('/api/v1/installs', {
    method: 'POST',
    credentials: 'same-origin',
    headers: authHeaders({ 'Content-Type': 'application/json' }),
    body: JSON.stringify(body)
  }, async function (response) {
    if (response.status === 401) {
      sessionExpired();
      return { login: true };
    }
    if (!response.ok) return { refusal: await refusalOf(response) };
    return { created: await response.json() };
  }).then(function (result) {
    if (!result) return;
    if (result.login) {
      handlers.error(new Error('需要登录'), 'login');
      return;
    }
    if (result.refusal) {
      if (result.refusal.status === 507 && handlers.refused) {
        handlers.refused(result.refusal);
        return;
      }
      throw new Error(result.refusal.message);
    }
    if (!result.created || !result.created.job || !result.created.job.job) {
      throw new Error('安装任务没有返回编号');
    }
    if (handlers.started) handlers.started(result.created.job);
    pollInstallJob(result.created.job.job, handlers);
  }).catch(function (error) {
    handlers.error(error, 'start');
  });
}

function pollInstallJob(id, handlers) {
  boundedFetch('/api/v1/installs/' + encodeURIComponent(id), {
    credentials: 'same-origin',
    headers: authHeaders()
  }, async function (response) {
    if (response.status === 401) {
      sessionExpired();
      return { login: true };
    }
    if (response.status === 404) throw new Error('安装任务丢失');
    if (!response.ok) throw new Error(await errorText(response));
    return { job: await response.json() };
  }).then(function (result) {
    if (!result) return;
    if (result.login) {
      handlers.error(new Error('需要登录'), 'login');
      return;
    }
    const job = result.job;
    if (handlers.update) handlers.update(job);
    if (job.phase === 'done') return handlers.done(job);
    if (job.phase === 'failed' || job.phase === 'cancelled') return handlers.failed(job);
    setTimeout(function () { pollInstallJob(id, handlers); }, 500);
  }).catch(function (error) {
    handlers.error(error, 'poll');
  });
}

// 商店安装与「上传安装」共用「手动选择安装位置」（#661）：开关打开、根不止一个、
// 而且这个 id 还没装过时，先问装到哪个根；升级不问——已装插件的根记在
// `plugin-locations.json` 里，宿主会拒掉换根的请求（`install_root` 的冲突分支）。
//
// The question is asked before the job starts: the host's install job takes the
// root in the request body (`root`), and the automatic pick stays the default
// when the switch is off or there is only one root.
function requestCatalogInstall(row, variant) {
  if (!STORE) return;
  const facts = installFacts(row, variant);
  if (!facts.size) {
    toast('目录缺少包大小，无法安装', 'err');
    return;
  }
  const installed = (LAST_PLUGINS || []).some(function (plugin) {
    return plugin.id === facts.id;
  });
  if (installed) {
    installCatalog(row, variant);
    return;
  }
  api('/api/v1/disk').then(function (disk) {
    const roots = (disk && disk.roots) || [];
    if (!disk || !disk.manualInstallRoot || roots.length < 2) {
      installCatalog(row, variant);
      return;
    }
    chooseInstallRoot(roots, {
      name: facts.id + ' ' + facts.version,
      size: facts.size
    }, function (root) {
      installCatalog(row, variant, root);
    });
  }).catch(function (error) {
    toast('读取插件根失败：' + error.message, 'err');
  });
}

function installCatalog(row, variant, root) {
  if (!STORE) return;
  if (INSTALL_JOB) {
    toast('已有安装任务在运行', 'err');
    return;
  }
  const facts = installFacts(row, variant);
  if (!facts.size) {
    toast('目录缺少包大小，无法安装', 'err');
    return;
  }
  const body = {
    source: 'catalog',
    store: STORE.id,
    id: facts.id,
    name: facts.name,
    version: facts.version,
    platform: facts.platform,
    size: facts.size
  };
  // The root the operator picked for a fresh install; absent means "let the
  // host pick". The uninstall-and-retry offer has to reuse it, or the retry
  // would land on whatever root the host picks instead of the chosen one.
  if (root) body.root = root;
  if (facts.device) body.device = facts.device;
  followInstallJob(body, installJobHandlers({
    refused: function (refusal) {
      askToUninstallCatalog(refusal, function () { installCatalog(row, variant, root); });
    },
    started: function (job) {
      INSTALL_CANCELLING = false;
      INSTALL_JOB = job;
      showJob(job);
      render();
      toast('开始安装 ' + (variant.display_name || facts.id) + ' ' + facts.version, 'info');
    }
  }));
}

function askToUninstallCatalog(refusal, retry) {
  const plan = spaceRecovery(refusal.data);
  let text = '这个包装不下：需要 ' + settingsBytesText(plan.need) + '。';
  if (plan.installed > 0) {
    text += '已安装的 ' + plan.id + ' 占 ' + settingsBytesText(plan.installed) +
      (plan.canUninstall ? '，卸载后可回收。' : '；即使卸载也不够，需要先腾出空间。');
  } else {
    text += '请先腾出空间。';
  }
  const dialog = openDialog({
    width: '520px',
    title: '空间不足',
    hint: text,
    actions: [button('取消', 'ghost', function () { dialog.close(); })]
  });
  if (plan.canUninstall) {
    dialog.actions.appendChild(button('卸载旧版并安装', '', function () {
      dialog.close();
      boundedFetch('/api/v1/plugins/' + encodeURIComponent(plan.id), {
        method: 'DELETE',
        credentials: 'same-origin',
        headers: authHeaders()
      }).then(async function (response) {
        if (!response.ok) throw new Error(await errorText(response));
        retry();
      }).catch(function (error) {
        toast('卸载失败：' + error.message, 'err');
      });
    }));
  }
}

// The markdown comes from a vendor page: every string reaches the DOM through
// textContent, raw HTML stays text, and links/images only survive as http(s).
const CATALOG_MAX_LINES = 4000;
const CATALOG_TABLE_SEPARATOR = /^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)+\|?\s*$/;

function catalogSafeHref(raw, baseUrl) {
  if (!raw || typeof raw !== 'string') return null;
  let url;
  try {
    url = new URL(raw, baseUrl || undefined);
  } catch (_) {
    return null;
  }
  if (url.protocol !== 'https:' && url.protocol !== 'http:') return null;
  return url.href;
}

function catalogIssuesUrl() {
  for (let index = 0; index < arguments.length; index += 1) {
    const href = catalogSafeHref(arguments[index]);
    if (!href) continue;
    let url;
    try {
      url = new URL(href);
    } catch (_) {
      continue;
    }
    if (url.hostname !== 'github.com' && url.hostname !== 'www.github.com') continue;
    const parts = url.pathname.split('/').filter(Boolean);
    if (parts.length < 2) continue;
    return 'https://github.com/' + parts[0] + '/' + parts[1] + '/issues';
  }
  return null;
}

function catalogSafeImageSrc(raw, baseUrl) {
  const href = catalogSafeHref(raw, baseUrl);
  if (!href) return null;
  return href.indexOf('https://') === 0 ? href : null;
}

function catalogSplitTableRow(line) {
  const text = line.trim().replace(/^\|/, '').replace(/\|$/, '');
  const cells = [];
  let cell = '';
  for (let index = 0; index < text.length; index += 1) {
    const character = text[index];
    if (character === '\\' && text[index + 1] === '|') {
      cell += '|';
      index += 1;
      continue;
    }
    if (character === '|') {
      cells.push(cell.trim());
      cell = '';
      continue;
    }
    cell += character;
  }
  cells.push(cell.trim());
  return cells;
}

function catalogParseMarkdown(text) {
  const lines = String(text == null ? '' : text).replace(/\r\n?/g, '\n').split('\n');
  const truncated = lines.length > CATALOG_MAX_LINES;
  const visible = truncated ? lines.slice(0, CATALOG_MAX_LINES) : lines;
  const blocks = [];
  let index = 0;

  while (index < visible.length) {
    const line = visible[index];

    const fence = line.match(/^\s*(```|~~~)\s*([A-Za-z0-9_+-]*)\s*$/);
    if (fence) {
      const marker = fence[1];
      const body = [];
      index += 1;
      while (index < visible.length && !visible[index].trim().startsWith(marker)) {
        body.push(visible[index]);
        index += 1;
      }
      if (index < visible.length) index += 1;
      blocks.push({ type: 'code', text: body.join('\n') });
      continue;
    }

    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      blocks.push({ type: 'heading', level: heading[1].length, text: heading[2].trim() });
      index += 1;
      continue;
    }

    if (/^\s*([-*_])\1{2,}\s*$/.test(line)) {
      blocks.push({ type: 'rule' });
      index += 1;
      continue;
    }

    if (/^\s*>\s?/.test(line)) {
      const quote = [];
      while (index < visible.length && /^\s*>\s?/.test(visible[index])) {
        quote.push(visible[index].replace(/^\s*>\s?/, ''));
        index += 1;
      }
      blocks.push({ type: 'quote', text: quote.join(' ') });
      continue;
    }

    const item = line.match(/^\s*([-*+]|\d+[.)])\s+(.*)$/);
    if (item) {
      const ordered = /\d/.test(item[1]);
      const items = [];
      while (index < visible.length) {
        const next = visible[index].match(/^\s*([-*+]|\d+[.)])\s+(.*)$/);
        if (!next) break;
        items.push(next[2].trim());
        index += 1;
      }
      blocks.push({ type: 'list', ordered: ordered, items: items });
      continue;
    }

    if (/^\s*\|/.test(line) && index + 1 < visible.length &&
        CATALOG_TABLE_SEPARATOR.test(visible[index + 1])) {
      const header = catalogSplitTableRow(line);
      index += 2;
      const rows = [];
      while (index < visible.length && /^\s*\|/.test(visible[index])) {
        rows.push(catalogSplitTableRow(visible[index]));
        index += 1;
      }
      blocks.push({ type: 'table', header: header, rows: rows });
      continue;
    }

    if (!line.trim()) {
      index += 1;
      continue;
    }

    const paragraph = [];
    while (index < visible.length) {
      const current = visible[index];
      if (!current.trim()) break;
      if (/^\s*(```|~~~)/.test(current)) break;
      if (/^#{1,6}\s+/.test(current)) break;
      if (/^\s*>\s?/.test(current)) break;
      if (/^\s*([-*+]|\d+[.)])\s+/.test(current)) break;
      if (/^\s*([-*_])\1{2,}\s*$/.test(current)) break;
      paragraph.push(current.trim());
      index += 1;
    }
    if (paragraph.length) blocks.push({ type: 'paragraph', text: paragraph.join(' ') });
    if (index === 0) index += 1;
  }

  return { blocks: blocks, truncated: truncated };
}

const CATALOG_INLINE = /(!?\[[^\]]*\]\([^)\s]+\)|\*\*[^*]+\*\*|`[^`]+`|\*[^*]+\*)/g;

function catalogAppendInline(parent, text, baseUrl) {
  const pattern = new RegExp(CATALOG_INLINE.source, 'g');
  let last = 0;
  let match;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > last) {
      parent.appendChild(document.createTextNode(text.slice(last, match.index)));
    }
    const token = match[0];
    const image = token.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
    if (image) {
      const src = catalogSafeImageSrc(image[2], baseUrl);
      if (src) {
        const picture = document.createElement('img');
        picture.className = 'markdown-image';
        picture.src = src;
        picture.alt = image[1];
        picture.loading = 'lazy';
        picture.referrerPolicy = 'no-referrer';
        parent.appendChild(picture);
      } else {
        parent.appendChild(document.createTextNode(token));
      }
      last = pattern.lastIndex;
      continue;
    }
    const link = token.match(/^\[([^\]]*)\]\(([^)]+)\)$/);
    if (link) {
      const href = catalogSafeHref(link[2], baseUrl);
      if (href) {
        const anchor = document.createElement('a');
        anchor.href = href;
        anchor.textContent = link[1];
        anchor.target = '_blank';
        anchor.rel = 'noopener noreferrer';
        anchor.referrerPolicy = 'no-referrer';
        parent.appendChild(anchor);
      } else {
        parent.appendChild(document.createTextNode(token));
      }
      last = pattern.lastIndex;
      continue;
    }
    const bold = token.match(/^\*\*([^*]+)\*\*$/);
    if (bold) {
      const strong = document.createElement('strong');
      catalogAppendInline(strong, bold[1], baseUrl);
      parent.appendChild(strong);
      last = pattern.lastIndex;
      continue;
    }
    const code = token.match(/^`([^`]+)`$/);
    if (code) {
      const element = document.createElement('code');
      element.textContent = code[1];
      parent.appendChild(element);
      last = pattern.lastIndex;
      continue;
    }
    const italic = token.match(/^\*([^*]+)\*$/);
    if (italic) {
      const element = document.createElement('em');
      catalogAppendInline(element, italic[1], baseUrl);
      parent.appendChild(element);
      last = pattern.lastIndex;
      continue;
    }
    parent.appendChild(document.createTextNode(token));
    last = pattern.lastIndex;
  }
  if (last < text.length) parent.appendChild(document.createTextNode(text.slice(last)));
}

function catalogRenderMarkdown(container, text, baseUrl) {
  const parsed = catalogParseMarkdown(text);
  container.replaceChildren();
  for (const block of parsed.blocks) {
    if (block.type === 'heading') {
      const level = Math.min(6, Math.max(2, block.level + 1));
      const heading = document.createElement('h' + level);
      catalogAppendInline(heading, block.text, baseUrl);
      container.appendChild(heading);
    } else if (block.type === 'code') {
      const pre = document.createElement('pre');
      const code = document.createElement('code');
      code.textContent = block.text;
      pre.appendChild(code);
      container.appendChild(pre);
    } else if (block.type === 'list') {
      const list = document.createElement(block.ordered ? 'ol' : 'ul');
      for (const item of block.items) {
        const li = document.createElement('li');
        catalogAppendInline(li, item, baseUrl);
        list.appendChild(li);
      }
      container.appendChild(list);
    } else if (block.type === 'quote') {
      const quote = document.createElement('blockquote');
      catalogAppendInline(quote, block.text, baseUrl);
      container.appendChild(quote);
    } else if (block.type === 'table') {
      const table = document.createElement('table');
      table.className = 'markdown-table';
      const head = document.createElement('thead');
      const headRow = document.createElement('tr');
      for (const cell of block.header) {
        const th = document.createElement('th');
        catalogAppendInline(th, cell, baseUrl);
        headRow.appendChild(th);
      }
      head.appendChild(headRow);
      table.appendChild(head);
      const tbody = document.createElement('tbody');
      for (const row of block.rows) {
        const tr = document.createElement('tr');
        for (const cell of row) {
          const td = document.createElement('td');
          catalogAppendInline(td, cell, baseUrl);
          tr.appendChild(td);
        }
        tbody.appendChild(tr);
      }
      table.appendChild(tbody);
      const wrap = document.createElement('div');
      wrap.className = 'markdown-table-wrap';
      wrap.appendChild(table);
      container.appendChild(wrap);
    } else if (block.type === 'rule') {
      container.appendChild(document.createElement('hr'));
    } else {
      const paragraph = document.createElement('p');
      catalogAppendInline(paragraph, block.text, baseUrl);
      container.appendChild(paragraph);
    }
  }
  if (parsed.truncated) {
    const note = document.createElement('p');
    note.className = 'muted';
    note.textContent = '内容过长，已截断；打开原文查看完整内容。';
    container.appendChild(note);
  }
}

function catalogDetailLink(parent, raw, label) {
  const href = catalogSafeHref(raw);
  if (!href) return;
  const anchor = document.createElement('a');
  anchor.href = href;
  anchor.target = '_blank';
  anchor.rel = 'noopener noreferrer';
  anchor.referrerPolicy = 'no-referrer';
  anchor.textContent = label;
  parent.appendChild(anchor);
}

function catalogDetailFact(parent, label, value) {
  // Facts read as pills, the same shape the store's detail uses (#444).
  const item = document.createElement('div');
  item.className = 'catalog-fact';
  const term = document.createElement('span');
  term.className = 'catalog-fact-label';
  term.textContent = label;
  item.appendChild(term);
  item.appendChild(value);
  parent.appendChild(item);
}

// The version cell opens the same dialog the 详情 button does. Keeping it a
// button (not an anchor) means Enter/Space work without a href to fake.
function versionButton(label, onclick, title) {
  const node = document.createElement('button');
  node.type = 'button';
  node.className = 'version-button';
  node.textContent = label;
  node.title = title;
  node.setAttribute('aria-label', title);
  node.onclick = onclick;
  return node;
}

// The catalog entry for an installed plugin, when the store knows it. The
// dialog uses it for the README and the update action; a locally installed
// .spk has none, and then the manifest is the only source of facts.
function catalogEntryFor(id) {
  if (!CATALOG) return null;
  // The full index, not availableRows: that one hides the plugins that are
  // already installed, which is exactly the case this dialog is for.
  const entry = catalogIndex(CATALOG.items)[id];
  if (!entry) return null;
  const variant = pickVariant(entry.row, HOST.device || '') || entry.variant;
  return variant ? { row: entry.row, variant: variant } : null;
}

// Installed plugins have no catalog row, so the dialog gets a catalog-shaped
// object built from the package manifest (#447). `detail_url` stays null on
// purpose: the README is fetched by the store, and without it the dialog only
// shows a link to the manifest's own detailUrl.
function installedVariant(plugin, manifest) {
  manifest = manifest || {};
  const author = manifest.author || null;
  return {
    id: plugin.id,
    display_name: plugin.displayName || manifest.name || plugin.id,
    icon_url: plugin.icon || null,
    summary: manifest.desc || '',
    author: author ? { name: author.name, url: author.url || null } : null,
    license: manifest.license || null,
    homepage: manifest.homepage || null,
    detail_url: null,
    link_url: manifest.detailUrl || null,
    issues_url: null,
    size: manifest.size ? settingsBytesText(manifest.size) : '',
    device: null,
    version: plugin.version,
    agentExtensions: manifest.agentExtensions || plugin.agentExtensions || null
  };
}

// #1132：已安装插件的详情页列出 Agent 扩展；启用/停用只由 Agent 设置负责，
// 宿主详情只读展示并给出入口说明。
function catalogAgentExtensions(extensions) {
  if (!extensions || !extensions.count) return null;
  const group = document.createElement('section');
  group.className = 'catalog-agent-extensions';
  const title = document.createElement('h2');
  title.textContent = 'Agent 扩展';
  const note = document.createElement('p');
  note.className = 'catalog-agent-extensions-note';
  note.textContent = '此插件向 Agent 声明了扩展。在 Agent 设置 → 扩展中启用或停用；宿主不在这里提供开关。';
  const list = document.createElement('ul');
  for (const extension of extensions.extensions || []) {
    const item = document.createElement('li');
    const id = document.createElement('code');
    id.textContent = extension.qualifiedId || extension.id || '';
    const type = document.createElement('span');
    type.className = 'catalog-agent-extensions-type';
    type.textContent = extension.type || '未知类型';
    const permissions = document.createElement('span');
    permissions.className = 'catalog-agent-extensions-permissions';
    permissions.textContent = Array.isArray(extension.permissions) && extension.permissions.length
      ? '权限：' + extension.permissions.join('、')
      : '权限：无';
    item.append(id, type, permissions);
    if (extension.title) {
      const name = document.createElement('span');
      name.className = 'catalog-agent-extensions-title';
      name.textContent = extension.title;
      item.appendChild(name);
    }
    list.appendChild(item);
  }
  group.append(title, note, list);
  return group;
}

// A click can beat the catalog fetch that decides whether the dialog gets the
// store's README or a plain detailUrl link. Waiting for the in-flight load
// keeps the first open complete; the loop is bounded so a blocked mirror still
// opens the dialog with what the manifest has.
async function waitForCatalog() {
  // Bounded on purpose: the dialog must open even when the catalog never
  // arrives (store stopped, mirror blocked). A second of patience covers the
  // in-flight fetch; anything longer is a stall, not a wait.
  for (let attempt = 0; attempt < 8; attempt += 1) {
    if (CATALOG || CATALOG_ERROR || !STORE) return;
    if (!CATALOG_LOADING) refreshCatalog();
    await new Promise(function (resolve) { setTimeout(resolve, 120); });
  }
}

// Everything the host knows about an installed plugin, for the detail dialog.
// The manifest is the only source of author/license/homepage/size, and it is a
// local file, so this is one cheap request; a failure still opens the dialog
// with what the service list carries.
async function openInstalledDetail(plugin) {
  // A double click must not stack dialogs: the first click owns the open, and
  // the dialog itself replaces any earlier one (#447).
  if (DETAIL_OPENING) return;
  DETAIL_OPENING = true;
  try {
    await openInstalledDetailNow(plugin);
  } finally {
    DETAIL_OPENING = false;
  }
}

async function openInstalledDetailNow(plugin) {
  let manifest = null;
  try {
    manifest = await api('/api/v1/plugins/' + encodeURIComponent(plugin.id) + '/manifest');
  } catch (error) {
    manifest = null;
  }
  if (STORE && !CATALOG) await waitForCatalog();
  const entry = catalogEntryFor(plugin.id);
  if (entry) {
    // The store's row carries the README; the update is only an action when the
    // catalog is actually ahead of what is installed.
    const updates = computeUpdates(LAST_PLUGINS || []);
    openCatalogDetail(entry.row, entry.variant, { plugin: plugin, update: updates[plugin.id] || null });
    return;
  }
  const variant = installedVariant(plugin, manifest);
  const row = {
    name: plugin.id,
    version: plugin.version,
    platform: (manifest && manifest.platform) || HOST.platform || ''
  };
  openCatalogDetail(row, variant, { plugin: plugin, manifest: manifest });
}

// The store core is the package this console ships with: it carries
// `changelog` (including `kind: core` for svcd's own notes). The detail dialog
// only opens from a catalog row, so the core has already answered; attach both
// sections without a second capability probe.
function attachChangelog(container, name) {
  if (!STORE || !container.isConnected) return;
  container.appendChild(catalogChangelog({ name: name }));
}

function attachCoreChangelog(container) {
  if (!STORE || !container.isConnected) return;
  container.appendChild(catalogChangelog({
    kind: 'core',
    title: '更新日志',
    sub: '来自 svcd 的发布记录'
  }));
}

function catalogChangelog(options) {
  // Callers used to pass the plugin id; keep that shape working while svcd's
  // own notes pass `{kind: 'core'}`, which addresses a different document.
  options = typeof options === 'string' ? { name: options } : (options || {});
  const kind = options.kind === 'core' ? 'core' : 'plugin';
  const name = options.name || '';
  const changelogSection = document.createElement('section');
  changelogSection.className = 'catalog-more catalog-changelog';
  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.className = 'catalog-more-toggle';
  toggle.setAttribute('aria-expanded', 'false');
  const icon = document.createElement('span');
  icon.className = 'catalog-more-icon';
  icon.setAttribute('aria-hidden', 'true');
  icon.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 8v4l3 2"/><circle cx="12" cy="12" r="9"/></svg>';
  const words = document.createElement('span');
  words.className = 'catalog-more-text';
  const title = document.createElement('span');
  title.className = 'catalog-more-title';
  title.textContent = options.title || '更新日志';
  const sub = document.createElement('span');
  sub.className = 'catalog-more-sub';
  sub.textContent = options.sub || '来自插件商店的发布记录';
  words.append(title, sub);
  const chevron = document.createElement('span');
  chevron.className = 'catalog-more-chevron';
  chevron.setAttribute('aria-hidden', 'true');
  chevron.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>';
  toggle.append(icon, words, chevron);
  const body = document.createElement('div');
  body.className = 'catalog-more-body';
  body.hidden = true;
  changelogSection.append(toggle, body);

  let state = 'idle';
  function note(message) {
    const node = document.createElement('div');
    node.className = 'catalog-more-note';
    node.textContent = message;
    return node;
  }
  function failedNote() {
    const row = document.createElement('div');
    row.className = 'catalog-more-error';
    const label = document.createElement('span');
    label.textContent = '更新日志加载失败，请稍后再试';
    // One line on purpose: the README row's retry owns the two-line form,
    // and a mutation target that matches both would test neither.
    row.append(label, button('重试', 'ghost', function () {
      state = 'idle'; load();
    }));
    return row;
  }

  function load() {
    state = 'loading';
    const status = document.createElement('div');
    status.className = 'catalog-more-status';
    status.setAttribute('role', 'status');
    status.textContent = '正在加载更新日志…';
    body.replaceChildren(status);
    storeCall('store.changelog', kind === 'core'
      ? { kind: 'core', limit: 20 }
      : { name: name, limit: 20 }).then(function (reply) {
      if (!changelogSection.isConnected) return;
      const releases = (reply && (reply.releases || reply.items)) || [];
      if (!releases.length) {
        state = 'empty';
        body.replaceChildren(note(kind === 'core'
          ? '还没有 svcd 的发布记录。'
          : '插件商店还没有这个插件的发布记录。'));
        return;
      }
      state = 'ready';
      const list = document.createElement('div');
      list.className = 'catalog-changelog-list';
      releases.forEach(function (release) {
        const item = document.createElement('section');
        item.className = 'catalog-changelog-entry';
        const head = document.createElement('div');
        head.className = 'catalog-changelog-head';
        const version = document.createElement('span');
        version.className = 'catalog-changelog-version';
        version.textContent = 'v' + release.version;
        head.appendChild(version);
        if (release.released) {
          const when = document.createElement('span');
          when.className = 'catalog-more-sub';
          when.textContent = String(release.released).slice(0, 10);
          head.appendChild(when);
        }
        item.appendChild(head);
        const markdown = document.createElement('div');
        markdown.className = 'catalog-markdown catalog-changelog-md';
        catalogRenderMarkdown(markdown, release.notes || '', null);
        item.appendChild(markdown);
        list.appendChild(item);
      });
      body.replaceChildren(list);
    }).catch(function (error) {
      if (!changelogSection.isConnected) return;
      state = 'failed';
      // The mirror chain produces a page of DNS/status chatter; the dialog
      // gets one sentence and the console keeps the detail for debugging.
      console.warn('更新日志加载失败：' + (error && error.message ? error.message : error));
      body.replaceChildren(failedNote());
    });
  }
  toggle.onclick = function () {
    const open = changelogSection.dataset.open !== 'true';
    changelogSection.dataset.open = open ? 'true' : 'false';
    toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    body.hidden = !open;
    if (open && state === 'idle') load();
  };
  return changelogSection;
}


// One dialog for both lists (#447): a catalog row passes the store's row and
// variant; an installed row passes the same shape plus `subject.plugin`, and
// `subject.update` when the store also knows it.
function openCatalogDetail(row, variant, subject) {
  subject = subject || {};
  const plugin = subject.plugin || null;
  const update = subject.update || null;
  const display = variant.display_name || row.name;
  if (DETAIL_MODAL) DETAIL_MODAL.remove();
  const modal = document.createElement('div');
  DETAIL_MODAL = modal;
  function closeDetail() {
    if (DETAIL_MODAL === modal) DETAIL_MODAL = null;
    modal.remove();
  }
  modal.className = 'modal';
  const panel = document.createElement('div');
  // 100% is the modal's content box, so the 24px (12px on a phone) padding is
  // already paid for. 92vw was wider than the viewport once that padding was
  // added, and the right edge — including the close X — got clipped.
  panel.className = 'panel catalog-detail';
  panel.style.width = 'min(680px, 100%)';
  panel.style.minWidth = '0';
  panel.style.position = 'relative';

  const close = document.createElement('button');
  close.type = 'button';
  close.className = 'catalog-detail-close';
  close.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12"/><path d="M18 6 6 18"/></svg>';
  close.title = '关闭';
  close.setAttribute('aria-label', '关闭');
  close.onclick = function () { closeDetail(); };
  panel.appendChild(close);

  // The store's detail sets the shape (#444): the identity block is fixed, so
  // the icon and title stay put while the README scrolls underneath.
  const head = document.createElement('div');
  head.className = 'catalog-detail-head';

  const icon = document.createElement('img');
  icon.className = 'catalog-detail-icon';
  icon.src = variant.icon_url || defaultPluginIcon(variant);
  icon.alt = '';
  icon.referrerPolicy = 'no-referrer';
  icon.onerror = function () {
    const letter = document.createElement('div');
    letter.className = 'catalog-detail-icon catalog-detail-letter';
    letter.textContent = (display || variant.id || '?').trim().slice(0, 1).toUpperCase();
    icon.replaceWith(letter);
  };
  head.appendChild(icon);

  const text = document.createElement('div');
  text.className = 'catalog-detail-text';

  const title = document.createElement('h1');
  title.className = 'catalog-detail-title';
  title.textContent = display;
  text.appendChild(title);

  const facts = document.createElement('p');
  facts.className = 'muted catalog-detail-facts';
  // The platform triple is one long token; without a break point it can push
  // the panel wider than its own box.
  facts.style.overflowWrap = 'anywhere';
  facts.textContent = (variant.id || row.name) + ' · ' + row.version + ' · ' + row.platform +
    (variant.device ? ' · ' + variant.device : '') + (variant.size ? ' · ' + variant.size : '');
  text.appendChild(facts);

  const bodyScroll = document.createElement('div');
  bodyScroll.className = 'catalog-detail-body';

  const meta = document.createElement('dl');
  meta.className = 'catalog-detail-meta';
  const author = variant.author || {};
  const authorValue = document.createElement('span');
  if (author.name) {
    authorValue.textContent = author.name;
    const authorLink = document.createElement('a');
    const authorHref = catalogSafeHref(author.url);
    if (authorHref) {
      authorLink.href = authorHref;
      authorLink.target = '_blank';
      authorLink.rel = 'noopener noreferrer';
      authorLink.textContent = '主页';
      authorValue.appendChild(document.createTextNode(' · '));
      authorValue.appendChild(authorLink);
    }
  } else {
    authorValue.className = 'muted';
    authorValue.textContent = '未署名';
  }
  catalogDetailFact(meta, '作者', authorValue);
  if (variant.publisher && variant.publisher.name) {
    const publisher = document.createElement('span');
    publisher.textContent = variant.publisher.name;
    if (variant.publisher.keyId) publisher.title = '签名 key: ' + variant.publisher.keyId;
    const publisherHref = catalogSafeHref(variant.publisher.url);
    if (publisherHref) {
      const link = document.createElement('a');
      link.href = publisherHref;
      link.target = '_blank';
      link.rel = 'noopener noreferrer';
      link.textContent = '官网';
      publisher.appendChild(document.createTextNode(' · '));
      publisher.appendChild(link);
    }
    catalogDetailFact(meta, '发布者', publisher);
  }
  if (variant.license) {
    const license = document.createElement('span');
    license.textContent = variant.license;
    catalogDetailFact(meta, '许可', license);
  }
  bodyScroll.appendChild(meta);

  const links = document.createElement('div');
  links.className = 'catalog-detail-links';
  catalogDetailLink(links, variant.homepage, '项目主页 ↗');
  catalogDetailLink(links, variant.issues_url || catalogIssuesUrl(variant.homepage, variant.url), '问题反馈 ↗');
  // No store means no README fetch; the manifest's detailUrl becomes a plain
  // outbound link instead of a section that could never load (#447).
  catalogDetailLink(links, variant.link_url, '详细说明 ↗');
  if (links.childElementCount) text.appendChild(links);
  head.appendChild(text);
  panel.appendChild(head);

  if (variant.summary) {
    const summary = document.createElement('p');
    summary.className = 'catalog-detail-summary';
    summary.textContent = variant.summary;
    bodyScroll.appendChild(summary);
  }

  const agentExtensions = catalogAgentExtensions(
    variant.agentExtensions || (plugin && plugin.agentExtensions) || null
  );
  if (agentExtensions) bodyScroll.appendChild(agentExtensions);

  const more = catalogDetailMore(row, variant);
  if (more) bodyScroll.appendChild(more);
  panel.appendChild(bodyScroll);

  if (!plugin || update) {
    const actions = document.createElement('div');
    actions.className = 'catalog-detail-actions';
    actions.appendChild(button('关闭', 'ghost', function () { closeDetail(); }));
    if (!plugin) {
      actions.appendChild(button('安装', '', function () {
        closeDetail();
        requestCatalogInstall(row, variant);
      }));
    } else {
      actions.appendChild(button('升级到 v' + update.variant.version, '', function () {
        closeDetail();
        // 升级不问安装位置：宿主把它留在已记录的根上（#661）。
        installCatalog(update.row, update.variant);
      }));
    }
    panel.appendChild(actions);
  }
  modal.onclick = function (event) { if (event.target === modal) closeDetail(); };
  modal.appendChild(panel);
  document.body.appendChild(modal);
  // After the mount, on purpose: `attachChangelog` skips a container that is
  // not in the document yet (#660). Before #646 the helper was async and
  // awaited a capability probe, so the dialog had always mounted by the time
  // it checked; once that await went away the guard hit every time and the
  // section never appeared.
  if (STORE) attachChangelog(bodyScroll, variant.id || row.name);
}

// The closed row that owns the README fetch. Everything it shows before the
// first click comes from the catalog, so the dialog is complete without a
// request; the row itself is a native button with aria-expanded/controls.
function catalogDetailMore(row, variant) {
  const source = catalogSafeHref(variant.detail_url);
  if (!source) return null;

  const section = document.createElement('section');
  section.className = 'catalog-more';
  section.dataset.open = 'false';
  const bodyId = 'catalog-more-' + (++CATALOG_MORE_SEQ);

  const toggle = document.createElement('button');
  toggle.type = 'button';
  toggle.className = 'catalog-more-toggle';
  toggle.setAttribute('aria-expanded', 'false');
  toggle.setAttribute('aria-controls', bodyId);

  const icon = document.createElement('span');
  icon.className = 'catalog-more-icon';
  icon.setAttribute('aria-hidden', 'true');
  icon.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3h8l4 4v14H6z"/><path d="M14 3v4h4"/><path d="M9 12h6M9 16h4"/></svg>';

  const words = document.createElement('span');
  words.className = 'catalog-more-text';
  const title = document.createElement('span');
  title.className = 'catalog-more-title';
  title.textContent = '详细说明';
  const sub = document.createElement('span');
  sub.className = 'catalog-more-sub';
  sub.textContent = '来自插件主页';
  words.append(title, sub);

  const chevron = document.createElement('span');
  chevron.className = 'catalog-more-chevron';
  chevron.setAttribute('aria-hidden', 'true');
  chevron.innerHTML = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>';

  toggle.append(icon, words, chevron);

  const body = document.createElement('div');
  body.className = 'catalog-more-body';
  body.id = bodyId;
  body.hidden = true;
  const tools = document.createElement('div');
  tools.className = 'catalog-more-tools';
  catalogDetailLink(tools, source, '原文 ↗');
  const content = document.createElement('div');
  content.className = 'catalog-markdown catalog-more-md';
  body.append(tools, content);
  section.append(toggle, body);

  const key = [row.name, row.version, row.platform, variant.device || ''].join('\u0000');
  let state = 'idle';

  function note(message) {
    const node = document.createElement('div');
    node.className = 'catalog-more-note';
    node.textContent = message;
    return node;
  }

  function skeleton() {
    const status = document.createElement('div');
    status.className = 'catalog-more-status';
    status.setAttribute('role', 'status');
    status.textContent = '正在加载详细说明…';
    const lines = document.createElement('div');
    lines.className = 'catalog-more-skeleton';
    lines.setAttribute('aria-hidden', 'true');
    for (let index = 0; index < 3; index += 1) {
      const line = document.createElement('span');
      line.className = 'catalog-more-line';
      lines.appendChild(line);
    }
    return [status, lines];
  }

  function failed(error) {
    const rowNode = document.createElement('div');
    rowNode.className = 'catalog-more-error';
    const label = document.createElement('span');
    label.textContent = '详细说明加载失败';
    const retry = button('重试', 'ghost', function () {
      state = 'idle';
      load();
    });
    rowNode.append(label, retry);
    rowNode.title = error && error.message ? error.message : String(error);
    return rowNode;
  }

  function render(detail) {
    catalogRenderMarkdown(content, detail.markdown, variant.detail_url || detail.url || variant.homepage);
  }

  function load() {
    const cached = CATALOG_DETAIL_CACHE.get(key);
    if (cached) {
      state = 'ready';
      render(cached);
      return;
    }
    state = 'loading';
    content.replaceChildren(...skeleton());
    storeCall('store.detail', {
      name: row.name,
      version: row.version,
      platform: row.platform,
      device: variant.device || undefined
    }).then(function (detail) {
      // The dialog may have been closed while the store was fetching; a late
      // answer must not paint into a detached section or a newer detail.
      if (!section.isConnected) return;
      if (!detail || detail.warning || !detail.markdown) {
        state = 'empty';
        content.replaceChildren(note('详细说明暂不可用' +
          (detail && detail.warning ? '：' + detail.warning : '') + '。'));
        console.warn('详细说明不可用：' + (variant.detail_url || (detail && detail.url) || row.name) +
          (detail && detail.warning ? '（' + detail.warning + '）' : ''));
        return;
      }
      CATALOG_DETAIL_CACHE.set(key, detail);
      state = 'ready';
      render(detail);
    }).catch(function (error) {
      if (!section.isConnected) return;
      state = 'failed';
      content.replaceChildren(failed(error));
      console.warn('详细说明加载失败：' + error.message);
    });
  }

  toggle.onclick = function () {
    const open = section.dataset.open !== 'true';
    section.dataset.open = open ? 'true' : 'false';
    toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
    body.hidden = !open;
    if (open && state === 'idle') load();
  };

  return section;
}

