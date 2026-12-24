function rowActionButton(item) {
  const el = document.createElement('button');
  el.type = 'button';
  el.className = 'action-icon' + (item.danger ? ' is-danger' : '');
  el.innerHTML = ROW_ACTION_ICONS[item.icon] || '';
  el.title = item.title || item.label;
  el.setAttribute('aria-label', item.label);
  el.onclick = item.run;
  el.disabled = item.disabled === true;
  return el;
}

function pluginById(id) {
  return (LAST_PLUGINS || []).find(function (candidate) { return candidate.id === id; });
}

function act(kind, id) {
  if (BUSY) return;
  lock(true);
  const label = kind === 'start' ? '启动' : kind === 'stop' ? '停止' : kind === 'enable' ? '开启自启' : '关闭自启';
  api('/api/v1/services/' + encodeURIComponent(id) + '/' + kind, { method: 'POST' }).then(function () {
    toast(label + ' ' + id + ' 成功', 'ok');
  }).catch(function (error) {
    toast(label + ' ' + id + ' 失败：' + error.message, 'err');
  }).finally(function () {
    lock(false);
    refreshAfterAction();
  });
}

function install() {
  if (BUSY) return;
  const file = $('file').files[0];
  if (!file) { toast('请先选择 .spk 或 .spkb 文件', 'err'); return; }
  const backup = /\.spkb$/i.test(file.name);
  if (backup) {
    uploadInstall(file, true, null);
    return;
  }
  // A backup is not a package: it always goes back where it came from, so the
  // root question only applies to `.spk` (#299).
  lock(true);
  boundedFetch('/api/v1/disk', { credentials: 'same-origin', headers: authHeaders() })
    .then(async function (response) {
      if (!response.ok) throw new Error(await errorText(response));
      return response.json();
    })
    .then(function (disk) {
      lock(false);
      const roots = disk.roots || [];
      if (!disk.manualInstallRoot || roots.length < 2) {
        uploadInstall(file, false, null);
        return;
      }
      chooseInstallRoot(roots, { name: file.name, size: file.size }, function (root) {
        uploadInstall(file, false, root);
      }, function () {
        $('file').value = '';
      });
    })
    .catch(function (error) {
      lock(false);
      toast('读取插件根失败：' + error.message, 'err');
    });
}

// Which root a package goes to, when the operator asked to choose (#299).
//
// The upload path and the store's install button share this dialog (#661):
// the setting is one rule, not one entry point's private habit. `subject` is
// `{ name, size }` — what the dialog says and what the room check compares.
//
// Preselecting what the host would pick keeps "just press 安装" the same as the
// automatic path: the smallest root that still fits. A root without room is
// offered but disabled, so the reason is visible instead of coming back as a
// 507 after the upload.
function chooseInstallRoot(roots, subject, onPick, onCancel) {
  const dialog = openDialog({
    width: '520px',
    title: '装到哪个插件根？',
    hint: '包 ' + subject.name + ' · ' + settingsBytesText(subject.size) +
      '。默认选中宿主本来会选的那个根。'
  });

  const fits = roots.filter(function (root) {
    return root.freeBytes === null || root.freeBytes >= subject.size;
  });
  const smallest = fits.reduce(function (best, root) {
    if (best === null) return root;
    if (root.freeBytes === null) return best;
    return root.freeBytes < best.freeBytes ? root : best;
  }, null);
  const preselected = smallest ? smallest.root : (roots[0] || {}).root;

  const list = document.createElement('div');
  list.className = 'roots root-picker';
  let chosen = preselected;
  roots.forEach(function (root) {
    const row = document.createElement('label');
    row.className = 'root-row';
    const radio = document.createElement('input');
    radio.type = 'radio';
    radio.name = 'install-root';
    radio.value = root.root;
    radio.checked = root.root === preselected;
    const room = root.freeBytes === null ? '空间未知（卷可能没挂上）' : settingsBytesText(root.freeBytes) + ' 空闲';
    const usable = root.freeBytes === null || root.freeBytes >= subject.size;
    radio.disabled = !usable;
    radio.onchange = function () { chosen = root.root; };
    row.appendChild(radio);
    // Two lines per root: the path (mono, may wrap) above the numbers, so a
    // long Windows path never squeezes the capacity note (#662).
    const main = document.createElement('span');
    main.className = 'root-picker-main';
    const path = document.createElement('span');
    path.className = 'root-row-path';
    path.textContent = root.root;
    if (root.default) {
      const badge = document.createElement('span');
      badge.className = 'root-picker-badge';
      badge.textContent = '默认';
      path.appendChild(badge);
    }
    const note = document.createElement('span');
    note.className = 'roots-note';
    note.textContent = room + ' · 已装 ' + (root.plugins || 0) + ' 个';
    if (!usable) {
      const blocked = document.createElement('span');
      blocked.className = 'root-picker-blocked';
      blocked.textContent = '放不下';
      note.appendChild(document.createTextNode(' · '));
      note.appendChild(blocked);
    }
    main.append(path, note);
    row.appendChild(main);
    list.appendChild(row);
  });
  // The setting lives one page away; the dialog says so once, below the list,
  // instead of doubling the header hint (#662).
  const foot = document.createElement('p');
  foot.className = 'root-picker-foot';
  foot.textContent = '不想每次选择？在设置里关掉「手动选择安装位置」。';
  dialog.body.append(list, foot);

  dialog.actions.appendChild(button('取消', 'ghost', function () {
    dialog.close();
    if (onCancel) onCancel();
  }));
  dialog.actions.appendChild(button('安装到这个根', '', function () {
    dialog.close();
    onPick(chosen);
  }));
}

function uploadInstall(file, backup, root) {
  const path = backup
    ? '/api/v1/import?force=true'
    : '/api/v1/plugins' + (root ? '?root=' + encodeURIComponent(root) : '');
  lock(true);
  boundedFetch(path, {
    method: 'POST',
    credentials: 'same-origin',
    headers: authHeaders({ 'Content-Type': 'application/octet-stream' }),
    body: file,
    // 整个包体都在请求体里；包大或链路慢时 15 秒不够一次正常上传。
    timeout: API_LONG_TIMEOUT_MS
  }).then(async function (response) {
    if (response.ok) return response.json();
    const refusal = await refusalOf(response);
    // 507 carries the numbers a dialog runs on; every other refusal is just a
    // sentence. A backup import hits the same room check, so it gets the same
    // offer: uninstall, then send the same file again.
    if (refusal.status === 507) {
      askToUninstall(refusal, file, root, backup);
      return null;
    }
    throw new Error(refusal.message);
  }).then(function (body) {
    if (!body) return;
    if (backup) {
      toast('已导入备份 ' + body.id + (body.configApplied ? '（含当前配置）' : ''), 'ok');
    } else if (body.kind === 'core') {
      // The manifest declared `kind: core`: the host routed the upload into the
      // system-component half, so name that place instead of claiming a plugin
      // (the plugin list will not show it).
      toast('已安装系统组件 ' + body.id + ' ' + body.version + '（在 设置 → 系统组件 里管理）', 'ok');
    } else {
      toast('已安装 ' + body.id + ' ' + body.version, 'ok');
    }
  }).catch(function (error) {
    toast((backup ? '导入失败：' : '安装失败：') + error.message, 'err');
  }).finally(function () {
    $('file').value = '';
    lock(false);
    refreshAfterAction();
  });
}

// What a space refusal justifies, as a value: the numbers come from the host
// (`error.data`), never from the sentence. An uninstall returns the old copy's
// bytes to the root the check ran on, so only that root's free bytes count —
// a roomier volume elsewhere would turn the offer into a dead end (#330).
// `canUninstall` is deliberately the conservative test: freeing the old copy
// has to cover the whole `need`, so it holds whether or not the host counts
// that copy inside `need` (#328).
function spaceRecovery(data) {
  const need = Number((data && data.need) || 0);
  const installed = Number((data && data.installed) || 0);
  const id = (data && data.id) || '';
  const checked = (data && data.root) || '';
  const rows = (data && data.roots) || [];
  let free = null;
  rows.forEach(function (row) {
    if (!row || typeof row.free !== 'number') return;
    if (checked !== '' && row.root !== checked) return;
    free = free === null ? row.free : Math.max(free, row.free);
  });
  return {
    id: id,
    need: need,
    installed: installed,
    free: free,
    canUninstall: id !== '' && installed > 0 && free !== null && free + installed >= need
  };
}

// The one action the host can offer for a 507: remove the version this install
// replaces, then send the same file again. The uninstall keeps `config/` and
// `data/` (no `purge`), so the retry finds the plugin's settings again — the
// same promise the store's dialog makes. Freeing space by hand stays the
// operator's job.
function askToUninstall(refusal, file, root, backup) {
  const plan = spaceRecovery(refusal.data);
  const modal = document.createElement('div');
  modal.className = 'modal';
  const panel = document.createElement('div');
  panel.className = 'panel';
  panel.style.width = '520px';
  panel.style.maxWidth = '92vw';

  const title = document.createElement('h1');
  title.textContent = '空间不足';
  title.style.fontSize = '16px';
  title.style.margin = '0 0 6px';
  panel.appendChild(title);

  const rows = (refusal.data && refusal.data.roots) || [];
  const room = rows.map(function (row) {
    return row.root + (typeof row.free === 'number' ? ' ' + settingsBytesText(row.free) + ' 空闲' : ' 空间未知');
  }).join('；');
  const hint = document.createElement('p');
  hint.className = 'muted';
  hint.style.margin = '0 0 10px';
  let text = refusal.message;
  if (refusal.data) {
    text = '这个包装不下：需要 ' + settingsBytesText(plan.need) + (room ? '，' + room : '') + '。';
    // A backup goes back where it came from; the root question is not the
    // operator's to answer there (#299).
    const elsewhere = backup ? '' : '，或换一个插件根';
    if (plan.installed > 0) {
      text += '已安装的 ' + plan.id + ' 占 ' + settingsBytesText(plan.installed) +
        (plan.canUninstall ? '，卸载后可回收。' : '；即使卸载也不够，需要先腾出空间' + elsewhere + '。');
    } else {
      text += '请先腾出空间' + elsewhere + '。';
    }
  }
  hint.textContent = text;
  panel.appendChild(hint);

  const actions = document.createElement('div');
  actions.className = 'row';
  actions.style.justifyContent = 'flex-end';
  actions.style.gap = '8px';
  actions.style.marginTop = '12px';
  const cancel = button('取消', 'ghost', function () { modal.remove(); });
  actions.appendChild(cancel);
  if (plan.canUninstall) {
    actions.appendChild(button('卸载旧版并安装', '', function () {
      modal.remove();
      lock(true);
      boundedFetch('/api/v1/plugins/' + encodeURIComponent(plan.id), {
        method: 'DELETE',
        credentials: 'same-origin',
        headers: authHeaders()
      }).then(async function (response) {
        if (!response.ok) throw new Error(await errorText(response));
        // Same file, same root, same kind: the retry is the install that just
        // failed, not a different one.
        uploadInstall(file, backup, root);
      }).catch(function (error) {
        lock(false);
        toast('卸载失败：' + error.message, 'err');
      });
    }));
  }
  panel.appendChild(actions);

  modal.onclick = function (event) { if (event.target === modal) cancel.onclick(); };
  modal.appendChild(panel);
  document.body.appendChild(modal);
}

// 控制台自己的确认弹框：普通调用像确认框一样返回布尔值；带 `options.checkbox`
// 时返回 `{ ok, checked }`，把勾选项一起带回去。Escape、遮罩和取消都算未确认。
function confirmAction(options) {
  options = options || {};
  return new Promise(function (resolve) {
    const modal = document.createElement('div');
    modal.className = 'modal';
    const panel = document.createElement('div');
    panel.className = 'panel confirm';
    panel.setAttribute('role', 'alertdialog');
    panel.setAttribute('aria-modal', 'true');
    panel.setAttribute('aria-label', options.title || '确认');

    const head = document.createElement('div');
    head.className = 'confirm-head';
    const mark = document.createElement('div');
    mark.className = 'confirm-mark' + (options.danger === false ? ' neutral' : '');
    mark.textContent = options.danger === false ? '?' : '!';
    mark.setAttribute('aria-hidden', 'true');
    const text = document.createElement('div');
    const title = document.createElement('h2');
    title.textContent = options.title || '确认';
    const message = document.createElement('p');
    message.className = 'confirm-message';
    message.textContent = options.message || '';
    text.appendChild(title);
    text.appendChild(message);
    head.appendChild(mark);
    head.appendChild(text);

    let checkbox = null;
    const option = options.checkbox ? document.createElement('label') : null;
    if (option) {
      option.className = 'confirm-option';
      checkbox = document.createElement('input');
      checkbox.type = 'checkbox';
      checkbox.checked = options.checkbox.checked === true;
      const label = document.createElement('span');
      label.textContent = options.checkbox.label || '';
      option.appendChild(checkbox);
      option.appendChild(label);
    }

    const actions = document.createElement('div');
    actions.className = 'confirm-actions';
    const cancel = button(options.cancelLabel || '取消', 'ghost', function () { close(false); });
    const confirm = button(options.confirmLabel || '确定', options.danger === false ? '' : 'danger', function () { close(true); });
    actions.appendChild(cancel);
    actions.appendChild(confirm);
    panel.appendChild(head);
    if (option) panel.appendChild(option);
    panel.appendChild(actions);
    modal.appendChild(panel);
    document.body.appendChild(modal);
    cancel.focus();

    function onKey(event) {
      if (event.key === 'Escape') {
        event.preventDefault();
        close(false);
      }
    }
    function close(value) {
      document.removeEventListener('keydown', onKey);
      modal.remove();
      resolve(checkbox ? { ok: value, checked: checkbox.checked } : value);
    }
    document.addEventListener('keydown', onKey);
    modal.onclick = function (event) { if (event.target === modal) close(false); };
  });
}

function addTrust() {
  if (BUSY) return;
  const after = TRUST_AFTER_ADD;
  const file = $('trustfile').files[0];
  if (!file) { TRUST_AFTER_ADD = null; toast('请先选择 .pub 文件', 'err'); return; }
  const keyId = file.name.replace(/\.pub$/i, '');
  if (!/^[A-Za-z0-9._-]+$/.test(keyId) || keyId === '.' || keyId === '..') {
    TRUST_AFTER_ADD = null;
    toast('文件名必须是 <keyId>.pub', 'err');
    return;
  }
  lock(true);
  boundedFetch('/api/v1/trust?key_id=' + encodeURIComponent(keyId), {
    method: 'POST',
    credentials: 'same-origin',
    headers: authHeaders({ 'Content-Type': 'application/octet-stream' }),
    body: file
  }).then(async function (response) {
    if (!response.ok) throw new Error(await errorText(response));
    return response.json();
  }).then(function (body) {
    toast('已信任 ' + body.keyId, 'ok');
    if (after) after();
  }).catch(function (error) {
    toast('添加信任公钥失败：' + error.message, 'err');
  }).finally(function () {
    TRUST_AFTER_ADD = null;
    $('trustfile').value = '';
    lock(false);
  });
}

async function removeTrust(keyId, refresh) {
  if (BUSY) return;
  const go = await confirmAction({
    title: '删除公钥',
    message: '删除 ' + keyId + ' 之后，用该密钥签名的安装包会被拒绝。',
    confirmLabel: '删除'
  });
  if (!go) return;
  lock(true);
  boundedFetch('/api/v1/trust/' + encodeURIComponent(keyId), {
    method: 'DELETE',
    credentials: 'same-origin',
    headers: authHeaders()
  }).then(async function (response) {
    if (!response.ok) throw new Error(await errorText(response));
    return response.json();
  }).then(function () {
    toast('已删除公钥 ' + keyId, 'ok');
    refresh();
  }).catch(function (error) {
    toast('删除公钥失败：' + error.message, 'err');
  }).finally(function () {
    lock(false);
  });
}

async function removePlugin(id) {
  if (BUSY) return;
  const go = await confirmAction({
    title: '删除插件',
    message: '删除 ' + id + ' 会移除它的版本、配置和日志，且不可恢复。',
    confirmLabel: '删除'
  });
  if (!go) return;
  lock(true);
  boundedFetch('/api/v1/plugins/' + encodeURIComponent(id) + '?purge=true', {
    method: 'DELETE',
    credentials: 'same-origin',
    headers: authHeaders()
  }).then(async function (response) {
    if (!response.ok) throw new Error(await errorText(response));
    toast('已删除 ' + id, 'ok');
    if (desktopClient()) {
      // The shortcut lives on this user's desktop, so only the desktop client
      // can clean it; a plain browser has nothing to clean and the CLI's
      // `svc ui shortcut prune` handles whatever is left later.
      window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut-remove', id: id }));
    }
  }).catch(function (error) {
    toast('删除失败：' + error.message, 'err');
  }).finally(function () {
    lock(false);
    refreshAfterAction();
  });
}

function openConfig(id) {
  if (BUSY) return;
  const plugin = pluginById(id);
  if (plugin && plugin.isComposite === true) {
    openCompositeConfig(plugin);
    return;
  }
  lock(true);
  boundedFetch('/api/v1/config/' + encodeURIComponent(id) + '/form', {
    credentials: 'same-origin',
    headers: authHeaders()
  }).then(async function (response) {
    // No schema means the historical raw editor; any other refusal is real.
    if (response.status === 404) return null;
    if (!response.ok) throw new Error(await errorText(response));
    return response.json();
  }).then(function (data) {
    lock(false);
    if (data === null) { openRawConfig(id); return; }
    if (data.available === true) showConfigFormModal(id, data);
    else openRawConfig(id, data.reason || '这份配置只能用原文编辑。');
  }).catch(function (error) {
    lock(false);
    toast('读取配置失败：' + error.message, 'err');
  });
}

function openRawConfig(id, note) {
  if (BUSY) return;
  lock(true);
  boundedFetch('/api/v1/config/' + encodeURIComponent(id), {
    cache: 'no-store',
    credentials: 'same-origin',
    headers: authHeaders({ Accept: 'text/plain' })
  }).then(async function (response) {
    if (response.status === 404) throw new Error('该插件没有配置');
    if (!response.ok) throw new Error(await errorText(response));
    return response.text();
  }).then(function (text) {
    lock(false);
    if (!text) {
      toast('配置读取为空，请刷新后重试', 'err');
      return;
    }
    showConfigModal(id, text, note);
  }).catch(function (error) {
    lock(false);
    toast('读取配置失败：' + error.message, 'err');
  });
}

function showConfigModal(id, text, note) {
  // The raw editor is the same window as the schema form: a plugin whose config
  // has no schema still opens like every other entry (#370).
  const win = openAppWindow(pluginById(id) || { id: id }, { form: true, label: ' 配置' });
  win.body.classList.add('raw');
  if (note) {
    const warning = document.createElement('p');
    warning.className = 'config-unavailable';
    warning.textContent = note;
    win.body.appendChild(warning);
  }
  const area = document.createElement('textarea');
  area.className = 'config-raw';
  area.value = text;
  // The textarea takes every pixel the window has left: no hint above it and no
  // note under it (#467, #470).
  win.body.appendChild(area);
  const cancel = button('取消', 'ghost', function () { win.close(); });
  const save = button('保存', '', function () {
    if (BUSY) return;
    lock(true);
    boundedFetch('/api/v1/config/' + encodeURIComponent(id), {
      method: 'PUT',
      credentials: 'same-origin',
      headers: authHeaders({ 'Content-Type': 'text/plain' }),
      body: area.value
    }).then(async function (response) {
      if (!response.ok) throw new Error(await errorText(response));
      win.close();
      toast(CONFIG_SAVED_TOAST, 'ok');
    }).catch(function (error) {
      toast('保存失败：' + error.message, 'err');
    }).finally(function () { lock(false); });
  });
  win.foot.appendChild(cancel);
  win.foot.appendChild(save);
}

// --- schema form ---------------------------------------------------------

function configValueAt(values, path) {
  let current = values;
  for (let index = 0; index < path.length; index += 1) {
    if (current === null || current === undefined) return undefined;
    current = current[path[index]];
  }
  return current;
}

function configSetAt(values, path, value) {
  let current = values;
  for (let index = 0; index < path.length; index += 1) {
    const key = path[index];
    if (index + 1 === path.length) {
      current[key] = value;
      return;
    }
    const next = path[index + 1];
    if (current[key] === null || typeof current[key] !== 'object') {
      current[key] = typeof next === 'number' ? [] : {};
    }
    current = current[key];
  }
}

function configPathText(path) {
  return path.map(function (segment) { return String(segment); }).join('.');
}

function configEmpty(value) {
  return value === null || value === undefined || value === '' ||
    (Array.isArray(value) && value.length === 0);
}

function configDisplay(value) {
  if (value === null || value === undefined) return '（未设置）';
  if (typeof value === 'boolean') return value ? '开' : '关';
  if (Array.isArray(value)) return value.length ? value.join('、') : '（空）';
  return String(value);
}

function configBool(value) {
  if (typeof value === 'boolean') return value;
  const text = String(value === null || value === undefined ? '' : value).trim().toLowerCase();
  return text === 'true' || text === '1' || text === 'on' || text === 'yes';
}

function configOptions(field) {
  return Array.isArray(field.options) ? field.options : [];
}

function configValidate(field, value) {
  if (field.required && configEmpty(value)) return '必填字段不能为空';
  if (value === null || value === undefined) return '';
  if (field.type === 'string' || field.type === 'text') {
    if (typeof value !== 'string') return '必须是文本';
    if (field.minLength && value.length < field.minLength) {
      return '至少 ' + field.minLength + ' 个字符';
    }
    if (field.maxLength && value.length > field.maxLength) {
      return '不能超过 ' + field.maxLength + ' 个字符';
    }
  }
  if (field.type === 'integer' || field.type === 'number') {
    const number = Number(value);
    if (!Number.isFinite(number)) return '必须是数字';
    if (field.type === 'integer' && !Number.isInteger(number)) return '必须是整数';
    if (field.min !== undefined && number < field.min) return '不能小于 ' + field.min;
    if (field.max !== undefined && number > field.max) return '不能大于 ' + field.max;
  }
  if (field.type === 'enum' && !configOptions(field).some(function (option) { return option.value === value; })) {
    return '不在可选范围内';
  }
  if (field.type === 'multi') {
    if (!Array.isArray(value)) return '必须是列表';
    const allowed = configOptions(field).map(function (option) { return option.value; });
    if (value.some(function (item) { return allowed.indexOf(item) < 0; })) {
      return '包含不在可选范围内的值';
    }
  }
  if (field.type === 'array' && !Array.isArray(value)) return '必须是列表';
  return '';
}

const CONFIG_TYPE_TEXT = {
  string: '文本',
  text: '多行文本',
  integer: '整数',
  number: '数字',
  bool: '开关',
  enum: '单选',
  multi: '多选',
  array: '列表',
  object: '对象'
};

function configTypeText(field) {
  const text = CONFIG_TYPE_TEXT[field.type] || field.type || '未知';
  if (field.type !== 'array') return text;
  const inner = CONFIG_TYPE_TEXT[(field.items || {}).type];
  return inner ? '列表（每项是' + inner + '）' : '列表';
}

function configConstraintText(field) {
  const parts = [];
  if (field.minLength !== undefined) parts.push('至少 ' + field.minLength + ' 个字符');
  if (field.maxLength !== undefined) parts.push('最多 ' + field.maxLength + ' 个字符');
  if (field.min !== undefined) parts.push('不小于 ' + field.min);
  if (field.max !== undefined) parts.push('不大于 ' + field.max);
  if (field.minItems !== undefined) parts.push('至少 ' + field.minItems + ' 项');
  if (field.maxItems !== undefined) parts.push('最多 ' + field.maxItems + ' 项');
  return parts.join('，');
}

// The tip for one field: the dotted path, the type, the bounds and the default
// the row itself no longer shows.
function configTipLines(field) {
  const lines = [['类型', configTypeText(field)]];
  if (field.default !== undefined && field.default !== null && field.default !== '') {
    lines.push(['默认', configDisplay(field.default)]);
  }
  const constraints = configConstraintText(field);
  if (constraints) lines.push(['约束', constraints]);
  const options = configOptions(field);
  if (options.length) {
    lines.push(['可选', options.map(function (option) { return option.label || option.value; }).join('、')]);
  }
  if (field.description) lines.push(['说明', field.description]);
  if (field.secret) lines.push(['注意', '界面上遮挡显示；原文编辑和导出仍是明文。']);
  if (field.editable === false) lines.push(['注意', '由插件写入，界面只能查看。']);
  return lines;
}

function configHelp(field, path) {
  const help = document.createElement('button');
  help.type = 'button';
  help.className = 'help';
  help.textContent = '?';
  const key = configPathText(path);
  help.setAttribute('aria-label', (field.label || field.key) + '（' + key + '）的字段说明');
  help.setAttribute('aria-describedby', 'tip');
  help.addEventListener('mouseenter', function () { showTip(help, key, configTipLines(field)); });
  help.addEventListener('mouseleave', hideSettingsTip);
  help.addEventListener('focus', function () { showTip(help, key, configTipLines(field)); });
  help.addEventListener('blur', hideSettingsTip);
  help.addEventListener('click', function (event) {
    event.stopPropagation();
    showTip(help, key, configTipLines(field));
  });
  return help;
}

function configFieldRow(field, value, path, arrayPaths, readers, state) {
  const row = document.createElement('div');
  row.className = 'config-field';
  const label = document.createElement('div');
  label.className = 'config-field-label';
  const name = document.createElement('span');
  name.className = 'config-field-name';
  name.textContent = field.label || field.key;
  if (field.required) {
    const required = document.createElement('span');
    required.className = 'config-required';
    required.textContent = '*';
    name.appendChild(required);
  }
  label.appendChild(name);
  label.appendChild(configHelp(field, path));
  row.appendChild(label);
  const body = document.createElement('div');
  body.className = 'config-field-body';
  const control = document.createElement('div');
  control.className = 'config-control';
  const error = document.createElement('div');
  error.className = 'config-error';
  const current = value === undefined || value === null
    ? (field.default === undefined ? null : field.default)
    : value;
  const reader = {
    field: field,
    path: path,
    inArray: arrayPaths.length > 0,
    error: error,
    control: null,
    dirty: false,
    read: null,
    setError: function (message) {
      error.textContent = message || '';
      if (reader.control) reader.control.setAttribute('aria-invalid', message ? 'true' : 'false');
    },
    mark: function () {
      reader.dirty = true;
      arrayPaths.forEach(function (item) { state.arrayDirty.add(JSON.stringify(item)); });
      state.dirty.add(JSON.stringify(path));
    }
  };

  if (!field.editable) {
    const value = document.createElement('div');
    value.className = 'readonly';
    value.textContent = field.secret && !configEmpty(current) ? '已设置（不显示）' : configDisplay(current);
    control.appendChild(value);
    reader.read = function () { return current; };
    reader.dirty = true;
  } else if (field.type === 'bool') {
    if (field.required && (current === null || current === undefined)) reader.dirty = true;
    const label = document.createElement('label');
    label.className = 'switch';
    const input = document.createElement('input');
    input.type = 'checkbox';
    input.checked = configBool(current);
    const track = document.createElement('span');
    track.className = 'track';
    const stateText = document.createElement('span');
    stateText.className = 'switch-state';
    stateText.textContent = input.checked ? '开' : '关';
    input.onchange = function () {
      reader.mark();
      stateText.textContent = input.checked ? '开' : '关';
    };
    label.appendChild(input);
    label.appendChild(track);
    label.appendChild(stateText);
    control.appendChild(label);
    reader.control = input;
    reader.read = function () { return input.checked; };
  } else if (field.type === 'enum') {
    const select = document.createElement('select');
    const empty = document.createElement('option');
    empty.value = '';
    empty.textContent = '未设置';
    select.appendChild(empty);
    configOptions(field).forEach(function (option) {
      const item = document.createElement('option');
      item.value = option.value;
      item.textContent = option.label || option.value;
      select.appendChild(item);
    });
    const text = current === null || current === undefined ? '' : String(current);
    if (text !== '' && !configOptions(field).some(function (option) { return option.value === text; })) {
      const extra = document.createElement('option');
      extra.value = text;
      extra.textContent = '当前：' + text;
      select.appendChild(extra);
    }
    select.value = text;
    select.onchange = function () { reader.mark(); };
    control.appendChild(select);
    reader.control = select;
    reader.read = function () { return select.value === '' ? null : select.value; };
  } else if (field.type === 'multi' || (field.type === 'array' && Array.isArray(field.options) && field.options.length)) {
    const wrap = document.createElement('div');
    wrap.className = 'config-checks';
    const checked = Array.isArray(current) ? current.map(String) : [];
    const options = configOptions(field).slice();
    checked.forEach(function (value) {
      if (!options.some(function (option) { return option.value === value; })) options.push({ value: value, label: value });
    });
    options.forEach(function (option) {
      const label = document.createElement('label');
      const input = document.createElement('input');
      input.type = 'checkbox';
      input.value = option.value;
      input.checked = checked.indexOf(option.value) >= 0;
      input.onchange = function () { reader.mark(); };
      label.appendChild(input);
      label.appendChild(document.createTextNode(option.label || option.value));
      wrap.appendChild(label);
    });
    control.appendChild(wrap);
    reader.control = wrap;
    reader.read = function () {
      return Array.prototype.slice.call(wrap.querySelectorAll('input:checked')).map(function (input) { return input.value; });
    };
  } else if (field.type === 'array') {
    const input = document.createElement('input');
    input.type = 'text';
    input.value = Array.isArray(current) ? current.join(', ') : '';
    input.placeholder = '用逗号分隔多个值';
    input.oninput = function () { reader.mark(); };
    control.appendChild(input);
    reader.control = input;
    reader.read = function () {
      return input.value.split(/[,，]/).map(function (item) { return item.trim(); }).filter(Boolean);
    };
  } else if (field.type === 'text') {
    const area = document.createElement('textarea');
    area.value = current === null || current === undefined ? '' : String(current);
    area.placeholder = field.placeholder || (field.default === undefined || field.default === null ? '' : String(field.default));
    if (field.maxLength) area.maxLength = field.maxLength;
    area.oninput = function () { reader.mark(); };
    control.appendChild(area);
    reader.control = area;
    reader.read = function () { return area.value === '' ? null : area.value; };
  } else {
    const input = document.createElement('input');
    input.type = field.type === 'integer' || field.type === 'number'
      ? 'number'
      : field.secret ? 'password' : 'text';
    if (field.secret) input.autocomplete = 'new-password';
    if (field.type === 'integer') input.step = '1';
    else if (field.type === 'number') input.step = 'any';
    if (field.min !== undefined) input.min = String(field.min);
    if (field.max !== undefined) input.max = String(field.max);
    if (field.maxLength && input.type === 'text') input.maxLength = field.maxLength;
    input.value = current === null || current === undefined ? '' : String(current);
    input.placeholder = field.placeholder || (field.default === undefined || field.default === null ? '' : String(field.default));
    input.oninput = function () { reader.mark(); };
    control.appendChild(input);
    reader.control = input;
    reader.read = function () {
      if (field.type === 'integer' || field.type === 'number') {
        return input.value === '' ? null : Number(input.value);
      }
      return input.value === '' ? null : input.value;
    };
  }

  control.appendChild(error);
  body.appendChild(control);
  if (field.description) {
    const desc = document.createElement('p');
    desc.className = 'config-field-desc';
    desc.textContent = field.description;
    body.appendChild(desc);
  }
  row.appendChild(body);
  readers.push(reader);
  return row;
}

function configItemTitle(field, element, index) {
  if (field.titleKey && element && element[field.titleKey] !== undefined) {
    return String(element[field.titleKey]);
  }
  if (field.itemLabel) return String(field.itemLabel).replace('{index}', String(index + 1));
  return '第 ' + (index + 1) + ' 项';
}

function configSection(container, title, description) {
  const section = document.createElement('section');
  // A caption without a boundary floats between the card above it and the card
  // below it. A titled section gets the framed class so the panel itself shows
  // which cards the words belong to (#471).
  section.className = title || description
    ? 'config-section config-section-framed'
    : 'config-section';
  let heading = null;
  if (title) {
    heading = document.createElement('h3');
    heading.className = 'config-section-title';
    heading.textContent = title;
    section.appendChild(heading);
  }
  if (description) {
    const note = document.createElement('p');
    note.className = 'config-section-desc';
    note.textContent = description;
    section.appendChild(note);
  }
  container.appendChild(section);
  return { section: section, heading: heading };
}

function configNewCard(parent) {
  const card = document.createElement('div');
  card.className = 'config-card';
  parent.appendChild(card);
  return card;
}

function configArrayBlock(container, field, path, arrayPaths, readers, state, rerender, inline) {
  const key = JSON.stringify(path);
  state.arrayFields[key] = field;
  const value = configValueAt(state.values, path);
  const elements = Array.isArray(value) ? value : [];
  const item = field.items || {};
  function commit() {
    configSetAt(state.values, path, elements);
    state.arrayDirty.add(key);
    rerender();
  }
  function moveTo(from, to) {
    if (state.flush) state.flush();
    const moved = elements.splice(from, 1)[0];
    elements.splice(to, 0, moved);
    commit();
  }
  function removeAt(index) {
    if (state.flush) state.flush();
    elements.splice(index, 1);
    commit();
  }
  function addElement() {
    if (state.flush) state.flush();
    elements.push({});
    commit();
  }
  const list = document.createElement('div');
  list.className = 'config-array';
  if (item.type !== 'object') {
    // A list of plain values is one row, not a list of cards.
    const row = configFieldRow(field, elements, path, arrayPaths.concat([path]), readers, state);
    if (inline) {
      container.appendChild(row);
      return;
    }
    const built = configSection(container, field.label || field.key, field.description);
    if (built.heading) {
      const count = document.createElement('span');
      count.className = 'config-count';
      count.textContent = elements.length + ' 项';
      built.heading.appendChild(count);
      built.heading.appendChild(configHelp(field, path));
    }
    configNewCard(built.section).appendChild(row);
    return;
  }
  elements.forEach(function (element, index) {
    const card = document.createElement('div');
    card.className = 'config-array-item';
    const head = document.createElement('div');
    head.className = 'config-array-head';
    const name = document.createElement('span');
    name.className = 'config-field-name';
    name.textContent = configItemTitle(field, element, index);
    const actions = document.createElement('div');
    actions.className = 'config-array-actions';
    if (index > 0) actions.appendChild(button('上移', 'ghost', function () { moveTo(index, index - 1); }));
    if (index < elements.length - 1) actions.appendChild(button('下移', 'ghost', function () { moveTo(index, index + 1); }));
    actions.appendChild(button('删除', 'ghost', function () { removeAt(index); }));
    head.appendChild(name);
    head.appendChild(actions);
    card.appendChild(head);
    configRenderFields(card, item.fields || [], path.concat([index]), readers, state, rerender, arrayPaths.concat([path]), true);
    list.appendChild(card);
  });
  const add = button('添加一项', 'ghost', addElement);
  add.className = 'config-add';
  list.appendChild(add);
  if (inline) {
    const head = document.createElement('div');
    head.className = 'config-subhead config-array-subhead';
    const name = document.createElement('span');
    name.className = 'config-field-name';
    name.textContent = field.label || field.key;
    head.appendChild(name);
    const count = document.createElement('span');
    count.className = 'config-count';
    count.textContent = elements.length + ' 项';
    head.appendChild(count);
    head.appendChild(configHelp(field, path));
    container.appendChild(head);
    if (field.description) {
      const note = document.createElement('p');
      note.className = 'config-array-desc';
      note.textContent = field.description;
      container.appendChild(note);
    }
    list.className += ' config-array-inline';
    container.appendChild(list);
    return;
  }
  const built = configSection(container, field.label || field.key, field.description);
  if (built.heading) {
    const count = document.createElement('span');
    count.className = 'config-count';
    count.textContent = elements.length + ' 项';
    built.heading.appendChild(count);
    built.heading.appendChild(configHelp(field, path));
  }
  built.section.appendChild(list);
}

// The top level: every group, object and object array becomes its own card,
// with the title outside the card so neighbouring groups never merge.
function configRenderSections(container, fields, readers, state, rerender) {
  let openGroup = null;
  let openCard = null;
  fields.forEach(function (field) {
    const path = [field.key];
    if (field.type === 'object') {
      const built = configSection(container, field.label || field.key, field.description);
      configRenderFields(configNewCard(built.section), field.fields || [], path, readers, state, rerender, [], true);
      openGroup = null;
      openCard = null;
      return;
    }
    if (field.type === 'array' && field.items && field.items.type === 'object') {
      configArrayBlock(container, field, path, [], readers, state, rerender, false);
      openGroup = null;
      openCard = null;
      return;
    }
    const group = typeof field.group === 'string' ? field.group : '';
    if (!openCard || openGroup !== group) {
      openCard = configNewCard(configSection(container, group, '').section);
      openGroup = group;
    }
    const leafArrays = field.type === 'array' ? [path] : [];
    openCard.appendChild(configFieldRow(field, configValueAt(state.values, path), path, leafArrays, readers, state));
  });
}

// Inside a card that already exists: the rows go straight in, and a nested
// object or object array only gets a sub-heading, never a new card.
function configRenderFields(container, fields, basePath, readers, state, rerender, arrayPaths, inline) {
  if (!inline) {
    configRenderSections(container, fields, readers, state, rerender);
    return;
  }
  let lastGroup = null;
  fields.forEach(function (field) {
    const path = basePath.concat([field.key]);
    if (field.type === 'object') {
      const head = document.createElement('div');
      head.className = 'config-subhead';
      head.textContent = field.label || field.key;
      container.appendChild(head);
      configRenderFields(container, field.fields || [], path, readers, state, rerender, arrayPaths, true);
      return;
    }
    if (field.type === 'array' && field.items && field.items.type === 'object') {
      configArrayBlock(container, field, path, arrayPaths, readers, state, rerender, true);
      return;
    }
    const group = typeof field.group === 'string' ? field.group : '';
    if (group && group !== lastGroup) {
      const head = document.createElement('div');
      head.className = 'config-subhead';
      head.textContent = group;
      container.appendChild(head);
    }
    lastGroup = group;
    const leafArrays = field.type === 'array' ? arrayPaths.concat([path]) : arrayPaths;
    container.appendChild(configFieldRow(field, configValueAt(state.values, path), path, leafArrays, readers, state));
  });
}

function showConfigFormModal(id, data) {
  const schema = data.schema || {};
  // No runbook paragraph on top: the fields are the point, and a sentence about
  // configCheck/last-good only pushed them down (#467).
  const win = openAppWindow(pluginById(id) || { id: id }, { form: true, label: ' 配置' });

  const fields = Array.isArray(schema.fields) ? schema.fields : [];
  const state = {
    values: JSON.parse(JSON.stringify(data.values || {})),
    dirty: new Set(),
    arrayDirty: new Set(),
    arrayFields: {}
  };
  const readers = [];
  function flushReaders() {
    readers.forEach(function (reader) {
      if (!reader.dirty || !reader.field.editable) return;
      configSetAt(state.values, reader.path, reader.read());
    });
  }
  state.flush = flushReaders;
  const sections = document.createElement('div');
  sections.className = 'config-sections';
  win.body.appendChild(sections);

  function renderAll() {
    const scrollTop = win.body.scrollTop;
    sections.textContent = '';
    readers.length = 0;
    state.arrayFields = {};
    if (fields.length) {
      configRenderSections(sections, fields, readers, state, renderAll);
    } else {
      const empty = document.createElement('p');
      empty.className = 'muted';
      empty.style.margin = '2px 2px 0';
      empty.textContent = 'schema 没有声明可编辑字段；可以切到原文编辑。';
      sections.appendChild(empty);
    }
    // Adding, deleting or moving an entry rebuilds the list; keeping the scroll
    // offset stops the window from jumping back to the top of a long array.
    win.body.scrollTop = scrollTop;
  }
  renderAll();

  const foot = win.foot;
  // The format and field count are a desk-side nicety; a phone drops them and
  // keeps the height for the fields. The status line below stays on both: it
  // carries save progress and validation errors.
  const meta = document.createElement('span');
  meta.className = 'config-meta';
  meta.textContent = '格式 ' + (data.format || '-') + ' · ' + readers.length + ' 个字段';
  const status = document.createElement('span');
  status.className = 'sheet-status';
  function say(text) {
    status.textContent = text;
    meta.hidden = Boolean(text);
  }
  const raw = button('原文', 'ghost', function () {
    win.close();
    openRawConfig(id);
  });
  const cancel = button('取消', 'ghost', function () { win.close(); });
  const save = button('保存', '', async function () {
    if (BUSY) return;
    let first = null;
    const values = {};
    readers.forEach(function (reader) {
      reader.setError('');
      if (!reader.field.editable || !reader.dirty) return;
      const value = reader.read();
      const message = configValidate(reader.field, value);
      if (message) {
        reader.setError(message);
        if (!first) first = reader.control;
        return;
      }
      configSetAt(state.values, reader.path, value);
    });
    if (first) {
      say('有字段需要修正');
      if (first.focus) first.focus();
      return;
    }
    state.arrayDirty.forEach(function (key) {
      const path = JSON.parse(key);
      const field = state.arrayFields[key];
      const value = configValueAt(state.values, path);
      const list = Array.isArray(value) ? value : [];
      if (field && field.minItems !== undefined && list.length < field.minItems) {
        say('「' + (field.label || field.key) + '」至少需要 ' + field.minItems + ' 项');
        if (!first) first = sections;
        return;
      }
      if (field && field.maxItems !== undefined && list.length > field.maxItems) {
        say('「' + (field.label || field.key) + '」最多 ' + field.maxItems + ' 项');
        if (!first) first = sections;
        return;
      }
      configSetAt(values, path, list);
    });
    readers.forEach(function (reader) {
      if (!reader.dirty || !reader.field.editable || reader.inArray || reader.field.type === 'array') return;
      configSetAt(values, reader.path, reader.read());
    });
    if (first) {
      if (!status.textContent) say('有字段需要修正');
      return;
    }
    lock(true);
    save.disabled = true;
    say('保存中…');
    try {
      const response = await boundedFetch('/api/v1/config/' + encodeURIComponent(id) + '/form', {
        method: 'PUT',
        credentials: 'same-origin',
        headers: authHeaders({ 'Content-Type': 'application/json' }),
        body: JSON.stringify({ values: values })
      });
      if (!response.ok) {
        const body = await response.json().catch(function () { return {}; });
        const refusal = body.error || {};
        if (Array.isArray(refusal.fields)) {
          refusal.fields.forEach(function (issue) {
            const wanted = String(issue.key);
            const reader = readers.find(function (candidate) {
              return configPathText(candidate.path) === wanted;
            });
            if (reader) reader.setError(issue.message);
          });
        }
        throw new Error(refusal.message || ('HTTP ' + response.status));
      }
      win.close();
      toast(CONFIG_SAVED_TOAST, 'ok');
    } catch (error) {
      say(error.message);
      toast('保存失败：' + error.message, 'err');
    } finally {
      lock(false);
      save.disabled = false;
    }
  });
  foot.appendChild(meta);
  foot.appendChild(status);
  foot.appendChild(raw);
  foot.appendChild(cancel);
  foot.appendChild(save);
}

// --- 复合应用包：配置 tabs、组件 UI 与日志（#955） -------------------------

function compositeConfigTabs(app) {
  const seen = new Set();
  const tabs = [];
  (app.components || []).forEach(function (component) {
    if (component.hasConfigSchema !== true || !component.dep || seen.has(component.dep)) return;
    seen.add(component.dep);
    tabs.push(component);
  });
  return tabs;
}

function openCompositeConfig(app, focusDep) {
  if (BUSY) return;
  const tabs = compositeConfigTabs(app);
  if (focusDep && !tabs.some(function (tab) { return tab.dep === focusDep; })) {
    const selected = (app.components || []).find(function (component) {
      return component.dep === focusDep && component.hasConfig === true;
    });
    if (selected) { openComponentRawConfig(app, selected); return; }
  }
  if (!tabs.length) {
    const first = (app.components || []).find(function (component) {
      return component.hasConfig === true;
    });
    if (first) { openComponentRawConfig(app, first); return; }
    toast('这个应用没有可配置的组件', 'info');
    return;
  }
  lock(true);
  const loads = tabs.map(function (tab) {
    const target = appComponentConfigTarget(app, tab);
    return boundedFetch(target.formPath, {
      credentials: 'same-origin',
      headers: authHeaders()
    }).then(async function (response) {
      if (response.status === 404) return { tab: tab, data: null };
      if (!response.ok) throw new Error(await errorText(response));
      return { tab: tab, data: await response.json() };
    }).catch(function (error) {
      return { tab: tab, data: null, error: error.message };
    });
  });
  Promise.all(loads).then(function (results) {
    lock(false);
    const active = tabs.find(function (tab) { return tab.dep === focusDep; }) || tabs[0];
    showCompositeConfigModal(app, results, active.dep);
  }).catch(function (error) {
    lock(false);
    toast('读取配置失败：' + error.message, 'err');
  });
}

function appComponentConfigTarget(app, component) {
  const dep = component.dep;
  return {
    app: app,
    dep: dep,
    component: component,
    formPath: '/api/v1/apps/' + encodeURIComponent(app.id) + '/components/' + encodeURIComponent(dep) + '/config/form',
    rawPath: '/api/v1/apps/' + encodeURIComponent(app.id) + '/components/' + encodeURIComponent(dep) + '/config'
  };
}

function showCompositeConfigModal(app, results, activeDep) {
  const win = openAppWindow(app, { form: true, label: ' 配置' });
  const byDep = new Map();
  const tabBar = document.createElement('div');
  tabBar.className = 'config-tabs';
  tabBar.setAttribute('role', 'tablist');
  win.body.appendChild(tabBar);

  const status = document.createElement('span');
  status.className = 'sheet-status';
  const meta = document.createElement('span');
  meta.className = 'config-meta';
  let active = null;

  results.forEach(function (result) {
    const tab = result.tab;
    const panel = document.createElement('div');
    panel.className = 'config-tab-panel';
    panel.setAttribute('role', 'tabpanel');
    panel.hidden = true;
    win.body.appendChild(panel);
    const controller = result.data && !result.error && result.data.available === true
      ? mountCompositeConfigPanel(panel, app, result.data, appComponentConfigTarget(app, tab), function (text) {
          status.textContent = text || '';
          meta.hidden = Boolean(text);
        })
      : null;
    if (result.error || !result.data) {
      const warning = document.createElement('p');
      warning.className = 'config-unavailable';
      warning.textContent = result.error ? ('读取失败：' + result.error) : '这个组件没有可用的配置表单。';
      panel.appendChild(warning);
    } else if (result.data.available !== true) {
      const warning = document.createElement('p');
      warning.className = 'config-unavailable';
      warning.textContent = result.data.reason || '这份配置只能用原文编辑。';
      panel.appendChild(warning);
    }
    const tabButton = button(result.tab.configTitle || result.tab.displayName || result.tab.dep, 'ghost config-tab', function () {
      selectTab(result.tab.dep);
    });
    tabButton.type = 'button';
    tabButton.setAttribute('role', 'tab');
    tabButton.dataset.dep = result.tab.dep;
    tabBar.appendChild(tabButton);
    byDep.set(result.tab.dep, {
      tab: result.tab,
      panel: panel,
      button: tabButton,
      data: result.data,
      controller: controller,
      statusText: ''
    });
  });

  function selectTab(dep) {
    const entry = byDep.get(dep) || byDep.values().next().value;
    if (!entry) return;
    active = entry;
    byDep.forEach(function (candidate) {
      const on = candidate === entry;
      candidate.panel.hidden = !on;
      candidate.button.classList.toggle('active', on);
      candidate.button.setAttribute('aria-selected', String(on));
    });
    status.textContent = entry.statusText || '';
    meta.hidden = Boolean(status.textContent) || !entry.data;
    meta.textContent = entry.data
      ? ('格式 ' + (entry.data.format || '-') + (entry.controller ? ' · ' + entry.controller.fieldCount() + ' 个字段' : ''))
      : '';
    save.disabled = !entry.controller || !entry.data || entry.data.available !== true;
  }
  function rememberStatus(entry, text) {
    entry.statusText = text || '';
    if (active === entry) {
      status.textContent = entry.statusText;
      meta.hidden = Boolean(entry.statusText);
    }
  }

  const raw = button('原文', 'ghost', function () {
    if (!active) return;
    const tab = active.tab;
    win.close();
    openComponentRawConfig(app, tab);
  });
  const cancel = button('取消', 'ghost', function () { win.close(); });
  const save = button('保存', '', async function () {
    if (!active || !active.controller || BUSY) return;
    save.disabled = true;
    const ok = await active.controller.save(function (text) { rememberStatus(active, text); });
    save.disabled = false;
    if (ok) {
      active.statusText = '';
      status.textContent = '';
      meta.hidden = false;
      toast('配置已保存，子插件实例将按新配置启动/切换', 'ok');
    }
  });
  win.foot.appendChild(meta);
  win.foot.appendChild(status);
  win.foot.appendChild(raw);
  win.foot.appendChild(cancel);
  win.foot.appendChild(save);
  selectTab(activeDep);
}

function mountCompositeConfigPanel(panel, app, data, target, say) {
  const schema = data.schema || {};
  const fields = Array.isArray(schema.fields) ? schema.fields : [];
  const state = {
    values: JSON.parse(JSON.stringify(data.values || {})),
    dirty: new Set(),
    arrayDirty: new Set(),
    arrayFields: {}
  };
  const readers = [];
  function flushReaders() {
    readers.forEach(function (reader) {
      if (!reader.dirty || !reader.field.editable) return;
      configSetAt(state.values, reader.path, reader.read());
    });
  }
  state.flush = flushReaders;
  const sections = document.createElement('div');
  sections.className = 'config-sections';
  panel.appendChild(sections);

  function renderAll() {
    const scrollTop = panel.scrollTop;
    sections.textContent = '';
    readers.length = 0;
    state.arrayFields = {};
    if (fields.length) {
      configRenderSections(sections, fields, readers, state, renderAll);
    } else {
      const empty = document.createElement('p');
      empty.className = 'muted';
      empty.style.margin = '2px 2px 0';
      empty.textContent = 'schema 没有声明可编辑字段；可以切到原文编辑。';
      sections.appendChild(empty);
    }
    panel.scrollTop = scrollTop;
  }
  renderAll();

  async function save(setStatus) {
    let first = null;
    const values = {};
    readers.forEach(function (reader) {
      reader.setError('');
      if (!reader.field.editable || !reader.dirty) return;
      const value = reader.read();
      const message = configValidate(reader.field, value);
      if (message) {
        reader.setError(message);
        if (!first) first = reader.control;
        return;
      }
      configSetAt(state.values, reader.path, value);
    });
    if (first) {
      setStatus('有字段需要修正');
      if (first.focus) first.focus();
      return false;
    }
    let arrayError = '';
    state.arrayDirty.forEach(function (key) {
      const path = JSON.parse(key);
      const field = state.arrayFields[key];
      const value = configValueAt(state.values, path);
      const list = Array.isArray(value) ? value : [];
      if (field && field.minItems !== undefined && list.length < field.minItems) {
        arrayError = '「' + (field.label || field.key) + '」至少需要 ' + field.minItems + ' 项';
        return;
      }
      if (field && field.maxItems !== undefined && list.length > field.maxItems) {
        arrayError = '「' + (field.label || field.key) + '」最多 ' + field.maxItems + ' 项';
        return;
      }
      configSetAt(values, path, list);
    });
    if (arrayError) {
      setStatus(arrayError);
      return false;
    }
    readers.forEach(function (reader) {
      if (!reader.dirty || !reader.field.editable || reader.inArray || reader.field.type === 'array') return;
      configSetAt(values, reader.path, reader.read());
    });
    lock(true);
    setStatus('保存中…');
    try {
      const response = await boundedFetch(target.formPath, {
        method: 'PUT',
        credentials: 'same-origin',
        headers: authHeaders({ 'Content-Type': 'application/json' }),
        body: JSON.stringify({ values: values })
      });
      if (!response.ok) {
        const body = await response.json().catch(function () { return {}; });
        const refusal = body.error || {};
        if (Array.isArray(refusal.fields)) {
          refusal.fields.forEach(function (issue) {
            const wanted = String(issue.key);
            const reader = readers.find(function (candidate) {
              return configPathText(candidate.path) === wanted;
            });
            if (reader) reader.setError(issue.message);
          });
        }
        throw new Error(refusal.message || ('HTTP ' + response.status));
      }
      state.dirty.clear();
      state.arrayDirty.clear();
      setStatus('');
      toast('已保存 ' + (target.component.configTitle || target.component.displayName || target.dep) + ' 配置', 'ok');
      return true;
    } catch (error) {
      setStatus(error.message);
      toast('保存失败：' + error.message, 'err');
      return false;
    } finally {
      lock(false);
    }
  }
  return {
    fieldCount: function () { return readers.length; },
    save: save
  };
}

function openComponentRawConfig(app, component) {
  if (BUSY) return;
  const target = appComponentConfigTarget(app, component);
  lock(true);
  boundedFetch(target.rawPath, {
    cache: 'no-store',
    credentials: 'same-origin',
    headers: authHeaders({ Accept: 'text/plain' })
  }).then(async function (response) {
    if (response.status === 404) throw new Error('该组件没有配置');
    if (!response.ok) throw new Error(await errorText(response));
    return response.text();
  }).then(function (text) {
    lock(false);
    const title = component.configTitle || component.displayName || component.dep;
    const win = openAppWindow(app, { form: true, label: ' 配置 · ' + title });
    win.body.classList.add('raw');
    const area = document.createElement('textarea');
    area.className = 'config-raw';
    area.value = text;
    win.body.appendChild(area);
    const cancel = button('取消', 'ghost', function () { win.close(); });
    const save = button('保存', '', function () {
      if (BUSY) return;
      lock(true);
      boundedFetch(target.rawPath, {
        method: 'PUT',
        credentials: 'same-origin',
        headers: authHeaders({ 'Content-Type': 'text/plain' }),
        body: area.value
      }).then(async function (response) {
        if (!response.ok) throw new Error(await errorText(response));
        win.close();
        toast('配置已保存，子插件实例将按新配置启动/切换', 'ok');
      }).catch(function (error) {
        toast('保存失败：' + error.message, 'err');
      }).finally(function () { lock(false); });
    });
    win.foot.appendChild(cancel);
    win.foot.appendChild(save);
  }).catch(function (error) {
    lock(false);
    toast('读取配置失败：' + error.message, 'err');
  });
}

async function openComponentUI(app, component) {
  if (BUSY) return;
  if (!(await ensureStarted(app))) return;
  if (BUSY) return;
  lock(true);
  try {
    const body = await api('/api/v1/apps/' + encodeURIComponent(app.id) + '/components/' + encodeURIComponent(component.dep) + '/ui-token', { method: 'POST' });
    showPluginWindow({
      id: app.id + ':' + component.dep,
      displayName: (component.displayName || component.dep) + ' · ' + (app.displayName || app.id),
      icon: app.icon,
      version: component.version
    }, body.url);
  } catch (error) {
    toast('打开失败：' + error.message, 'err');
  } finally {
    lock(false);
  }
}

function openComponentLogs(appId, dep, name) {
  loadLogs({ kind: 'component', app: appId, dep: dep, id: name || dep });
}

function openLogs(id) {
  loadLogs({ kind: 'plugin', id: id });
}

function openDaemonLogs() {
  closeMore();
  loadLogs({ kind: 'daemon' });
}

function openFlowLogs() {
  loadLogs({ kind: 'flow' });
}

function logName(target) {
  if (target.kind === 'daemon') return 'svcd';
  if (target.kind === 'flow') return '编排';
  if (target.kind === 'component') return target.id || target.dep;
  return target.id;
}

function logUrl(target) {
  if (target.kind === 'daemon') return '/api/v1/logs';
  if (target.kind === 'flow') return '/api/v1/flows/logs';
  if (target.kind === 'component') {
    return '/api/v1/apps/' + encodeURIComponent(target.app) + '/components/' + encodeURIComponent(target.dep) + '/logs';
  }
  return '/api/v1/logs/' + encodeURIComponent(target.id);
}

function loadLogs(target) {
  if (BUSY) return;
  lock(true);
  boundedFetch(logUrl(target) + '?lines=200', { credentials: 'same-origin', headers: authHeaders() }).then(async function (response) {
    if (response.status === 404) throw new Error('还没有日志');
    if (!response.ok) throw new Error(await errorText(response));
    return response.text();
  }).then(function (text) {
    lock(false);
    showLogsModal(target, text);
  }).catch(function (error) {
    lock(false);
    toast('读取日志失败：' + error.message, 'err');
  });
}

function showLogsModal(target, text) {
  const modal = document.createElement('div');
  modal.className = 'modal';
  const panel = document.createElement('div');
  panel.className = 'panel';
  const head = document.createElement('div');
  head.className = 'row';
  const title = document.createElement('h1');
  title.style.fontSize = '16px';
  title.style.margin = '0';
  title.style.flex = '1';
  title.textContent = '日志：' + logName(target);
  const auto = document.createElement('label');
  auto.className = 'check';
  const check = document.createElement('input');
  check.type = 'checkbox';
  auto.appendChild(check);
  auto.appendChild(document.createTextNode('自动刷新（3s）'));
  const levelLabel = document.createElement('label');
  levelLabel.className = 'check';
  levelLabel.appendChild(document.createTextNode('级别'));
  const levelSelect = document.createElement('select');
  [['', '全部'], ['error', 'ERROR'], ['warn', 'WARN+'], ['info', 'INFO+'], ['debug', 'DEBUG+'], ['trace', 'TRACE']].forEach(function (option) {
    const item = document.createElement('option');
    item.value = option[0];
    item.textContent = option[1];
    levelSelect.appendChild(item);
  });
  levelLabel.appendChild(levelSelect);
  head.appendChild(title);
  head.appendChild(auto);
  head.appendChild(levelLabel);
  const hint = document.createElement('p');
  hint.className = 'muted';
  hint.textContent = '最近 200 行。';
  const pre = document.createElement('pre');
  pre.className = 'logs';
  pre.tabIndex = 0;
  pre.setAttribute('aria-label', '日志内容');
  pre.textContent = text;
  const actions = document.createElement('div');
  actions.className = 'row';
  actions.style.justifyContent = 'flex-end';
  actions.style.marginTop = '12px';

  let timer = null;
  let level = '';
  function currentUrl() {
    return logUrl(target) + '?lines=200' + (level ? '&level=' + encodeURIComponent(level) : '');
  }
  function stop() {
    if (timer) { clearInterval(timer); timer = null; }
  }
  async function refresh() {
    try {
      const response = await boundedFetch(currentUrl(), { credentials: 'same-origin', headers: authHeaders() });
      if (response.status === 401) { stop(); showLogin(); return; }
      if (response.status === 404) { pre.textContent = '还没有日志'; return; }
      if (!response.ok) throw new Error(await errorText(response));
      const next = await response.text();
      const atBottom = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 4;
      pre.textContent = next;
      if (atBottom) pre.scrollTop = pre.scrollHeight;
    } catch (_) {
      // Keep the last good snapshot; the next tick retries.
    }
  }
  function close() { stop(); modal.remove(); }
  levelSelect.onchange = function () {
    level = levelSelect.value;
    refresh();
  };
  check.onchange = function () {
    stop();
    if (check.checked) {
      refresh();
      timer = setInterval(refresh, 3000);
    }
  };
  modal.onclick = function (event) { if (event.target === modal) close(); };
  // Two-step clear: the first click asks, the second one deletes. A log is
  // cheap to lose but expensive to explain away, so no one-click path exists.
  let confirming = false;
  const clear = button('清空', 'ghost', function () {
    if (!confirming) {
      confirming = true;
      clear.textContent = '确认清空？';
      clear.classList.remove('ghost');
      clear.classList.add('danger');
      return;
    }
    confirming = false;
    clear.disabled = true;
    clear.textContent = '清空';
    clear.classList.remove('danger');
    clear.classList.add('ghost');
    boundedFetch(logUrl(target), { method: 'DELETE', credentials: 'same-origin', headers: authHeaders() })
      .then(async function (response) {
        if (response.status === 404) throw new Error('没有可清空的日志');
        if (!response.ok) throw new Error(await errorText(response));
        toast('日志已清空', 'ok');
        refresh();
      })
      .catch(function (error) { toast('清空失败：' + error.message, 'err'); })
      .finally(function () { clear.disabled = false; });
  });
  actions.appendChild(clear);
  actions.appendChild(button('关闭', 'ghost', close));
  panel.appendChild(head);
  panel.appendChild(hint);
  panel.appendChild(pre);
  panel.appendChild(actions);
  modal.appendChild(panel);
  // Ctrl+A inside the focused log selects the log, not the whole page; arrow
  // keys and PageUp/PageDown scroll it without reaching for the mouse.
  pre.addEventListener('keydown', function (event) {
    if (event.key !== 'a' || event.shiftKey || event.altKey) return;
    if (!event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    const selection = window.getSelection();
    if (!selection) return;
    const range = document.createRange();
    range.selectNodeContents(pre);
    selection.removeAllRanges();
    selection.addRange(range);
  });
  // Clicking the chrome hands the focus back to the log; the header controls
  // keep theirs.
  panel.addEventListener('click', function (event) {
    if (event.target.closest('button, select, input, label, a')) return;
    pre.focus({ preventScroll: true });
  });
  document.body.appendChild(modal);
  pre.focus({ preventScroll: true });
  pre.scrollTop = pre.scrollHeight;
}

