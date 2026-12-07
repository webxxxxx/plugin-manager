// ---- 编排 page (#501) ----------------------------------------------------
// Two pages share the shell: the plugin list and the orchestration table. The
// 编排 tab is hidden until the daemon answers GET /api/v1/flows — a build
// without the orchestrate feature keeps the route and answers 404, and a page
// nobody can use must not be offered. Every value here comes from the control
// plane (the roster plus the run records); nothing is invented to fill a card.
let PAGE = 'plugins';
// 页签记在地址栏 hash 里（#flows）：刷新和复制链接都回到同一页；手改地址
// 等 hash 变化也按同一规则切换。插件页是默认页，不带 hash，地址栏保持干净。
const FLOW_PAGE_HASH = '#flows';
let FLOW_AVAILABLE = null;
let FLOW_ROSTER = [];
let FLOW_RUNS = [];
// 上一份编排快照的 key；相同的快照不重渲染（#561）。
let FLOWS_SNAPSHOT = null;
let FLOW_LOADED = false;
let FLOW_LOADING = false;
let FLOW_ERROR = null;
let FLOW_QUERY = '';
let RUN_DIALOG = null;
let RUN_TIMER = null;
let FLOW_EVENTS = null;
var FLOW_EVENTS_LIVE = false;
let FLOW_EVENTS_RETRY = null;
let FLOW_EVENTS_ATTEMPT = 0;
let RUN_HISTORY = null;
let HISTORY_RUNS = null;
const RUN_TAG = { queued:'warn', running:'info', paused:'warn', succeeded:'on', partial:'warn', failed:'bad', cancelled:'off' };
const STEP_DOT = { succeeded:'ok', failed:'bad', running:'warn', pending:'off', skipped:'off', cancelled:'off', interrupted:'warn' };
const STEP_TAG = { succeeded:'on', failed:'bad', running:'warn', pending:'off', skipped:'off', cancelled:'off', interrupted:'warn' };
// The record keeps the wire states in English; the console speaks Chinese.
const RUN_STATE_TEXT = {
  queued: '排队中', running: '运行中', paused: '等待审批', succeeded: '成功', partial: '部分成功', failed: '失败', cancelled: '已取消'
};
const STEP_STATE_TEXT = {
  succeeded: '成功', failed: '失败', running: '运行中', pending: '等待', skipped: '跳过', cancelled: '已取消',
  interrupted: '中断'
};
const STEP_RETRY_ICON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36"/><path d="M21 3v6h-6"/></svg>';

function flowEl(tag, className, text) {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (text !== undefined && text !== null) el.textContent = text;
  return el;
}

function flowTag(text, kind) {
  return flowEl('span', 'tag ' + (kind || 'off'), text);
}

function flowTime(iso) {
  if (!iso) return '--';
  const date = new Date(iso);
  if (isNaN(date.getTime())) return '--';
  return date.toLocaleTimeString([], { hour12: false }) + '.' + String(date.getMilliseconds()).padStart(3, '0');
}

function flowAgo(iso) {
  if (!iso) return '';
  const date = new Date(iso);
  if (isNaN(date.getTime())) return '';
  const seconds = Math.max(0, Math.round((Date.now() - date.getTime()) / 1000));
  if (seconds < 5) return '刚刚';
  if (seconds < 60) return seconds + ' 秒前';
  if (seconds < 3600) return Math.round(seconds / 60) + ' 分钟前';
  if (seconds < 86400) return Math.round(seconds / 3600) + ' 小时前';
  return Math.round(seconds / 86400) + ' 天前';
}

function flowDuration(run) {
  if (!run || !run.started_at) return '--';
  const start = new Date(run.started_at).getTime();
  const end = run.finished_at ? new Date(run.finished_at).getTime() : Date.now();
  if (isNaN(start) || isNaN(end) || end < start) return '--';
  const ms = end - start;
  return ms < 1000 ? ms + 'ms' : (ms / 1000).toFixed(1) + 's';
}

function flowById(id) {
  return (FLOW_ROSTER || []).filter(function (flow) { return flow.id === id; })[0] || null;
}

function runsForFlow(id) {
  return (FLOW_RUNS || []).filter(function (run) { return run.flow === id; })
    .sort(function (left, right) { return String(right.queued_at).localeCompare(String(left.queued_at)); });
}

// 事件流里的 runs 只含每流最新 + 活跃；历史弹框自己拉全量，不能互相覆盖。
function historyRunsForFlow(id) {
  return (HISTORY_RUNS || FLOW_RUNS || []).filter(function (run) { return run.flow === id; })
    .sort(function (left, right) { return String(right.queued_at).localeCompare(String(left.queued_at)); });
}

function latestRun(id) {
  return runsForFlow(id)[0] || null;
}

function triggerLabel(trigger) {
  if (!trigger) return '--';
  if (trigger.kind === 'timer') return '定时 · ' + trigger.schedule;
  if (trigger.kind === 'manual') return '手动' + (trigger.source && trigger.source !== 'manual' ? ' · ' + trigger.source : '');
  if (trigger.kind === 'capability') return '能力调用' + (trigger.call ? ' #' + trigger.call : '');
  return String(trigger.kind || '--');
}

// `partial` is a record flag, not a persisted state: the entrance step
// succeeded while other steps failed or were skipped. Showing the green
// `succeeded` badge first would read as a clean run, so the display state
// promotes `partial` over it (#536).
function runDisplayState(run) {
  if (!run) return '';
  return run.partial && run.state === 'succeeded' ? 'partial' : run.state;
}

function runFailures(run) {
  const steps = (run && run.steps) || [];
  if (steps.length) {
    return {
      failed: steps.filter(function (step) { return step.state === 'failed'; }).length,
      skipped: steps.filter(function (step) { return step.state === 'skipped'; }).length
    };
  }
  // 事件流里的 run 是摘要，只带 failed_steps / skipped_steps 计数。
  return {
    failed: (run && run.failed_steps) || 0,
    skipped: (run && run.skipped_steps) || 0
  };
}

function runStateTag(run) {
  const state = runDisplayState(run);
  const text = state === 'paused' && run.pause_reason === 'manual'
    ? '已暂停'
    : (RUN_STATE_TEXT[state] || state);
  const tag = flowTag(text, RUN_TAG[state] || 'off');
  if (state === 'partial') {
    const counts = runFailures(run);
    tag.title = '入口步骤成功，另有 ' + counts.failed + ' 个步骤失败、' + counts.skipped + ' 个跳过';
  }
  return tag;
}

function probeOrchestration() {
  if (FLOW_AVAILABLE !== null) return Promise.resolve(FLOW_AVAILABLE);
  return boundedFetch('/api/v1/flows', { credentials: 'same-origin', headers: authHeaders() }).then(function (response) {
    if (response.status === 404) {
      FLOW_AVAILABLE = false;
      renderTopbar();
      return false;
    }
    FLOW_AVAILABLE = true;
    if (!response.ok) { renderTopbar(); return true; }
    return response.json().then(function (data) {
      // The roster is enough to show the tab and its count; the runs load with
      // the page, so the probe must not mark the page as loaded.
      FLOW_ROSTER = data.flows || [];
      renderTopbar();
      return true;
    });
  }).catch(function () {
    // The console itself is broken when the daemon is unreachable; keeping the
    // tab lets the page show the load error instead of an empty shell.
    FLOW_AVAILABLE = true;
    renderTopbar();
    return true;
  });
}

function renderTopbar() {
  const bar = $('topbar');
  if (!bar) return;
  bar.hidden = FLOW_AVAILABLE !== true;
  $('pagePluginsCount').textContent = String((LAST_PLUGINS || []).length);
  $('pageFlowsCount').textContent = String((FLOW_ROSTER || []).length);
  const flows = PAGE === 'flows';
  $('pagePlugins').classList.toggle('active', !flows);
  $('pageFlows').classList.toggle('active', flows);
  $('pagePlugins').setAttribute('aria-selected', String(!flows));
  $('pageFlows').setAttribute('aria-selected', String(flows));
}

// 只有 #flows 和空 hash 是页签；其它锚点留给浏览器，不抢。
function pageFromLocation() {
  if (location.hash === FLOW_PAGE_HASH) return 'flows';
  if (location.hash) return null;
  return 'plugins';
}

// replaceState 不新增历史条目：页签切换不算导航，刷新/复制地址能回到同一页。
function rememberPage(page) {
  const hash = page === 'flows' ? FLOW_PAGE_HASH : '';
  if (location.hash === hash) return;
  const url = location.pathname + location.search + hash;
  try {
    history.replaceState(null, '', url);
  } catch (_) {
    // file:// 预览可能拒绝 replaceState；退化成改 hash，刷新一样能回来。
    try { location.hash = hash; } catch (_) {}
  }
}

// 启动探针确认能力后、hashchange 时都用地址栏对齐当前页签。
function applyPageLocation() {
  const page = pageFromLocation();
  if (!page || page === PAGE) return;
  if (page === 'flows') {
    if (FLOW_AVAILABLE === false) {
      // 没有编排能力的构建不保留一个打不开的 #flows。
      rememberPage('plugins');
      return;
    }
    // 探针还没回来：先不动，等 probeOrchestration().then(applyPageLocation)。
    if (FLOW_AVAILABLE !== true) return;
  }
  setPage(page);
}

function setPage(page) {
  if (page === 'flows' && FLOW_AVAILABLE !== true) return;
  PAGE = page;
  rememberPage(page);
  $('pluginPage').classList.toggle('hidden', page !== 'plugins');
  $('flowPage').classList.toggle('hidden', page !== 'flows');
  renderTopbar();
  if (page === 'flows') {
    connectFlowEvents();
    if (!FLOW_LOADED) refreshFlows();
    else renderFlows();
  }
}

function refreshFlows() {
  if (FLOW_LOADING) return Promise.resolve();
  FLOW_LOADING = true;
  const button = $('flowRefresh');
  if (button) {
    button.disabled = true;
    button.classList.add('busy');
  }
  return Promise.all([
    api('/api/v1/flows'),
    api('/api/v1/runs')
  ]).then(function (result) {
    FLOW_ROSTER = result[0].flows || [];
    FLOW_RUNS = result[1].runs || [];
    FLOW_LOADED = true;
    FLOW_ERROR = null;
    renderFlows();
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') {
      FLOW_ERROR = error.message;
      renderFlows();
    }
  }).finally(function () {
    FLOW_LOADING = false;
    if (button) {
      button.disabled = false;
      button.classList.remove('busy');
    }
  });
}

// #558：事件流推来的是整个列表快照；只覆盖数据源，不重建打开中的弹框。
// #561：内容没变的快照不重渲染；整表重建会把行按钮的点击吞掉。
function applyFlowsSnapshot(flows, runs) {
  const key = JSON.stringify([flows || [], runs || []]);
  if (key === FLOWS_SNAPSHOT) return;
  FLOWS_SNAPSHOT = key;
  FLOW_ROSTER = flows || [];
  FLOW_RUNS = runs || [];
  FLOW_LOADED = true;
  FLOW_ERROR = null;
  if (PAGE === 'flows') renderFlows();
  if (RUN_HISTORY) {
    // 快照只带每流最新 + 活跃；已经拉到的历史不能被它缩掉，按 id 合并。
    const byId = {};
    (HISTORY_RUNS || []).forEach(function (run) { byId[run.id] = run; });
    (runs || []).forEach(function (run) { byId[run.id] = run; });
    HISTORY_RUNS = Object.keys(byId).map(function (id) { return byId[id]; });
    renderRunHistory();
  }
}

function renderFlows() {
  if (!$('flowRows')) return;
  const all = FLOW_ROSTER || [];
  const query = FLOW_QUERY.trim().toLowerCase();
  const flows = query ? all.filter(flowMatches) : all;
  $('flowError').hidden = !FLOW_ERROR;
  $('flowError').textContent = FLOW_ERROR ? '加载编排失败：' + FLOW_ERROR : '';
  $('flowCount').textContent = String(flows.length);
  $('flowCount').hidden = flows.length === 0;
  const running = flows.filter(function (flow) { return flow.state === 'running'; }).length;
  $('flowSummary').textContent = all.length === 0 ? ''
    : (query ? flows.length + '/' + all.length + ' · ' : '') + running + ' 个运行中';
  const rows = $('flowRows');
  rows.textContent = '';
  flows.forEach(function (flow) { rows.appendChild(flowRow(flow)); });
  const emptyTitle = $('flowEmpty').querySelector('.empty-title');
  const emptyHint = $('flowEmpty').querySelector('.muted');
  if (all.length && !flows.length) {
    emptyTitle.textContent = '没有匹配的流';
    emptyHint.textContent = '换个关键词，或清空搜索。';
  } else {
    emptyTitle.textContent = '还没有编排流';
    emptyHint.textContent = '在 data/flows 里加一条 flow 定义，reload 之后就会出现在这里。';
  }
  $('flowEmpty').classList.toggle('hidden', flows.length > 0);
  $('flowTableWrap').classList.toggle('hidden', flows.length === 0);
  renderTopbar();
}

function flowMatches(flow) {
  const query = FLOW_QUERY.trim().toLowerCase();
  if (!query) return true;
  const triggers = (flow.declared_triggers || []).map(function (trigger) {
    return trigger.id + ' ' + trigger.kind;
  }).join(' ');
  return (flow.id + ' ' + (flow.desc || '') + ' ' + triggers).toLowerCase().indexOf(query) >= 0;
}

function setFlowQuery(value) {
  FLOW_QUERY = value || '';
  renderFlows();
}

function toggleFlowAdd(event) {
  if (event) event.stopPropagation();
  const menu = $('flowAddMenu');
  const open = menu.classList.contains('hidden');
  menu.classList.toggle('hidden', !open);
  $('flowAdd').setAttribute('aria-expanded', String(open));
}

function closeFlowAdd() {
  const menu = $('flowAddMenu');
  if (!menu || menu.classList.contains('hidden')) return;
  menu.classList.add('hidden');
  $('flowAdd').setAttribute('aria-expanded', 'false');
}

function pickFlowFile() {
  closeFlowAdd();
  if (BUSY) return;
  $('flowFile').click();
}

function openFlowCompose() {
  closeFlowAdd();
  if (BUSY) return;
  showDefinitionEditor('', flowDefinitionTemplate(), null, true);
}

function uploadFlowFile(file) {
  if (!file) return;
  if (file.size > 1024 * 1024) {
    toast('流定义文件不能超过 1 MB', 'err');
    return;
  }
  const reader = new FileReader();
  reader.onload = function () {
    let definition;
    try {
      definition = JSON.parse(String(reader.result));
    } catch (error) {
      toast('JSON 解析失败：' + error.message, 'err');
      return;
    }
    if (!definition || typeof definition !== 'object' || Array.isArray(definition)) {
      toast('流定义必须是一个 JSON 对象', 'err');
      return;
    }
    const id = definition.id;
    if (typeof id !== 'string' || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) {
      toast('流定义缺少合法 id', 'err');
      return;
    }
    const save = function () { saveUploadedFlow(id, definition); };
    if (flowById(id)) {
      confirmAction({
        title: '替换流定义',
        message: '已存在流「' + id + '」，用上传的定义替换它？',
        confirmLabel: '替换'
      }).then(function (ok) { if (ok) save(); });
    } else {
      save();
    }
  };
  reader.onerror = function () { toast('读取文件失败', 'err'); };
  reader.readAsText(file, 'utf-8');
}

function saveUploadedFlow(id, definition) {
  lock(true);
  api(flowDefinitionUrl(id)).then(function (record) {
    return record.revision || '';
  }).catch(function (error) {
    if (error.status === 404) return '';
    throw error;
  }).then(function (revision) {
    return putFlowDefinition(id, definition, revision);
  }).then(function (result) {
    toast('已' + (result && result.replaced ? '更新' : '上传') + '流定义 ' + id, 'ok');
    FLOW_QUERY = '';
    if ($('flowQuery')) $('flowQuery').value = '';
    return refreshFlows();
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') toast('上传失败：' + error.message, 'err');
  }).finally(function () {
    lock(false);
  });
}

// 流生命周期只有一个判断：状态格和新加的暂停/恢复都要按同一个 state 决定
// 动作、文案和图标，避免两个入口各叫一套。
function flowLifecycle(flow) {
  const running = flow.state === 'running';
  return {
    running: running,
    kind: running ? 'stop' : 'start',
    label: running ? '暂停' : '恢复',
    icon: running ? 'pause' : 'resume'
  };
}

// 操作列的暂停/恢复是 run 级动作：只有运行中的 run 能暂停，只有被操作员
// 手动暂停的 run 能继续。gate/interrupted 的 paused 走各自审批/恢复入口。
function runLifecycle(run) {
  if (!run) return null;
  if (run.state === 'running') {
    return { kind: 'pause', label: '暂停', icon: 'pause' };
  }
  if (run.state === 'paused' && run.pause_reason === 'manual') {
    return { kind: 'continue', label: '恢复', icon: 'resume' };
  }
  return null;
}

// 操作列按整个 flow 的活跃 run 决定：有 running 就暂停全部，只有手动暂停的
// 才给继续；单个 run 的入口在运行记录里。
function flowRunAction(flowId) {
  const runs = (FLOW_RUNS || []).filter(function (run) { return run.flow === flowId; });
  const running = runs.filter(function (run) { return run.state === 'running'; });
  if (running.length) {
    return { kind: 'pause', label: '暂停', icon: 'pause', ids: running.map(function (run) { return run.id; }) };
  }
  const manual = runs.filter(function (run) {
    return run.state === 'paused' && run.pause_reason === 'manual';
  });
  if (manual.length) {
    return { kind: 'continue', label: '恢复', icon: 'resume', ids: manual.map(function (run) { return run.id; }) };
  }
  return null;
}

function flowRow(flow) {
  const tr = flowEl('tr');
  const lifecycle = flowLifecycle(flow);
  const running = lifecycle.running;

  const name = flowEl('td', 'flow-cell');
  const nameButton = flowEl('button', 'flow-name', flow.id);
  nameButton.type = 'button';
  nameButton.title = '打开节点编辑器';
  nameButton.onclick = function () { openFlowEditor(flow.id); };
  name.appendChild(nameButton);
  if (flow.desc) name.appendChild(flowEl('div', 'flow-desc', flow.desc));

  const status = flowEl('td');
  const tags = flowEl('div', 'flow-tags');
  // Start/stop belongs to the flow row (#485): the composite service keeps its
  // lifecycle here, and the plugin list never mixes flows in with plugins.
  const stateTag = flowTag(STATE_TEXT[flow.state] || flow.state, flow.state === 'running' ? 'on' : 'off');
  stateTag.classList.add('click');
  stateTag.title = running ? '点击暂停' : '点击恢复';
  stateTag.onclick = function () { actFlow(flow.id, lifecycle.kind); };
  tags.appendChild(stateTag);
  const enabledTag = flowTag(flow.enabled ? '已启用' : '已停用', flow.enabled ? 'on' : 'off');
  enabledTag.classList.add('click');
  enabledTag.title = flow.enabled ? '点击停用（不再随 daemon 启动）' : '点击启用（随 daemon 启动）';
  enabledTag.onclick = function () { actFlow(flow.id, flow.enabled ? 'disable' : 'enable'); };
  tags.appendChild(enabledTag);
  status.appendChild(tags);

  // The cell stays a real td so `vertical-align:middle` centers the strip; the
  // flex container handles the chips and the add button (#542).
  const triggers = flowEl('td');
  const triggerList = flowEl('div', 'flow-triggers');
  // A stopped flow has no armed triggers, but its definition still declares
  // them; the declared list is what the editor opens, so show that (#536).
  const declared = Array.isArray(flow.declared_triggers) ? flow.declared_triggers : (flow.triggers || []);
  const armed = {};
  (flow.triggers || []).forEach(function (entry) { armed[entry.id] = entry; });
  declared.forEach(function (entry) {
    const chip = flowEl('button', 'trig', entry.kind + ' · ' + entry.id);
    chip.type = 'button';
    const next = armed[entry.id] && armed[entry.id].next_at;
    chip.title = '点击修改触发器 ' + entry.id + (next ? ' · 下次 ' + flowTime(next) : '');
    chip.onclick = function () { openTriggerEditor(flow.id, entry.id); };
    triggerList.appendChild(chip);
  });
  const addTrigger = flowEl('button', 'trig-add', '+ 触发器');
  addTrigger.type = 'button';
  addTrigger.title = '添加触发器';
  addTrigger.onclick = function () { openTriggerEditor(flow.id, null); };
  triggerList.appendChild(addTrigger);
  triggers.appendChild(triggerList);

  const last = flowEl('td');
  const run = latestRun(flow.id);
  const line = flowEl('div', 'flow-run');
  // 状态徽标和时间各占一格：徽标宽度固定，时间数字等宽，四行才对得齐。
  const runState = flowEl('span', 'flow-run-state');
  if (run) runState.appendChild(runStateTag(run));
  line.appendChild(runState);
  line.appendChild(flowEl('span', 'flow-run-detail muted',
    run ? flowDuration(run) + ' · ' + flowAgo(run.finished_at || run.queued_at) : '还没有运行'));
  last.appendChild(line);

  const actions = flowEl('td');
  const box = flowEl('div', 'flow-actions');
  box.appendChild(rowActionButton({
    icon: 'play',
    label: '执行一次 ' + flow.id,
    title: '执行一次',
    run: function () { openTrigger(flow.id); }
  }));
  box.appendChild(rowActionButton({
    icon: 'edit',
    label: '编辑 ' + flow.id,
    title: '查看并编辑流定义',
    run: function () { openDefinition(flow.id); }
  }));
  const runAction = flowRunAction(flow.id);
  if (runAction) {
    box.appendChild(rowActionButton({
      icon: runAction.icon,
      label: runAction.label + ' ' + flow.id,
      title: runAction.kind === 'pause' ? '暂停该流的全部运行（已派发的步骤继续收尾）' : '继续该流手动暂停的运行',
      run: function () { actRuns(runAction.ids, runAction.kind); }
    }));
  }
  box.appendChild(rowActionButton({
    icon: 'history',
    label: '运行记录 ' + flow.id,
    title: '运行记录',
    run: function () { openRunHistory(flow.id); }
  }));
  box.appendChild(rowActionButton({
    icon: 'remove',
    danger: true,
    label: '删除 ' + flow.id,
    title: '删除',
    run: function () { deleteFlow(flow); }
  }));
  actions.appendChild(box);

  tr.appendChild(name);
  tr.appendChild(status);
  tr.appendChild(triggers);
  tr.appendChild(last);
  tr.appendChild(actions);
  return tr;
}

function actFlow(id, kind) {
  if (BUSY) return;
  lock(true);
  const label = kind === 'start' ? '恢复' : kind === 'stop' ? '暂停' : kind === 'enable' ? '启用' : '停用';
  api('/api/v1/services/' + encodeURIComponent(id) + '/' + kind, { method: 'POST' }).then(function () {
    toast(label + ' ' + id + ' 成功', 'ok');
  }).catch(function (error) {
    toast(label + ' ' + id + ' 失败：' + error.message, 'err');
  }).finally(function () {
    lock(false);
    refreshFlows();
  });
}

function actRuns(ids, kind) {
  if (!ids || !ids.length) return;
  Promise.all(ids.map(function (id) {
    return api('/api/v1/runs/' + encodeURIComponent(id) + '/' + kind, { method: 'POST' });
  })).then(function () {
    toast((kind === 'pause' ? '暂停' : '恢复') + ' ' + ids.length + ' 条运行成功', 'ok');
  }).catch(function (error) {
    toast((kind === 'pause' ? '暂停' : '恢复') + '运行失败：' + error.message, 'err');
  }).finally(function () {
    refreshFlows();
  });
}

function actRun(id, kind) {
  if (BUSY) return;
  lock(true);
  const label = kind === 'pause' ? '暂停' : '恢复';
  api('/api/v1/runs/' + encodeURIComponent(id) + '/' + kind, { method: 'POST' })
    .then(function () {
      toast(label + ' ' + id + ' 成功', 'ok');
    })
    .catch(function (error) {
      toast(label + ' ' + id + ' 失败：' + error.message, 'err');
    })
    .finally(function () {
      lock(false);
      refreshFlows();
      if (RUN_HISTORY) {
        api('/api/v1/runs').then(function (data) {
          FLOW_RUNS = data.runs || [];
          HISTORY_RUNS = data.runs || [];
          renderRunHistory();
        }).catch(function () {});
      }
    });
}

function deleteFlow(flow) {
  if (BUSY) return;
  confirmAction({
    title: '删除流',
    message: '删除 ' + flow.id + ' 的定义文件？正在运行的 run 会被取消，且不可恢复。',
    confirmLabel: '删除'
  }).then(function (ok) {
    if (!ok) return;
    lock(true);
    return api('/api/v1/flows/' + encodeURIComponent(flow.id) + '?force=1', { method: 'DELETE' })
      .then(function () {
        toast('已删除 ' + flow.id, 'ok');
        return refreshFlows();
      })
      .catch(function (error) {
        if (String(error.message) !== '需要登录') toast('删除失败：' + error.message, 'err');
      })
      .finally(function () {
        lock(false);
      });
  });
}

function flowDefinitionUrl(id) {
  return '/api/v1/flows/' + encodeURIComponent(id) + '/definition';
}

// 所有 flow 定义写入都走这里：有 revision 就带 If-Match，新建/CLI 风格可省略。
function putFlowDefinition(id, definition, revision) {
  const headers = { 'Content-Type': 'application/json' };
  if (revision) headers['If-Match'] = revision;
  return api(flowDefinitionUrl(id), {
    method: 'PUT',
    headers: headers,
    body: JSON.stringify(definition)
  });
}

function openDefinition(flowId) {
  api(flowDefinitionUrl(flowId)).then(function (record) {
    showDefinitionEditor(flowId, record.definition, record.file, false, record.revision || '');
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') toast('流定义加载失败：' + error.message, 'err');
  });
}

function flowDefinitionTemplate() {
  return {
    schema: 1,
    id: '',
    version: '1.0.0',
    desc: '',
    flow: {
      steps: [{ id: 'health', target: 'svc.health', timeout: 10 }],
      capability: {
        name: 'run',
        output: 'health',
        effect: 'read',
        idempotent: true
      }
    }
  };
}

function showDefinitionEditor(flowId, definition, file, isNew, revision) {
  const dialog = openDialog({
    className: 'flow-definition-dialog',
    title: isNew ? '添加流定义' : '流定义 · ' + flowId,
    hint: isNew
      ? '填写 id 后保存；新建会写入 data/flows/<id>.json 并 reload。'
      : '保存后立即 reload；正在运行的流会改用新定义。' + (file ? ' 文件：' + file : ''),
    width: 'min(780px, 94vw)'
  });
  const source = document.createElement('textarea');
  source.className = 'flow-source';
  source.spellcheck = false;
  source.value = JSON.stringify(definition, null, 2);
  dialog.body.appendChild(source);
  const errorBox = flowEl('p', 'dialog-error');
  errorBox.hidden = true;
  dialog.body.appendChild(errorBox);
  const cancel = button('取消', 'ghost', function () { dialog.close(); });
  const format = button('格式化', 'ghost', function () {
    errorBox.hidden = true;
    try {
      source.value = JSON.stringify(JSON.parse(source.value), null, 2);
    } catch (error) {
      errorBox.textContent = 'JSON 解析失败：' + error.message;
      errorBox.hidden = false;
    }
  });
  const save = button('保存', '', null);
  save.onclick = function () {
    errorBox.hidden = true;
    let parsed;
    try {
      parsed = JSON.parse(source.value);
    } catch (error) {
      errorBox.textContent = 'JSON 解析失败：' + error.message;
      errorBox.hidden = false;
      return;
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      errorBox.textContent = '流定义必须是一个 JSON 对象';
      errorBox.hidden = false;
      return;
    }
    if (typeof parsed.id !== 'string' || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(parsed.id)) {
      errorBox.textContent = '定义里的 id 只能是小写字母、数字、_ 或 -，1–64 位';
      errorBox.hidden = false;
      return;
    }
    if (!isNew && parsed.id !== flowId) {
      errorBox.textContent = '定义里的 id 必须是 ' + flowId;
      errorBox.hidden = false;
      return;
    }
    const targetId = parsed.id;
    const write = function (ifMatch) {
      save.disabled = true;
      cancel.disabled = true;
      format.disabled = true;
      putFlowDefinition(targetId, parsed, ifMatch).then(function () {
        toast((isNew ? '已添加' : '已保存') + '流定义 ' + targetId, 'ok');
        dialog.close();
        if (isNew) {
          FLOW_QUERY = '';
          if ($('flowQuery')) $('flowQuery').value = '';
        }
        refreshFlows();
      }).catch(function (error) {
        if (String(error.message) === '需要登录') return;
        errorBox.textContent = '保存失败：' + error.message;
        errorBox.hidden = false;
        save.disabled = false;
        cancel.disabled = false;
        format.disabled = false;
      });
    };
    if (isNew && flowById(targetId)) {
      confirmAction({
        title: '替换流定义',
        message: '已存在流「' + targetId + '」，用这份定义替换它？',
        confirmLabel: '替换'
      }).then(function (ok) {
        if (!ok) return;
        // 走“新建”入口但 id 已存在：先取 revision，再按替换发送 If-Match，
        // 否则服务端会用 409 拒绝这次静默覆盖。
        api(flowDefinitionUrl(targetId)).then(function (record) {
          write(record.revision || '');
        }).catch(function (error) {
          if (String(error.message) === '需要登录') return;
          errorBox.textContent = '读取现有 revision 失败：' + error.message;
          errorBox.hidden = false;
          save.disabled = false;
          cancel.disabled = false;
          format.disabled = false;
        });
      });
    } else {
      write(isNew ? '' : revision);
    }
  };
  dialog.actions.appendChild(format);
  dialog.actions.appendChild(cancel);
  dialog.actions.appendChild(save);
}

function triggerFieldLabel(text, control) {
  const label = flowEl('label');
  label.appendChild(flowEl('span', '', text));
  label.appendChild(control);
  return label;
}

function openTriggerEditor(flowId, triggerId) {
  api(flowDefinitionUrl(flowId)).then(function (record) {
    const definition = record.definition || {};
    const flow = definition.flow || {};
    const list = Array.isArray(flow.triggers) ? flow.triggers.slice() : [];
    const index = triggerId === null ? -1 : list.findIndex(function (item) { return item.id === triggerId; });
    if (triggerId !== null && index < 0) {
      toast('触发器已不存在，刷新后再试', 'err');
      return;
    }
    const editing = index >= 0;
    const current = editing ? list[index] : { id: '', kind: 'interval', every_secs: 3600 };
    const currentFlow = flowById(flowId);
    const dialog = openDialog({
      className: 'trigger-dialog',
      title: (editing ? '修改触发器 · ' : '添加触发器 · ') + flowId,
      hint: 'interval 按秒循环，cron 用六段表达式（秒 分 时 日 月 周）加可选时区；保存后立即 reload。'
        + (currentFlow && currentFlow.state !== 'running' ? ' 流当前已停止，启动后才会按触发器执行。' : '')
    });
    const form = flowEl('div', 'trigger-fields');
    const idInput = document.createElement('input');
    idInput.type = 'text';
    idInput.value = current.id || '';
    idInput.placeholder = '例如 every-hour';
    const kindSelect = document.createElement('select');
    ['interval', 'cron'].forEach(function (kind) {
      const option = document.createElement('option');
      option.value = kind;
      option.textContent = kind;
      kindSelect.appendChild(option);
    });
    kindSelect.value = current.kind === 'cron' ? 'cron' : 'interval';
    const every = document.createElement('input');
    every.type = 'number';
    every.min = '1';
    every.max = '604800';
    every.value = String(current.every_secs || 3600);
    const expr = document.createElement('input');
    expr.type = 'text';
    expr.value = current.expr || '';
    expr.placeholder = '0 0 3 * * *';
    const tz = document.createElement('input');
    tz.type = 'text';
    tz.value = current.tz || '';
    tz.placeholder = '+08:00（可空）';
    const intervalLabel = triggerFieldLabel('间隔秒数（1–604800）', every);
    const exprLabel = triggerFieldLabel('cron 表达式（6 段：秒 分 时 日 月 周）', expr);
    const tzLabel = triggerFieldLabel('时区', tz);
    form.appendChild(triggerFieldLabel('id', idInput));
    form.appendChild(triggerFieldLabel('类型', kindSelect));
    form.appendChild(intervalLabel);
    form.appendChild(exprLabel);
    form.appendChild(tzLabel);
    function syncKind() {
      const cron = kindSelect.value === 'cron';
      intervalLabel.style.display = cron ? 'none' : '';
      exprLabel.style.display = cron ? '' : 'none';
      tzLabel.style.display = cron ? '' : 'none';
    }
    kindSelect.onchange = syncKind;
    syncKind();
    dialog.body.appendChild(form);
    const errorBox = flowEl('p', 'dialog-error');
    errorBox.hidden = true;
    dialog.body.appendChild(errorBox);
    const fail = function (message) {
      errorBox.textContent = message;
      errorBox.hidden = false;
    };
    function readDraft() {
      const id = idInput.value.trim();
      if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) throw new Error('id 只能是小写字母、数字、_ 或 -，1–64 位');
      const draft = { id: id, kind: kindSelect.value };
      if (draft.kind === 'interval') {
        const secs = Number(every.value);
        if (!Number.isInteger(secs) || secs < 1 || secs > 604800) throw new Error('间隔秒数必须是 1–604800 的整数');
        draft.every_secs = secs;
      } else {
        const expression = expr.value.trim();
        if (!expression) throw new Error('cron 表达式不能为空');
        draft.expr = expression;
        const zone = tz.value.trim();
        if (zone) draft.tz = zone;
      }
      return draft;
    }
    function saveDraft(draft, done, failed) {
      // Read the definition again before writing: the trigger edit is one
      // field of the document, and a stale copy would drop other edits.
      api(flowDefinitionUrl(flowId)).then(function (latest) {
        const latestDefinition = latest.definition || {};
        latestDefinition.flow = latestDefinition.flow || {};
        const next = Array.isArray(latestDefinition.flow.triggers) ? latestDefinition.flow.triggers.slice() : [];
        if (editing) {
          const at = next.findIndex(function (item) { return item.id === triggerId; });
          if (at < 0) throw new Error('触发器已被其他人删除，刷新后再试');
          next[at] = draft;
        } else {
          if (next.some(function (item) { return item.id === draft.id; })) {
            throw new Error('触发器 id 重复：' + draft.id);
          }
          next.push(draft);
        }
        latestDefinition.flow.triggers = next;
        return putFlowDefinition(flowId, latestDefinition, latest.revision);
      }).then(function () {
        done();
      }).catch(function (error) {
        if (String(error.message) === '需要登录') return;
        fail('保存失败：' + error.message);
        failed();
      });
    }
    const cancel = button('取消', 'ghost', function () { dialog.close(); });
    const save = button('保存', '', null);
    save.onclick = function () {
      errorBox.hidden = true;
      let draft;
      try {
        draft = readDraft();
      } catch (error) {
        fail(error.message);
        return;
      }
      save.disabled = true;
      cancel.disabled = true;
      saveDraft(draft, function () {
        toast('已保存触发器 ' + draft.id, 'ok');
        dialog.close();
        refreshFlows();
      }, function () {
        save.disabled = false;
        cancel.disabled = false;
      });
    };
    if (editing) {
      const remove = button('删除', 'danger', function () {
        confirmAction({
          title: '删除触发器',
          message: '从 ' + flowId + ' 的定义中删除触发器「' + triggerId + '」？',
          confirmLabel: '删除'
        }).then(function (ok) {
          if (!ok) return;
          api(flowDefinitionUrl(flowId)).then(function (latest) {
            const latestDefinition = latest.definition || {};
            const next = latestDefinition.flow && Array.isArray(latestDefinition.flow.triggers)
              ? latestDefinition.flow.triggers.filter(function (item) { return item.id !== triggerId; })
              : [];
            latestDefinition.flow = latestDefinition.flow || {};
            latestDefinition.flow.triggers = next;
            // 替换既有定义必须带 If-Match：走唯一写入口，带上刚读到的 revision，
            // 否则服务端会用 409 拒绝这次删除。
            return putFlowDefinition(flowId, latestDefinition, latest.revision);
          }).then(function () {
            toast('已删除触发器 ' + triggerId, 'ok');
            dialog.close();
            refreshFlows();
          }).catch(function (error) {
            if (String(error.message) !== '需要登录') fail('删除失败：' + error.message);
          });
        });
      });
      dialog.actions.appendChild(remove);
    }
    dialog.actions.appendChild(cancel);
    dialog.actions.appendChild(save);
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') toast('触发器加载失败：' + error.message, 'err');
  });
}

function openRunHistory(flowId) {
  if (RUN_HISTORY) RUN_HISTORY.dialog.close();
  let handle;
  handle = openDialog({
    className: 'run-history-dialog',
    title: '运行记录 · ' + flowId,
    hint: '按时间倒序；删除只移除记录，运行中的记录不能删。',
    width: 'min(780px, 94vw)',
    onClose: function () {
      if (RUN_HISTORY && RUN_HISTORY.dialog === handle) {
        RUN_HISTORY = null;
        HISTORY_RUNS = null;
      }
    }
  });
  const box = flowEl('div', 'run-history');
  handle.body.appendChild(box);
  const clear = button('清空', 'danger', function () { clearRuns(flowId); });
  handle.actions.appendChild(clear);
  handle.actions.appendChild(button('关闭', 'ghost', function () { handle.close(); }));
  RUN_HISTORY = { flow: flowId, dialog: handle, box: box, clear: clear };
  renderRunHistory();
  api('/api/v1/runs').then(function (data) {
    if (!RUN_HISTORY || RUN_HISTORY.dialog !== handle) return;
    HISTORY_RUNS = data.runs || [];
    renderRunHistory();
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') toast('运行记录加载失败：' + error.message, 'err');
  });
}

function renderRunHistory() {
  if (!RUN_HISTORY) return;
  const state = RUN_HISTORY;
  const runs = historyRunsForFlow(state.flow);
  const finished = runs.filter(function (run) { return run.state !== 'queued' && run.state !== 'running'; }).length;
  state.clear.disabled = finished === 0;
  state.clear.title = finished ? '清空已结束的运行记录' : '没有可清空的运行记录';
  state.box.textContent = '';
  if (runs.length === 0) {
    state.box.appendChild(flowEl('p', 'run-history-empty', '这个流还没有运行记录。'));
    return;
  }
  const head = flowEl('div', 'run-history-head');
  ['状态', '排队', '耗时', '触发器', '操作'].forEach(function (label) {
    head.appendChild(flowEl('span', '', label));
  });
  state.box.appendChild(head);
  runs.forEach(function (run) {
    const row = flowEl('div', 'run-history-row');
    const tagBox = flowEl('span');
    tagBox.appendChild(runStateTag(run));
    row.appendChild(tagBox);
    row.appendChild(flowEl('span', 'run-history-time', flowTime(run.queued_at)));
    row.appendChild(flowEl('span', 'run-history-time', flowDuration(run)));
    row.appendChild(flowEl('span', 'muted', triggerLabel(run.trigger)));
    const actions = flowEl('span', 'run-history-actions');
    actions.appendChild(rowActionButton({
      icon: 'detail',
      label: '查看运行详情 ' + run.id,
      title: '查看详情',
      run: function () { openRunDetail(state.flow, run.id); }
    }));
    const runAction = runLifecycle(run);
    if (runAction) {
      actions.appendChild(rowActionButton({
        icon: runAction.icon,
        label: runAction.label + ' ' + run.id,
        title: runAction.kind === 'pause' ? '暂停这条运行（已派发的步骤继续收尾）' : '继续这条暂停的运行',
        run: function () { actRun(run.id, runAction.kind); }
      }));
    }
    const active = run.state === 'queued' || run.state === 'running';
    actions.appendChild(rowActionButton({
      icon: 'remove',
      danger: true,
      label: '删除运行记录 ' + run.id,
      title: active ? '运行中不可删除' : '删除记录',
      disabled: active,
      run: function () { deleteRun(state.flow, run); }
    }));
    row.appendChild(actions);
    state.box.appendChild(row);
  });
}

function deleteRun(flowId, run) {
  if (BUSY) return;
  confirmAction({
    title: '删除运行记录',
    message: '删除运行记录 ' + run.id + '？只移除记录，不影响流定义。',
    confirmLabel: '删除'
  }).then(function (ok) {
    if (!ok) return;
    lock(true);
    return api('/api/v1/runs/' + encodeURIComponent(run.id), { method: 'DELETE' }).then(function () {
      FLOW_RUNS = (FLOW_RUNS || []).filter(function (item) { return item.id !== run.id; });
      HISTORY_RUNS = (HISTORY_RUNS || []).filter(function (item) { return item.id !== run.id; });
      toast('已删除运行记录 ' + run.id, 'ok');
      renderRunHistory();
      refreshFlows();
    }).catch(function (error) {
      if (String(error.message) !== '需要登录') toast('删除运行记录失败：' + error.message, 'err');
    }).finally(function () {
      lock(false);
    });
  });
}

function clearRuns(flowId) {
  if (BUSY) return;
  const runs = historyRunsForFlow(flowId);
  const finished = runs.filter(function (run) { return run.state !== 'queued' && run.state !== 'running'; }).length;
  if (!finished) {
    toast('没有可清空的运行记录', 'info');
    return;
  }
  confirmAction({
    title: '清空运行记录',
    message: '删除 ' + flowId + ' 的全部已结束运行记录（' + finished + ' 条）？运行中的记录会保留。',
    confirmLabel: '清空'
  }).then(function (ok) {
    if (!ok) return;
    lock(true);
    return api('/api/v1/flows/' + encodeURIComponent(flowId) + '/runs', { method: 'DELETE' })
      .then(function (reply) {
        toast('已清空 ' + Number(reply.removed || 0) + ' 条运行记录', 'ok');
        return api('/api/v1/runs');
      })
      .then(function (data) {
        FLOW_RUNS = data.runs || [];
        HISTORY_RUNS = data.runs || [];
        renderRunHistory();
        refreshFlows();
      })
      .catch(function (error) {
        if (String(error.message) !== '需要登录') toast('清空运行记录失败：' + error.message, 'err');
      })
      .finally(function () {
        lock(false);
      });
  });
}

function clearAllRuns() {
  if (BUSY) return;
  confirmAction({
    title: '清空所有运行数据',
    message: '删除所有 flow 的已结束运行记录，并清掉它们的 journal、snapshot 与 blob？运行中的记录会保留。',
    confirmLabel: '清空全部'
  }).then(function (ok) {
    if (!ok) return;
    lock(true);
    return api('/api/v1/runs', { method: 'DELETE' })
      .then(function (reply) {
        toast('已清空 ' + Number(reply.removed || 0) + ' 条运行记录', 'ok');
        return api('/api/v1/runs');
      })
      .then(function (data) {
        FLOW_RUNS = data.runs || [];
        HISTORY_RUNS = data.runs || [];
        renderRunHistory();
        refreshFlows();
      })
      .catch(function (error) {
        if (String(error.message) !== '需要登录') toast('清空运行数据失败：' + error.message, 'err');
      })
      .finally(function () {
        lock(false);
      });
  });
}

function openRunDetail(flowId, runId) {
  api('/api/v1/runs/' + encodeURIComponent(runId)).then(function (record) {
    if (RUN_DIALOG) RUN_DIALOG.dialog.close();
    let handle;
    handle = openDialog({
      className: 'run-dialog',
      title: '运行详情',
      hint: flowId + ' · ' + runId,
      width: 'min(760px, 94vw)',
      onClose: function () {
        stopRunPoll();
        if (RUN_DIALOG && RUN_DIALOG.dialog === handle) RUN_DIALOG = null;
      }
    });
    RUN_DIALOG = { id: runId, dialog: handle };
    renderRunDetail(record);
    if (RUN_DIALOG.active && !FLOW_EVENTS_LIVE) startRunPoll();
    handle.actions.appendChild(button('关闭', 'ghost', function () { handle.close(); }));
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') toast('运行详情加载失败：' + error.message, 'err');
  });
}

function renderRunDetail(run) {
  if (!RUN_DIALOG) return;
  RUN_DIALOG.active = run.state === 'queued' || run.state === 'running' || run.state === 'paused';
  if (!RUN_DIALOG.active) stopRunPoll();
  const body = RUN_DIALOG.dialog.body;
  const oldNote = body.querySelector('.run-approve-note');
  const noteValue = oldNote ? oldNote.value : '';
  const noteFocused = !!oldNote && document.activeElement === oldNote;
  body.textContent = '';
  body.appendChild(runHead(run));
  if (runDisplayState(run) === 'partial') {
    const counts = runFailures(run);
    body.appendChild(flowEl('p', 'run-note', '入口步骤成功；另有 ' + counts.failed + ' 个步骤失败、' + counts.skipped + ' 个跳过。'));
  }
  body.appendChild(runMeta(run));
  if (run.error) body.appendChild(flowEl('div', 'preview bad', run.error.class + '：' + run.error.detail));
  if ((run.steps || []).length) body.appendChild(runTimeline(run));
  if (run.notification) body.appendChild(notificationRow(run.notification));
  const nextNote = body.querySelector('.run-approve-note');
  if (nextNote && noteValue) nextNote.value = noteValue;
  if (nextNote && noteFocused) nextNote.focus();
}

function refreshRunDialog() {
  if (!RUN_DIALOG || !RUN_DIALOG.active) {
    stopRunPoll();
    return;
  }
  const id = RUN_DIALOG.id;
  api('/api/v1/runs/' + encodeURIComponent(id)).then(function (record) {
    if (RUN_DIALOG && RUN_DIALOG.id === id) renderRunDetail(record);
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    if (RUN_DIALOG && RUN_DIALOG.id === id) {
      RUN_DIALOG.dialog.close();
      stopRunPoll();
      toast('运行详情刷新失败：' + error.message, 'err');
    }
  });
}

function runHead(run) {
  const box = flowEl('div', 'run-title');
  box.appendChild(flowEl('span', 'run-id', run.id));
  box.appendChild(runStateTag(run));
  if (run.state === 'paused' && (run.pause_reason === 'gate' || !run.pause_reason)) {
    const approve = flowEl('div', 'run-approve');
    const note = flowEl('input');
    note.placeholder = '批准备注（可选）';
    note.className = 'run-approve-note';
    const go = flowEl('button', 'primary small', '批准');
    go.type = 'button';
    go.onclick = function () { approveRun(run.id, note.value.trim()); };
    approve.appendChild(note);
    approve.appendChild(go);
    approve.style.marginLeft = 'auto';
    box.appendChild(approve);
  }
  if (run.state === 'queued' || run.state === 'running' || run.state === 'paused') {
    const cancel = flowEl('button', 'ghost', '取消');
    cancel.type = 'button';
    cancel.style.marginLeft = 'auto';
    cancel.onclick = function () { cancelRun(run.id); };
    box.appendChild(cancel);
  }
  return box;
}

function runMeta(run) {
  const grid = flowEl('dl', 'run-meta');
  function fact(label, value) {
    const cell = flowEl('div');
    cell.appendChild(flowEl('dt', '', label));
    cell.appendChild(flowEl('dd', '', value));
    grid.appendChild(cell);
  }
  fact('触发器', triggerLabel(run.trigger));
  if (run.resumed_from) fact('重试自', run.resumed_from);
  fact('排队', flowTime(run.queued_at));
  fact('开始', flowTime(run.started_at));
  if (run.state === 'paused' || run.gate_step) fact('闸门', run.gate_step || '—');
  if (run.paused_at) fact('暂停于', flowTime(run.paused_at));
  if (run.approved_at) fact('批准于', flowTime(run.approved_at));
  if (run.approve_note) fact('批准备注', run.approve_note);
  fact('结束', flowTime(run.finished_at));
  fact('输入', String(run.input_bytes || 0) + ' B');
  if (run.input_preview) {
    const cell = flowEl('div', 'run-meta-wide');
    cell.appendChild(flowEl('dt', '', run.input_truncated ? '输入预览（前 8 KiB）' : '输入预览'));
    const preview = flowEl('pre', 'input-preview');
    preview.textContent = run.input_preview;
    cell.appendChild(preview);
    grid.appendChild(cell);
  }
  return grid;
}

function runTimeline(run) {
  const list = flowEl('div', 'timeline');
  (run.steps || []).forEach(function (step) { list.appendChild(stepRow(run, step)); });
  return list;
}

// 重试入口由 daemon 的 run-detail `retry` 计划决定（#556）：journal 记录的
// 状态、会重跑的步骤和非幂等写都在计划里，控制台不再自己推导一遍。
function retryPlanFor(run, step) {
  if (!run || !run.retry || !run.retry.eligible) return null;
  const plans = run.retry.steps || [];
  for (let i = 0; i < plans.length; i++) {
    if (plans[i].id === step.id && !plans[i].reason) return plans[i];
  }
  return null;
}

function canRetryStep(run, step) {
  return !!retryPlanFor(run, step);
}

// run 记录只在结束时落盘；重启中断的 run，步骤记录仍是 pending，而 journal
// 里是 running。计划说它可以恢复，时间线就按“中断”显示。
function stepShownState(run, step) {
  if ((step.state === 'pending' || step.state === 'running') && retryPlanFor(run, step)) {
    return 'interrupted';
  }
  return step.state;
}

function stepRow(run, step) {
  const shown = stepShownState(run, step);
  const row = flowEl('div', 'step ' + (STEP_DOT[shown] || 'off'));
  row.appendChild(flowEl('span', 'dot'));
  const main = flowEl('div', 'step-main');
  const line = flowEl('div', 'step-line');
  line.appendChild(flowEl('strong', '', step.id));
  line.appendChild(flowTag(STEP_STATE_TEXT[shown] || shown, STEP_TAG[shown] || 'off'));
  if (canRetryStep(run, step)) {
    const retry = flowEl('button', 'step-retry');
    retry.type = 'button';
    retry.title = '从 journal 记录重试这一步';
    retry.setAttribute('aria-label', '重试步骤 ' + step.id);
    retry.innerHTML = STEP_RETRY_ICON;
    retry.onclick = function () { retryStep(run, step); };
    line.appendChild(retry);
  }
  line.appendChild(flowEl('span', 'step-time', step.duration_ms === undefined || step.duration_ms === null ? '--' : step.duration_ms + 'ms'));
  main.appendChild(line);
  // target 放在 meta 行：放在名字旁边时，在运行详情里会被截成
  // `svc.versi…`，而 target 是唯一需要完整显示的信息。
  const meta = [step.target || '值节点'];
  meta.push('尝试 ' + (step.attempts || 0) + ' 次');
  if (step.output_bytes !== undefined) meta.push('输出 ' + step.output_bytes + ' B');
  if (step.class) meta.push('类别 ' + step.class);
  if (step.skip_reason) meta.push('跳过：' + step.skip_reason);
  if (step.resumed) meta.push('沿用 journal 记录');
  main.appendChild(flowEl('div', 'step-meta', meta.join(' · ')));
  // 每步的输入/输出默认折叠；只有点按钮才在原来放输出的位置展开。
  const io = flowEl('div', 'step-io');
  const data = flowEl('pre', 'preview step-io-data');
  data.hidden = true;
  let shownKind = null;
  const sources = {
    input: step.input_preview || '',
    output: step.output_preview || ''
  };
  Object.keys(sources).forEach(function (kind) {
    const button = flowEl('button', 'step-io-btn', kind === 'input' ? '输入' : '输出');
    button.type = 'button';
    button.setAttribute('aria-label', (kind === 'input' ? '查看输入 ' : '查看输出 ') + step.id);
    button.setAttribute('aria-expanded', 'false');
    button.onclick = function () {
      if (shownKind === kind) {
        data.hidden = true;
        shownKind = null;
        button.setAttribute('aria-expanded', 'false');
        return;
      }
      shownKind = kind;
      data.textContent = sources[kind] || '（没有记录）';
      data.hidden = false;
      Array.prototype.forEach.call(io.querySelectorAll('.step-io-btn'), function (item) {
        item.setAttribute('aria-expanded', item === button ? 'true' : 'false');
      });
    };
    io.appendChild(button);
  });
  io.appendChild(data);
  main.appendChild(io);
  if (step.detail) main.appendChild(flowEl('div', 'preview bad', step.detail));
  if (step.loop) main.appendChild(loopBlock(step.loop));
  row.appendChild(main);
  return row;
}

function loopBlock(record) {
  const details = flowEl('details', 'loop');
  const summary = flowEl('summary', '', '逐项 · ' + record.total + ' 项 / 过滤 ' + record.filtered + ' / 成功 ' + record.succeeded + ' / 失败 ' + record.failed);
  details.appendChild(summary);
  const table = flowEl('table', 'loop-items');
  const head = flowEl('thead');
  const headRow = flowEl('tr');
  ['#', '类别'].forEach(function (label) { headRow.appendChild(flowEl('th', '', label)); });
  head.appendChild(headRow);
  table.appendChild(head);
  const body = flowEl('tbody');
  (record.failures || []).forEach(function (failure) {
    const tr = flowEl('tr');
    tr.appendChild(flowEl('td', '', String(failure.index)));
    tr.appendChild(flowEl('td', '', failure.class));
    body.appendChild(tr);
  });
  table.appendChild(body);
  details.appendChild(table);
  return details;
}

function notificationRow(notification) {
  const kind = notification.state === 'succeeded' ? 'ok' : notification.state === 'failed' ? 'bad' : 'warn';
  const row = flowEl('div', 'notice-row ' + kind);
  row.appendChild(flowEl('strong', '', '通知 ' + (notification.target || '--')));
  row.appendChild(flowTag(RUN_STATE_TEXT[notification.state] || notification.state, kind));
  const bits = [];
  if (notification.attempts) bits.push(notification.attempts + ' 次');
  if (notification.class) bits.push(notification.class);
  if (notification.rejection) bits.push(notification.rejection);
  if (notification.detail) bits.push(notification.detail);
  if (bits.length) row.appendChild(flowEl('span', 'muted', bits.join(' · ')));
  return row;
}

async function flowPost(path, body) {
  const options = {
    method: 'POST',
    credentials: 'same-origin',
    headers: authHeaders()
  };
  // Only the trigger carries a body; `/cancel` is a bodyless POST, and the
  // route refuses a declared body it does not read.
  if (body !== undefined) {
    options.headers = authHeaders({ 'Content-Type': 'application/json' });
    options.body = JSON.stringify(body);
  }
  return boundedFetch(path, options, async function (response) {
    if (response.status === 401) {
      showLogin();
      throw new Error('需要登录');
    }
    if (!response.ok) {
      const refusal = await refusalOf(response);
      refusal.status = response.status;
      throw refusal;
    }
    return response.json();
  });
}

function approveRun(id, note) {
  const body = note ? { note: note } : {};
  flowPost('/api/v1/runs/' + encodeURIComponent(id) + '/approve', body).then(function (reply) {
    const state = reply && reply.state ? reply.state : '';
    toast('已批准 ' + id + (state ? '（' + state + '）' : ''), 'ok');
    refreshFlows().then(function () { refreshRunDialog(); });
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('批准失败：' + error.message, 'err');
    refreshFlows().then(function () { refreshRunDialog(); });
  });
}

function cancelRun(id) {
  flowPost('/api/v1/runs/' + encodeURIComponent(id) + '/cancel').then(function () {
    toast('已请求取消 ' + id, 'ok');
    refreshFlows().then(function () { refreshRunDialog(); });
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('取消失败：' + error.message, 'err');
    refreshFlows();
  });
}

function retryStep(run, step) {
  if (BUSY) return;
  const plan = retryPlanFor(run, step);
  if (!plan) return;
  const rerun = plan.rerun && plan.rerun.length ? plan.rerun : [step.id];
  const force = plan.force || [];
  // 并行 DAG 里“重试这一步”会连未完成的分支一起重跑；计划把完整集合列出来，
  // 需要 force 的非幂等写也在同一次确认里说清，不再先撞 409 再问一遍。
  let message = '从 journal 记录的步骤 ' + step.id + ' 继续？将重跑：' + rerun.join('、') + '。';
  if (force.length) {
    message += '其中 ' + force.join('、') + ' 是非幂等写，会再次执行。';
  }
  confirmAction({
    title: '重试步骤',
    message: message,
    confirmLabel: force.length ? '仍然重试' : '重试',
    danger: force.length > 0
  }).then(function (ok) {
    if (ok) resumeRun(run, step, force.length > 0);
  });
}

function resumeRun(run, step, force) {
  lock(true);
  return flowPost('/api/v1/runs/' + encodeURIComponent(run.id) + '/resume', { from: step.id, force: force })
    .then(function (reply) {
      if (!reply || !reply.run_id) throw new Error('daemon 没有返回新的 run id');
      toast('已从步骤 ' + step.id + ' 重试，新 run ' + reply.run_id, 'ok');
      return refreshFlows().then(function () { openRunDetail(run.flow, reply.run_id); });
    })
    .catch(function (error) {
      if (String(error.message) === '需要登录') return;
      // The daemon refuses a non-idempotent write without `force`; that is a
      // real repeat risk, so the second confirmation says so instead of
      // silently forcing it.
      if (!force && error.status === 409 && /non-idempotent write/i.test(error.message)) {
        return confirmAction({
          title: '重试写操作',
          message: '步骤 ' + step.id + ' 是非幂等写；重试可能重复执行。确认仍然重试？',
          confirmLabel: '仍然重试'
        }).then(function (ok) {
          if (ok) return resumeRun(run, step, true);
        });
      }
      toast('重试失败：' + error.message, 'err');
    })
    .finally(function () {
      lock(false);
    });
}

function triggerControl(field, required, name) {
  const type = field.type;
  if (Array.isArray(field.enum) && field.enum.length) {
    // A declared enum is a choice, and the value must keep its JSON type:
    // the option carries the index, not the stringified value.
    const options = field.enum.slice();
    const select = flowEl('select');
    const blank = flowEl('option', '', '（不设置）');
    blank.value = '';
    select.appendChild(blank);
    options.forEach(function (value, index) {
      const option = flowEl('option', '', String(value));
      option.value = String(index);
      select.appendChild(option);
    });
    return {
      node: select,
      read: function () { return select.value === '' ? undefined : options[Number(select.value)]; }
    };
  }
  if (type === 'object' || type === 'array') {
    const area = flowEl('textarea', 'trigger-json');
    area.value = type === 'array' ? '[]' : '{}';
    area.spellcheck = false;
    return {
      node: area,
      read: function () {
        let parsed;
        try {
          parsed = JSON.parse(area.value);
        } catch (_) {
          throw new Error(name + ' 不是合法 JSON');
        }
        if (type === 'array' ? !Array.isArray(parsed) : (!parsed || typeof parsed !== 'object' || Array.isArray(parsed))) {
          throw new Error(name + ' 需要一个 ' + (type === 'array' ? 'JSON 数组' : 'JSON 对象'));
        }
        return parsed;
      }
    };
  }
  if (type === 'boolean') {
    const input = flowEl('input');
    input.type = 'checkbox';
    return {
      node: input,
      read: function () { return input.checked ? true : (required ? false : undefined); }
    };
  }
  if (type === 'number' || type === 'integer') {
    const input = flowEl('input');
    input.type = 'number';
    if (type === 'integer') input.step = '1';
    return {
      node: input,
      read: function () {
        const text = input.value.trim();
        if (!text) return undefined;
        const value = Number(text);
        if (!isFinite(value) || (type === 'integer' && !Number.isInteger(value))) throw new Error('需要一个' + (type === 'integer' ? '整数' : '数字'));
        return value;
      }
    };
  }
  const input = flowEl('input');
  input.type = 'text';
  return {
    node: input,
    read: function () {
      const text = input.value;
      return text.trim() ? text : undefined;
    }
  };
}

// The trigger form follows the entry's inputSchema: object properties become
// typed fields, anything else (a 0-entry flow, or a capability without a
// schema) is one JSON box. Nothing is prefilled with sample data.
function triggerFields(schema) {
  const node = flowEl('div', 'trigger-fields');
  const properties = schema && schema.properties && typeof schema.properties === 'object' ? schema.properties : null;
  const required = schema && Array.isArray(schema.required) ? schema.required : [];
  if (!properties || Object.keys(properties).length === 0) {
    const label = flowEl('label', '', '输入（JSON 对象）');
    const area = flowEl('textarea', 'trigger-json');
    area.value = '{}';
    area.spellcheck = false;
    label.appendChild(area);
    node.appendChild(label);
    return {
      node: node,
      read: function () {
        let parsed;
        try {
          parsed = JSON.parse(area.value);
        } catch (_) {
          throw new Error('输入不是合法 JSON');
        }
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('输入必须是一个 JSON 对象');
        return parsed;
      }
    };
  }
  const readers = [];
  Object.keys(properties).forEach(function (name) {
    const field = properties[name] || {};
    const isRequired = required.indexOf(name) >= 0;
    const label = flowEl('label');
    label.appendChild(flowEl('span', '', name + (isRequired ? ' *' : '')));
    const control = triggerControl(field, isRequired, name);
    label.appendChild(control.node);
    readers.push({ name: name, required: isRequired, control: control });
    node.appendChild(label);
  });
  return {
    node: node,
    read: function () {
      const input = {};
      readers.forEach(function (reader) {
        const value = reader.control.read();
        if (value === undefined) {
          if (reader.required) throw new Error(reader.name + ' 是必填项');
          return;
        }
        input[reader.name] = value;
      });
      return input;
    }
  };
}

function openTrigger(flowId) {
  const flow = flowById(flowId);
  if (!flow) return;
  const dialog = openDialog({
    className: 'trigger-dialog',
    title: '执行一次 · ' + flowId,
    hint: flow.entry ? '字段来自能力入口的 inputSchema；确认后异步排队，进度看列表和详情。' : '这个流没有能力入口，输入是一段自由 JSON。'
  });
  const fields = triggerFields(flow.entry ? flow.entry.inputSchema : null);
  dialog.body.appendChild(fields.node);
  const errorBox = flowEl('p', 'dialog-error');
  errorBox.hidden = true;
  dialog.body.appendChild(errorBox);
  const cancel = button('取消', 'ghost', function () { dialog.close(); });
  const submit = button('执行', '', null);
  submit.onclick = function () {
    errorBox.hidden = true;
    let input;
    try {
      input = fields.read();
    } catch (error) {
      errorBox.textContent = error.message;
      errorBox.hidden = false;
      return;
    }
    submit.disabled = true;
    cancel.disabled = true;
    flowPost('/api/v1/flows/' + encodeURIComponent(flow.id) + '/trigger', { input: input }).then(function (reply) {
      // The trigger POST already returned the run id; the record exists as
      // queued, so open its detail now instead of waiting for the roster refresh
      // (#543). Closing the trigger dialog first keeps it from sitting behind
      // the detail and reappearing when the detail closes.
      dialog.close();
      toast('已排队 ' + reply.run_id, 'ok');
      openRunDetail(flow.id, reply.run_id);
      refreshFlows();
    }).catch(function (error) {
      if (String(error.message) === '需要登录') return;
      errorBox.hidden = false;
      errorBox.textContent = error && error.status === 409 ? '队列已满：' + error.message : '触发失败：' + error.message;
    }).finally(function () {
      // 被拒绝、连不上或超时的 daemon 都必须把按钮还回来（#550）：失败时对话框
      // 还开着，一个一直 disabled 的「执行」会让人没法重试。
      submit.disabled = false;
      cancel.disabled = false;
    });
  };
  dialog.actions.appendChild(cancel);
  dialog.actions.appendChild(submit);
}

// 编排页和运行详情共用一条 SSE；WS 只留插件/服务，不再往编排页推数据。
function connectFlowEvents() {
  if (location.protocol === 'file:' || typeof EventSource === 'undefined' || FLOW_EVENTS) return;
  let source;
  try {
    source = new EventSource('/api/v1/flows/events');
  } catch (_) {
    return;
  }
  FLOW_EVENTS = source;
  source.onopen = function () {
    FLOW_EVENTS_LIVE = true;
    FLOW_EVENTS_ATTEMPT = 0;
    stopRunPoll();
  };
  source.addEventListener('snapshot', function (event) {
    let snapshot;
    try {
      snapshot = JSON.parse(event.data);
    } catch (_) {
      return;
    }
    applyFlowsSnapshot(snapshot.flows || [], snapshot.runs || []);
    if (RUN_DIALOG && RUN_DIALOG.active) refreshRunDialog();
  });
  source.onerror = function () {
    FLOW_EVENTS_LIVE = false;
    try { source.close(); } catch (_) {}
    if (FLOW_EVENTS === source) FLOW_EVENTS = null;
    const delay = FLOW_EVENTS_ATTEMPT === 0 ? 3000 : FLOW_EVENTS_ATTEMPT === 1 ? 10000 : 30000;
    FLOW_EVENTS_ATTEMPT = Math.min(FLOW_EVENTS_ATTEMPT + 1, 2);
    if (FLOW_EVENTS_RETRY) clearTimeout(FLOW_EVENTS_RETRY);
    FLOW_EVENTS_RETRY = setTimeout(connectFlowEvents, delay);
  };
}

// 运行详情只在 queued/running 时刷新；进入终态后 renderRunDetail 停止定时器。
function startRunPoll() {
  if (RUN_TIMER) return;
  RUN_TIMER = setInterval(refreshRunDialog, 2000);
}

function stopRunPoll() {
  if (!RUN_TIMER) return;
  clearInterval(RUN_TIMER);
  RUN_TIMER = null;
}


