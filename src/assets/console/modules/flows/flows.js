// ---- 编排 page (#726) ------------------------------------------------------
// flow/2.0 控制台。数据全部来自 v4 控制面：
//   GET  /api/v1/flows                         定义清单（含 valid/issues/triggers）
//   GET  /api/v1/flows/{id}/definition         打开编辑器用的原始文档
//   PUT  /api/v1/flows/{id}/definition         编辑器保存画布
//   GET  /api/v1/runs/{id}/definition          run 的起跑文档快照（不再读当前定义）
//   PUT  /api/v1/flows/{id}/armed              触发器开关（停用后定时触发器不开火）
//   POST /api/v1/runs                          起 run（普通 flow 的 bindings 必填）
//   GET  /api/v1/runs?flow=&limit=             运行列表
//   DELETE /api/v1/runs?include_active=true    清空运行记录（默认只清已结束的）
//   POST /api/v1/runs/{id}/{pause,continue}    暂停 / 恢复（只对手动暂停的 run 恢复）
//   POST /api/v1/runs/{id}/{submit,approve,signal,recover,cancel}
//   GET  /api/v1/runs/{id}/events              SSE，id 是 journal seq
// 编排子页签的工具栏保留旧页的「日志」（global.openFlowLogs）与「清空数据」入口。
// 页签只在 daemon 答得出 /api/v1/flows 时出现：没有 flow feature 的构建回 404，
// 一个打不开的页签不该被展示。编辑入口统一交给 v4 编辑器（global.openFlowV4Editor）。
let PAGE = 'plugins';
// 页签记在地址栏 hash 里（#flows）：刷新和复制链接都回到同一页。
const FLOW_PAGE_HASH = '#flows';
let FLOW_AVAILABLE = null;
let FLOW_ROSTER = [];
let FLOW_RUNS = [];
// 上一份 WS 快照的 key；相同快照不重渲染。
let FLOWS_SNAPSHOT = null;
let FLOW_LOADED = false;
let FLOW_LOADING = false;
let RUN_LOADING = false;
let FLOW_ERROR = null;
let FLOW_QUERY = '';
// 编排列表的来源筛选：默认只看自建 flow，插件导入的 flow 可通过筛选查看。
let FLOW_SOURCE = 'root';
// 能力目录只取一次；编辑器保存新能力后刷新页面即可，控制台不做后台重拉。
let FLOW_TARGETS = null;
let RUN_DIALOG = null;
// 只读运行图：与运行详情弹框并列，从「运行记录」的行操作打开。
let RUN_GRAPH = null;
let RUN_GRAPH_BOUND = false;
// 「运行记录」对话框：单独拉这个流的运行，不与列表那份 200 条共用。
let RUN_HISTORY = null;
let RUN_STREAM = null;
// core.js 用它决定 WS 快照是否覆盖运行详情：SSE 在线时详情以 SSE 为准。
let FLOW_EVENTS_LIVE = false;
const FLOW_RUN_LIMIT = 200;
const RUN_STREAM_BACKOFF = [1000, 2000, 5000];
const RUN_TAG = { queued:'warn', running:'info', parked:'warn', paused:'warn', succeeded:'on', failed:'bad', cancelled:'off' };
const NODE_TAG = { started:'info', succeeded:'on', failed:'bad', skipped:'off', pending:'warn', cancelled:'off', idle:'off' };
const RUN_STATE_TEXT = {
  queued: '排队中', running: '运行中', parked: '等待 Worker/请求', paused: '暂停', succeeded: '成功', failed: '失败', cancelled: '已取消'
};
const NODE_STATE_TEXT = {
  started: '运行中', succeeded: '成功', failed: '失败', skipped: '跳过', pending: '待重试', cancelled: '已取消', idle: '未执行'
};
const PAUSE_TEXT = {
  gate: '等待审批', wait_input: '等待填写表单', wait: '等待信号', interrupted: '中断待恢复', manual: '手动暂停',
  journal_limit: 'journal 达到上限'
};
// flow/2.0 的 tz 是固定偏移（后端另认 UTC / Z）；这里只校验形状，
// 偏移范围的真伪由保存时的后端校验兜底。
const FLOW_TZ_PATTERN = /^([+-]\d{2}:\d{2}|UTC|Z)$/;

function flowEl(tag, className, text) {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (text !== undefined && text !== null) el.textContent = text;
  return el;
}

function flowTag(text, kind) {
  return flowEl('span', 'tag ' + (kind || 'off'), text);
}

// 定义更新时间是 epoch 毫秒（0 表示读不到文件时间），run 时间是 ISO-8601
// 字符串；new Date 两种都认。
function flowTime(value) {
  if (!value) return '--';
  const date = new Date(value);
  if (isNaN(date.getTime())) return '--';
  return date.toLocaleString([], { hour12: false });
}

function flowAgo(ms) {
  if (!ms) return '--';
  const date = new Date(ms);
  if (isNaN(date.getTime())) return '--';
  const seconds = Math.max(0, Math.round((Date.now() - date.getTime()) / 1000));
  if (seconds < 60) return '刚刚';
  if (seconds < 3600) return Math.round(seconds / 60) + ' 分钟前';
  if (seconds < 86400) return Math.round(seconds / 3600) + ' 小时前';
  return Math.round(seconds / 86400) + ' 天前';
}

function flowById(id) {
  return (FLOW_ROSTER || []).filter(function (flow) { return flow.id === id; })[0] || null;
}

function isTerminalStatus(status) {
  return status === 'succeeded' || status === 'failed' || status === 'cancelled';
}

// 运行耗时：finished - started；还没开始的用 queued_at 顶，还没结束的算到此刻。
// 时间戳都是 ISO-8601 字符串（RunView.queued_at/started_at/finished_at）。
function durationText(ms) {
  if (ms === null || ms === undefined || isNaN(ms) || ms < 0) return '--';
  return ms < 1000 ? ms + 'ms' : (ms / 1000).toFixed(1) + 's';
}

function durationBetween(startAt, endAt) {
  if (!startAt) return null;
  const start = new Date(startAt).getTime();
  const end = endAt ? new Date(endAt).getTime() : Date.now();
  if (isNaN(start) || isNaN(end) || end < start) return null;
  return end - start;
}

function flowDuration(run) {
  if (!run || !run.queued_at) return '--';
  const ms = durationBetween(run.started_at || run.queued_at, run.finished_at);
  return ms === null ? '--' : durationText(ms);
}

// 单个节点某一次执行的耗时；running 节点算到此刻，没开始过返回 null。
function nodeDurationMs(node, now) {
  if (!node || !node.started_at) return null;
  const start = new Date(node.started_at).getTime();
  const end = node.finished_at ? new Date(node.finished_at).getTime() : now;
  if (isNaN(start) || isNaN(end) || end < start) return null;
  return end - start;
}

function nodeDurationText(node) {
  return durationText(nodeDurationMs(node, Date.now()));
}

function timingOf(node) {
  return {
    started_at: node && node.started_at ? node.started_at : null,
    finished_at: node && node.finished_at ? node.finished_at : null
  };
}

// 同一行里的多次执行合计耗时；时间戳只留起止，避免把整份 NodeView 写进 DOM。
function entriesDurationText(entries, now) {
  const at = now || Date.now();
  let total = 0;
  let seen = false;
  entries.forEach(function (entry) {
    const ms = nodeDurationMs(entry, at);
    if (ms !== null) {
      total += ms;
      seen = true;
    }
  });
  return seen ? durationText(total) : '--';
}

// 循环/区域一行聚合多次执行：耗时取各次之和。
function groupDurationText(entries) {
  return entriesDurationText(entries.map(function (entry) { return timingOf(entry.node); }));
}

function groupDurationTitle(entries) {
  const now = Date.now();
  return entries.map(function (entry, index) {
    const ms = nodeDurationMs(entry.node, now);
    return '第 ' + (index + 1) + ' 次：' + (ms === null ? '--' : durationText(ms));
  }).join('\n');
}

// 运行中的节点耗时每秒刷新一次文字，不重建整个弹框/画布（表单和滚动位置要保住）。
function tickDurations() {
  const now = Date.now();
  document.querySelectorAll('[data-duration]').forEach(function (element) {
    let entries;
    try {
      entries = JSON.parse(element.getAttribute('data-duration'));
    } catch (_) {
      return;
    }
    if (!Array.isArray(entries)) return;
    element.textContent = entriesDurationText(entries, now);
  });
}

// run 的触发来源：手动起 run 没有 trigger；定时/周期触发是 {id, kind}。
function triggerLabel(trigger) {
  if (!trigger || (!trigger.id && !trigger.kind)) return '手动';
  return String(trigger.id || '--') + ' · ' + String(trigger.kind || '--');
}

// run 级暂停/恢复：只有运行中的能暂停，只有操作员手动暂停的能继续；
// gate/interrupted 的暂停走各自审批/恢复入口，不能从这里「继续」。
function runLifecycle(run) {
  if (!run) return null;
  if (run.status === 'running') {
    return { kind: 'pause', label: '暂停', icon: 'pause', title: '暂停这条运行（已派发的节点继续收尾）' };
  }
  if (run.status === 'paused' && run.pause_reason === 'manual') {
    return { kind: 'continue', label: '恢复', icon: 'resume', title: '恢复这条手动暂停的运行' };
  }
  return null;
}

// 列表里的继续入口（#831）：human/wait 要参数，点了先拉完整 run 视图再弹表单；
// gate 直接批准；manual 的恢复在 runLifecycle，interrupted/journal_limit 留在详情页。
function listContinueAction(run) {
  if (!run || run.status !== 'paused') return null;
  if (run.pause_reason === 'gate') {
    return { kind: 'approve', label: '批准', icon: 'check', title: '批准这个 gate，run 继续执行' };
  }
  if (run.pause_reason === 'wait_input') {
    return { kind: 'form', label: '继续', icon: 'resume', title: '填写表单并继续' };
  }
  if (run.pause_reason === 'wait') {
    return { kind: 'signal', label: '继续', icon: 'resume', title: '发送信号并继续' };
  }
  return null;
}

// 列表行是 roster 投影（没有 form/signal_schema）：点继续先拉完整视图。
function openListContinue(run) {
  const id = run.run_id;
  const runPromise = api('/api/v1/runs/' + encodeURIComponent(id));
  const definitionPromise = loadRunDefinition(id).catch(function () { return null; });
  Promise.all([runPromise, definitionPromise]).then(function (results) {
    const full = results[0];
    const definition = results[1];
    if (full.status !== 'paused') {
      toast('run 状态已变化，先刷新列表', 'info');
      refreshRuns();
      return;
    }
    if (full.pause_reason === 'gate') {
      approveRun(full);
      return;
    }
    if (full.pause_reason === 'wait_input') {
      openContinueDialog(full, 'form', definition);
      return;
    }
    if (full.pause_reason === 'wait') {
      openContinueDialog(full, 'signal', definition);
      return;
    }
    refreshRuns();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('打开继续入口失败：' + error.message, 'err');
  });
}

function parseOptionalJson(text) {
  const raw = String(text || '').trim();
  return raw ? JSON.parse(raw) : undefined;
}

// human/wait 的继续弹框：有 schema 渲染字段，否则保留 JSON textarea。
function openContinueDialog(run, kind, definition) {
  const isForm = kind === 'form';
  const signalSchema = run.form || run.signal_schema;
  const dialog = openDialog({
    title: pauseTitle(run, definition, '等待数据'),
    hint: run.signal ? '信号 ' + run.signal : undefined,
    className: 'run-dialog run-continue-dialog',
    width: '640px'
  });
  if (!appendPauseDisplay(dialog.body, run)) {
    const upstream = upstreamResultsSection(run, definition, run.pause_node);
    if (upstream) dialog.body.appendChild(upstream);
  }
  const body = flowEl('div', 'run-form');
  let payloadArea = null;
  if (isForm) {
    body.appendChild(runFormFields(run.form));
  } else if (signalSchema && signalSchema.properties && Object.keys(signalSchema.properties).length) {
    body.appendChild(runFormFields(signalSchema));
  } else {
    const field = flowEl('label', 'flow-field');
    field.appendChild(flowEl('span', 'flow-field-name', 'payload（JSON，可留空）'));
    payloadArea = flowEl('textarea', 'flow-textarea');
    payloadArea.dataset.continuePayload = '1';
    field.appendChild(payloadArea);
    body.appendChild(field);
  }
  dialog.body.appendChild(body);
  mountOutputClamps(dialog.body);
  const submit = button('提交', '', function () {
    try {
      if (isForm) {
        flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/submit', {
          wait_id: waitIdOf(run),
          values: gatherFormValues(body)
        }).then(function () {
          dialog.close();
          controlDone('已提交表单 ' + run.run_id);
        }).catch(function (error) { controlFailed('提交失败', error); });
        return;
      }
      const payload = payloadArea ? parseOptionalJson(payloadArea.value) : signalPayloadFromForm(body);
      postSignal(run, payload);
      dialog.close();
    } catch (error) {
      runError(error instanceof SyntaxError ? 'payload 不是合法 JSON' : error.message);
    }
  });
  dialog.actions.appendChild(submit);
  dialog.actions.appendChild(button('关闭', 'ghost', function () { dialog.close(); }));
}

// run 控制的 URL 统一拼这里：路径最后一段就是动作名（pause / continue），
// 与 flow 级的 v1 路由无关。
function runControlPath(runId, kind) {
  return '/api/v1/runs/' + encodeURIComponent(runId) + '/' + kind;
}

// ---- 页签与地址栏 ----------------------------------------------------------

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
    if (!FLOW_LOADED) refreshFlows();
    else renderFlows();
  }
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

function probeOrchestration() {
  if (FLOW_AVAILABLE !== null) return Promise.resolve(FLOW_AVAILABLE);
  return loadHostFeatures().then(function (features) {
    // A build without the flow feature has no orchestration endpoints at all.
    // Asking /api/v1/flows first would put a 404 in every console session;
    // the feature list from /api/v1/version is the daemon's own answer.
    if (features && features.indexOf('flow') === -1) {
      FLOW_AVAILABLE = false;
      renderTopbar();
      return false;
    }
    return boundedFetch('/api/v1/flows', { credentials: 'same-origin', headers: authHeaders() }).then(function (response) {
      if (response.status === 404) {
        FLOW_AVAILABLE = false;
        renderTopbar();
        return false;
      }
      FLOW_AVAILABLE = true;
      if (!response.ok) { renderTopbar(); return true; }
      return response.json().then(function (data) {
        // 探针只够让页签出现并显示计数；列表仍由页面自己的刷新加载。
        FLOW_ROSTER = flowRosterOf(data);
        renderTopbar();
        return true;
      });
    }).catch(function () {
      // daemon 不可达时保留页签：页面自己会显示加载失败，而不是一个空壳。
      FLOW_AVAILABLE = true;
      renderTopbar();
      return true;
    });
  });
}

// The daemon's optional build features, from the same `/api/v1/version` the
// settings page reads. `undefined` means "not asked yet"; `null` means the
// answer is unknown and the orchestration probe falls back to its 404 test.
let HOST_FEATURES;

function loadHostFeatures() {
  if (HOST_FEATURES !== undefined) return Promise.resolve(HOST_FEATURES);
  return boundedFetch('/api/v1/version', { credentials: 'same-origin', headers: authHeaders() })
    .then(function (response) {
      return response.ok ? response.json() : null;
    })
    .then(function (value) {
      HOST_FEATURES = value && Array.isArray(value.features) ? value.features : null;
      return HOST_FEATURES;
    })
    .catch(function () {
      HOST_FEATURES = null;
      return null;
    });
}

// ---- 列表加载 --------------------------------------------------------------

function flowRosterOf(data) {
  if (Array.isArray(data)) return data;
  if (data && Array.isArray(data.flows)) return data.flows;
  return [];
}

function runListOf(data) {
  if (Array.isArray(data)) return data;
  if (data && Array.isArray(data.runs)) return data.runs;
  return [];
}

function runListUrl() {
  return '/api/v1/runs?limit=' + FLOW_RUN_LIMIT;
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
    api(runListUrl())
  ]).then(function (result) {
    FLOW_ROSTER = flowRosterOf(result[0]);
    FLOW_RUNS = runListOf(result[1]);
    FLOW_LOADED = true;
    FLOW_ERROR = null;
    renderFlows();
    refreshRunDialog();
    refreshRunHistory();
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

// 运行状态单独刷新：只重画定义清单（搜索框与滚动位置都还在），
// 列表里的「运行状态」列和暂停/恢复按钮跟着最新 run 一起换。
function refreshRuns() {
  if (RUN_LOADING) return Promise.resolve();
  RUN_LOADING = true;
  return api(runListUrl()).then(function (data) {
    FLOW_RUNS = runListOf(data);
    renderFlows();
    refreshRunDialog();
    refreshRunHistory();
  }).catch(function (error) {
    if (String(error.message) !== '需要登录') toast('运行状态加载失败：' + error.message, 'err');
  }).finally(function () {
    RUN_LOADING = false;
  });
}

// WS 快照仍带着 flows/runs 两段。v4 的列表由本页按需查询，只有形状确实是
// v4 投影时才合并使用；空快照不能把已经加载的列表清空。
function applyFlowsSnapshot(flows, runs) {
  const nextFlows = (flows || []).filter(function (row) {
    return row && typeof row === 'object' && typeof row.id === 'string' && 'revision' in row;
  });
  const nextRuns = (runs || []).filter(function (row) {
    return row && typeof row === 'object' && typeof row.run_id === 'string';
  });
  if (!nextFlows.length && !nextRuns.length) return;
  const key = JSON.stringify([nextFlows, nextRuns]);
  if (key === FLOWS_SNAPSHOT) return;
  FLOWS_SNAPSHOT = key;
  if (nextFlows.length) FLOW_ROSTER = nextFlows;
  if (nextRuns.length) FLOW_RUNS = nextRuns;
  FLOW_LOADED = true;
  if (PAGE === 'flows') {
    renderFlows();
    refreshRunDialog();
    refreshRunHistory();
  }
}

function flowMatches(flow) {
  const query = FLOW_QUERY.trim().toLowerCase();
  if (!query) return true;
  const triggers = (flow.triggers || []).map(function (trigger) {
    return trigger.id + ' ' + trigger.kind + ' ' + (trigger.cron || '');
  }).join(' ');
  const app = (flow.app || '') + ' ' + (flow.appName || '') + ' ' + (flow.flowName || '');
  return (flow.id + ' ' + app + ' ' + (flow.version || '') + ' ' + triggers).toLowerCase().indexOf(query) >= 0;
}

function setFlowQuery(value) {
  FLOW_QUERY = value || '';
  renderFlows();
}

function renderFlowSourceFilter() {
  const select = $('flowSourceFilter');
  if (!select) return;
  const options = [
    { value: 'root', label: '自建' },
    { value: 'all', label: '全部' },
    { value: 'plugin', label: '插件' },
  ];
  if (!options.some(function (option) { return option.value === FLOW_SOURCE; })) {
    FLOW_SOURCE = 'root';
  }
  select.textContent = '';
  options.forEach(function (entry) {
    const option = document.createElement('option');
    option.value = entry.value;
    option.textContent = entry.label;
    select.appendChild(option);
  });
  select.value = FLOW_SOURCE;
}

function setFlowSource(value) {
  FLOW_SOURCE = value || 'root';
  renderFlows();
}

function flowInSource(flow) {
  if (FLOW_SOURCE === 'all') return true;
  if (FLOW_SOURCE === 'plugin') return Boolean(flow.app);
  return !flow.app;
}

// 插件导入的 flow 在界面上用 `<pluginId>-<flowId>` 展示，底层 id 仍保持
// 宿主注册的 `<pluginId>.<flowId>` 不变。
function flowDisplayId(flowOrId) {
  const flow = typeof flowOrId === 'string'
    ? (FLOW_ROSTER || []).find(function (item) { return item.id === flowOrId; })
    : flowOrId;
  if (flow && flow.app) {
    return flow.app + '-' + (flow.flowName || String(flow.id || '').replace(flow.app + '.', ''));
  }
  return flow && flow.id ? flow.id : String(flowOrId || '');
}

function renderFlows() {
  if (!$('flowRows')) return;
  const all = FLOW_ROSTER || [];
  renderFlowSourceFilter();
  const scoped = all.filter(flowInSource);
  const flows = FLOW_QUERY.trim() ? scoped.filter(flowMatches) : scoped;
  $('flowError').hidden = !FLOW_ERROR;
  $('flowError').textContent = FLOW_ERROR ? '加载编排失败：' + FLOW_ERROR : '';
  $('flowCount').textContent = String(flows.length);
  $('flowCount').hidden = flows.length === 0;
  const invalid = scoped.filter(function (flow) { return flow.valid === false; }).length;
  $('flowSummary').textContent = all.length === 0 ? ''
    : (FLOW_QUERY.trim() ? flows.length + '/' + scoped.length + ' · ' : '') +
      (invalid ? invalid + ' 个无效定义' : '定义全部有效');
  const rows = $('flowRows');
  rows.textContent = '';
  // 普通 flow 留在根级；带 vendored app 的 flow 按应用分组，组标题是应用名，
  // 组内显示原 flow 名（#955）。
  const rootFlows = flows.filter(function (flow) { return !flow.app; });
  const groups = new Map();
  flows.filter(function (flow) { return Boolean(flow.app); }).forEach(function (flow) {
    const key = flow.app;
    if (!groups.has(key)) {
      groups.set(key, { app: key, appName: flow.appName || flow.app, flows: [] });
    }
    groups.get(key).flows.push(flow);
  });
  rootFlows.forEach(function (flow) { rows.appendChild(flowRow(flow)); });
  Array.from(groups.values()).sort(function (left, right) {
    return String(left.appName).localeCompare(String(right.appName)) || String(left.app).localeCompare(String(right.app));
  }).forEach(function (group) {
    rows.appendChild(flowGroupRow(group));
    group.flows.forEach(function (flow) { rows.appendChild(flowRow(flow)); });
  });
  const emptyTitle = $('flowEmpty').querySelector('.empty-title');
  const emptyHint = $('flowEmpty').querySelector('.muted');
  if (all.length && !flows.length) {
    if (FLOW_QUERY.trim()) {
      emptyTitle.textContent = '没有匹配的流';
      emptyHint.textContent = '换个关键词，或清空搜索。';
    } else {
      emptyTitle.textContent = '这个来源下还没有编排流';
      emptyHint.textContent = '切换来源，或选择「全部」查看插件导入的 flow。';
    }
  } else {
    emptyTitle.textContent = '还没有编排流';
    emptyHint.textContent = '在 flows 目录里放一份 flow/2.0 定义，刷新之后就会出现在这里。';
  }
  $('flowEmpty').classList.toggle('hidden', flows.length > 0);
  $('flowTableWrap').classList.toggle('hidden', flows.length === 0);
  renderTopbar();
}

function triggerChip(trigger) {
  // 列表列宽有限：chip 文本只写 id，kind/cron/tz/every_secs 收进悬停提示。
  // 否则一条 schedule 的 cron 就能把右侧操作列挤出可视区。
  const detail = [trigger.kind, trigger.cron, trigger.tz,
    trigger.every_secs ? trigger.every_secs + 's' : ''].filter(Boolean);
  const label = trigger.id || trigger.kind;
  // chip 本身是编辑入口：点开触发器编辑器改这一条。
  const chip = flowEl('button', 'trig trig-edit', label);
  chip.type = 'button';
  chip.title = '编辑触发器 ' + label + (detail.length ? '：' + detail.join(' · ') : '');
  return chip;
}

// v4 的 trigger 是控制面里的一个入口，不是只读展示：每个 chip 旁边都能按
// 该触发器语义立即起一次 run（POST /runs 带 trigger.id/kind）。
function triggerActionButton(flow, trigger) {
  const run = flowEl('button', 'flow-trigger-run', '立即触发');
  run.type = 'button';
  run.title = '按这个触发器立即执行一次';
  run.onclick = function () { triggerFlowNow(flow, trigger, run); };
  return run;
}

function triggerFlowNow(flow, trigger, button) {
  if (button) button.disabled = true;
  const definitionPromise = api('/api/v1/flows/' + encodeURIComponent(flow.id) + '/definition');
  const targetsPromise = loadFlowTargets().catch(function () { return null; });
  Promise.all([definitionPromise, targetsPromise]).then(function (result) {
    const record = result[0] || {};
    const definition = record.definition !== undefined ? record.definition : record;
    // bindings 与「立即触发」共用同一套推导：唯一 provider 预填，多个就拒绝并
    // 提示先手动起 run 选（trigger 动作不替用户挑 provider）。
    const body = {
      flow: flow.id,
      trigger: { id: trigger.id, kind: trigger.kind }
    };
    if (!hasFixedBindings(definition)) body.bindings = gatherBindings(definition, result[1]);
    const version = definition.version || flow.version;
    if (version) body.version = version;
    return flowPost('/api/v1/runs', body);
  }).then(function (reply) {
    const runId = reply && reply.run_id;
    toast('已触发 ' + flow.id + (runId ? '，run ' + runId : ''), 'ok');
    refreshRuns();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('触发失败：' + error.message, 'err');
  }).finally(function () {
    if (button) button.disabled = false;
  });
}

function flowTriggerCell(flow) {
  const cell = flowEl('td');
  const list = flowEl('div', 'flow-triggers');
  const triggers = flow.triggers || [];
  triggers.forEach(function (trigger) {
    const line = flowEl('div', 'flow-trigger');
    const chip = triggerChip(trigger);
    chip.onclick = function () { openTriggerEditor(flow.id, trigger.id); };
    line.appendChild(chip);
    line.appendChild(triggerActionButton(flow, trigger));
    list.appendChild(line);
  });
  // 「+ 触发器」也走同一个编辑器：整份定义一起读、一起写。
  const add = flowEl('button', 'trig trig-add', '+ 触发器');
  add.type = 'button';
  add.title = '添加触发器';
  add.onclick = function () { openTriggerEditor(flow.id, null); };
  list.appendChild(add);
  cell.appendChild(list);
  return cell;
}

function flowIssueList(flow) {
  const box = flowEl('div', 'flow-issues');
  const issues = flow.issues || [];
  issues.slice(0, 3).forEach(function (issue) {
    const line = flowEl('div', 'flow-issue');
    if (issue.path) line.appendChild(flowEl('span', 'flow-issue-path', issue.path));
    line.appendChild(document.createTextNode(issue.detail || issue.code || '定义不合法'));
    box.appendChild(line);
  });
  if (issues.length > 3) box.appendChild(flowEl('div', 'flow-issue', '还有 ' + (issues.length - 3) + ' 条问题'));
  return box;
}

// 流名称在列表里最多显示 30 个字符：超了折成 …，完整名字留给 title 与 aria-label。
// 列表是固定布局、名称列吃剩余宽度，光靠 CSS 省略号会让同一个 id 在不同窗口宽度
// 下有时截、有时不截；这里按字数定死，长 id 也不再决定表格最小宽度。
const FLOW_NAME_LIMIT = 30;
const FLOW_DESC_LIMIT = 12;

function flowNameText(id) {
  const text = String(id === undefined || id === null ? '' : id);
  return text.length > FLOW_NAME_LIMIT ? text.slice(0, FLOW_NAME_LIMIT) + '…' : text;
}

function flowDescText(desc) {
  const text = String(desc === undefined || desc === null ? '' : desc);
  return text.length > FLOW_DESC_LIMIT ? text.slice(0, FLOW_DESC_LIMIT) + '…' : text;
}

function flowGroupRow(group) {
  const row = flowEl('tr', 'flow-group-row');
  const cell = flowEl('td');
  cell.colSpan = 8;
  const title = flowEl('span', 'flow-group-title', group.appName || group.app);
  const count = flowEl('span', 'flow-group-count', group.flows.length + ' 条 flow');
  cell.appendChild(title);
  cell.appendChild(count);
  row.appendChild(cell);
  return row;
}

function flowRow(flow) {
  const row = flowEl('tr');
  const nameCell = flowEl('td', 'flow-cell');
  const shownName = flowDisplayId(flow);
  const nameButton = flowEl('button', 'flow-name', flowNameText(shownName));
  nameButton.type = 'button';
  nameButton.title = shownName;
  nameButton.setAttribute('aria-label', '打开编排 ' + shownName);
  nameButton.onclick = function () { openFlowDocument(flow.id); };
  nameCell.appendChild(nameButton);
  const description = typeof flow.desc === 'string' ? flow.desc.trim() : '';
  if (description) {
    const desc = flowEl('div', 'flow-desc', flowDescText(description));
    desc.title = description;
    nameCell.appendChild(desc);
  }
  if (flow.valid === false) nameCell.appendChild(flowIssueList(flow));
  row.appendChild(nameCell);

  row.appendChild(flowEl('td', 'flow-version', flow.version || '--'));
  row.appendChild(flowArmedCell(flow));
  const validCell = flowEl('td');
  validCell.appendChild(flow.valid === false ? flowTag('无效', 'bad') : flowTag('有效', 'on'));
  row.appendChild(validCell);
  row.appendChild(flowTriggerCell(flow));
  row.appendChild(flowRunCell(flow));
  const updatedCell = flowEl('td', 'flow-updated', flowAgo(flow.updated_at));
  updatedCell.title = flowTime(flow.updated_at);
  row.appendChild(updatedCell);

  const actions = flowEl('td');
  const buttons = flowEl('div', 'flow-actions');
  if (flow.readOnly === true) {
    buttons.appendChild(rowActionButton({
      icon: 'copy', label: '复制到根', title: '应用自带的 flow 只读；复制到根级后再编辑',
      run: function () { copyAppFlow(flow); }
    }));
    buttons.appendChild(rowActionButton({
      icon: 'detail', label: '查看定义', title: '只读查看这份应用 flow 的定义',
      run: function () { openFlowDocument(flow.id); }
    }));
  } else {
    buttons.appendChild(rowActionButton({
      icon: 'edit', label: '编辑定义', title: '在 flow/2.0 编辑器里打开',
      run: function () { openFlowDocument(flow.id); }
    }));
  }
  buttons.appendChild(rowActionButton({
    icon: 'play', label: '执行一次', title: '用这份定义执行一次',
    run: function () { openRunDialog(flow.id); }
  }));
  // 只对最新一条 run 给暂停/恢复/继续（#831）：运行中能暂停；paused 按
  // pause_reason 决定是直接动作（manual/gate）还是先弹参数表单（human/wait）。
  const latest = latestRun(flow.id);
  const runAction = runLifecycle(latest) || listContinueAction(latest);
  if (runAction) {
    buttons.appendChild(rowActionButton({
      icon: runAction.icon,
      label: runAction.label + ' ' + latest.run_id,
      title: runAction.title,
      run: function () {
        if (runAction.kind === 'pause' || runAction.kind === 'continue') {
          actRun(latest.run_id, runAction.kind);
        } else {
          openListContinue(latest);
        }
      }
    }));
  }
  buttons.appendChild(rowActionButton({
    icon: 'history', label: '运行记录 ' + flow.id, title: '运行记录',
    run: function () { openRunHistory(flow.id); }
  }));
  // 「只看这个流的运行」与「运行记录」曾经共用 history 图标，操作列里出现
  // 两个一模一样的时钟；筛选入口统一放到运行子页签的「按流筛选」。
  if (flow.readOnly !== true) {
    buttons.appendChild(rowActionButton({
      icon: 'remove', label: '删除定义', title: '删除这份 flow 定义', danger: true,
      run: function () { deleteFlow(flow); }
    }));
  }
  actions.appendChild(buttons);
  row.appendChild(actions);
  return row;
}

// ---- 触发器开关（旧页的「启用/停用」） ------------------------------------
//
// armed 是 roster 行上的开关：停用后定时/周期触发器不再开火，手动起 run
// 不受影响。后端还没投影这个字段（armed === undefined）时不画开关，
// 免得页面显示一个「关着」但控制面并不认的假状态。

function flowArmedCell(flow) {
  const cell = flowEl('td', 'flow-armed');
  if (flow.armed === undefined || flow.armed === null) return cell;
  const on = flow.armed === true;
  const toggle = flowEl('button', 'flow-armed-switch' + (on ? ' on' : ''));
  toggle.type = 'button';
  toggle.setAttribute('role', 'switch');
  toggle.setAttribute('aria-checked', String(on));
  toggle.setAttribute('aria-label', (on ? '停用' : '启用') + '触发器 ' + flow.id);
  toggle.title = on
    ? '触发器已启用；点停用后触发器不再开火，手动执行不受影响'
    : '触发器已停用；点启用后才按定义开火，手动执行不受影响';
  toggle.onclick = function () { setFlowArmed(flow, !on, toggle); };
  cell.appendChild(toggle);
  cell.appendChild(flowEl('span', 'flow-armed-text', on ? '已启用' : '已停用'));
  return cell;
}

function setFlowArmed(flow, armed, button) {
  if (button) button.disabled = true;
  flowPost('/api/v1/flows/' + encodeURIComponent(flow.id) + '/armed', { armed: armed }, 'PUT').then(function (reply) {
    const next = reply && reply.armed !== undefined ? reply.armed === true : armed;
    toast((next ? '已启用触发器 ' : '已停用触发器 ') + flow.id, 'ok');
    refreshFlows();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast((armed ? '启用' : '停用') + '触发器失败：' + error.message, 'err');
  }).finally(function () {
    if (button) button.disabled = false;
  });
}

// ---- 最新运行 --------------------------------------------------------------

// run 详情用的是权威投影；把同一行写回列表快照，切回列表页时不会停在旧状态。
// 列表整体重拉由 openRunDetail 的 onClose（refreshRuns）负责。
function mergeRunIntoList(run) {
  if (!run || !run.run_id || !FLOW_LOADED) return;
  FLOW_RUNS = [run].concat((FLOW_RUNS || []).filter(function (row) {
    return row.run_id !== run.run_id;
  }));
}

// 编排列表只显示每条流最新的一条 run：queued_at 倒序取第一。
function latestRun(flowId) {
  return (FLOW_RUNS || [])
    .filter(function (run) { return run.flow === flowId; })
    .sort(function (left, right) {
      return String(right.queued_at || '').localeCompare(String(left.queued_at || ''));
    })[0] || null;
}

function flowRunCell(flow) {
  const cell = flowEl('td', 'flow-run-cell');
  const run = latestRun(flow.id);
  if (!run) {
    cell.appendChild(flowEl('span', 'muted', '无'));
    return cell;
  }
  const line = flowEl('div', 'flow-run');
  line.appendChild(runStateTag(run));
  line.appendChild(flowEl('span', 'flow-run-detail muted',
    flowDuration(run) + ' · ' + flowAgo(run.finished_at || run.queued_at)));
  cell.appendChild(line);
  return cell;
}

// 操作列的暂停/恢复只作用于最新一条 run：running → 暂停，手动暂停 → 恢复；
// gate/wait/interrupted 的暂停走各自审批/恢复入口，不在列表里直接切换。

// DELETE 运行数据的回复都是 {deleted, skipped}：全量和按流共用同一份 toast 口径。
function reportClearedRuns(reply) {
  const deleted = reply && Array.isArray(reply.deleted) ? reply.deleted : [];
  const skipped = reply && Array.isArray(reply.skipped) ? reply.skipped : [];
  toast('已清空 ' + deleted.length + ' 条运行记录', 'ok');
  if (skipped.length) toast(skipped.length + ' 条运行记录未清空（未结束或删除失败）', 'info');
}

// 清空运行记录：DELETE /api/v1/runs 默认只删已结束的 run；确认框里勾选
// 「同时清空未结束的运行」时带 include_active=true，由后端先取消再删除。
function clearAllRuns() {
  confirmAction({
    title: '清空运行数据',
    message: '删除已结束 run 的 journal、snapshot 与 blob。',
    confirmLabel: '清空数据',
    checkbox: {
      label: '同时清空未结束的运行（运行中、暂停、排队）',
      checked: false
    }
  }).then(function (choice) {
    if (!choice || !choice.ok) return;
    const url = '/api/v1/runs' + (choice.checked ? '?include_active=true' : '');
    return flowPost(url, undefined, 'DELETE').then(function (reply) {
      reportClearedRuns(reply);
      refreshFlows();
    }).catch(function (error) {
      if (String(error.message) === '需要登录') return;
      toast('清空运行数据失败：' + error.message, 'err');
    });
  });
}

// 按流清空运行记录：DELETE /api/v1/flows/{id}/runs 只处理这一条流，
// 其它流的记录不动；未结束的 run 同样只有勾选后才清。
function clearFlowRuns(flowId) {
  confirmAction({
    title: '清空这个流的运行数据？',
    message: '删除 flow ' + flowId + ' 已结束 run 的 journal、snapshot 与 blob。',
    confirmLabel: '清空数据',
    checkbox: {
      label: '同时清空未结束的运行（运行中、暂停、排队）',
      checked: false
    }
  }).then(function (choice) {
    if (!choice || !choice.ok) return;
    const url = '/api/v1/flows/' + encodeURIComponent(flowId) + '/runs' +
      (choice.checked ? '?include_active=true' : '');
    return flowPost(url, undefined, 'DELETE').then(function (reply) {
      reportClearedRuns(reply);
      refreshFlows();
    }).catch(function (error) {
      if (String(error.message) === '需要登录') return;
      toast('清空运行数据失败：' + error.message, 'err');
    });
  });
}

// ---- 新建 / 打开 / 删除定义 ------------------------------------------------

function openV4Editor(input, options) {
  options = options || {};
  // 在线校验 transport（#873）：后端是权威，编辑器在 debounce 后用它替换本地
  // 问题列表；请求失败时编辑器自己退回本地规则并注明「离线：本地规则」。
  if (!options.validate) {
    options.validate = function (doc) {
      return api('/api/v1/flows/validate', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(doc)
      }).then(function (result) {
        if (result && Array.isArray(result.issues)) return result.issues;
        return Array.isArray(result) ? result : [];
      });
    };
  }
  if (typeof window.openFlowV4Editor !== 'function') {
    toast('flow/2.0 编辑器没有加载', 'err');
    return null;
  }
  return window.openFlowV4Editor(input, options);
}

function openFlowDocument(flowId) {
  api('/api/v1/flows/' + encodeURIComponent(flowId) + '/definition').then(function (record) {
    const definition = record && record.definition !== undefined ? record.definition : record;
    const revision = record && record.revision ? record.revision : null;
    if (record && record.readOnly === true) {
      openReadOnlyFlow(definition, record);
      return;
    }
    const options = revision ? { revision: revision } : {};
    openV4Editor(definition, options);
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('打开流失败：' + error.message, 'err');
  });
}

function openReadOnlyFlow(definition, record) {
  const dialog = openDialog({
    title: '应用 flow（只读）',
    hint: (record.appName ? record.appName + ' 自带' : '由应用安装') + '的 flow 定义只读；可以复制到根级后再编辑。',
    width: 'min(760px, 96vw)'
  });
  const area = document.createElement('textarea');
  area.className = 'config-raw flow-readonly-doc';
  area.readOnly = true;
  area.value = JSON.stringify(definition, null, 2);
  dialog.body.appendChild(area);
  const copy = button('复制到根', '', function () {
    dialog.close();
    copyFlowDefinition(definition);
  });
  const close = button('关闭', 'ghost', function () { dialog.close(); });
  dialog.actions.appendChild(copy);
  dialog.actions.appendChild(close);
}

function copyAppFlow(flow) {
  api('/api/v1/flows/' + encodeURIComponent(flow.id) + '/definition').then(function (record) {
    const definition = record && record.definition !== undefined ? record.definition : record;
    copyFlowDefinition(definition, flow.flowName || '');
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('读取定义失败：' + error.message, 'err');
  });
}

function copyFlowDefinition(definition, suggested) {
  const taken = new Set((FLOW_ROSTER || []).map(function (flow) { return flow.id; }));
  const sourceId = String(definition && definition.id ? definition.id : '');
  const sourceFlow = (FLOW_ROSTER || []).find(function (flow) { return flow.id === sourceId; });
  const prefix = sourceFlow && sourceFlow.app ? sourceFlow.app + '.' : '';
  let base = String(suggested || sourceFlow && sourceFlow.flowName || sourceId);
  if (prefix && base.indexOf(prefix) === 0) base = base.slice(prefix.length);
  if (!base) base = 'copy';
  let id = base;
  let index = 2;
  while (taken.has(id)) {
    id = base + '-copy' + (index > 2 ? index : '');
    index += 1;
  }
  const copy = JSON.parse(JSON.stringify(definition || {}));
  copy.id = id;
  toast('已复制为 ' + id + '，保存后写入根级', 'info');
  openV4Editor(copy, {});
}

function emptyFlowDoc(id, version) {
  return {
    ir: 'flow/2.0',
    id: id,
    version: version,
    contract: {},
    interface: {},
    // A brand-new flow opens with one value node: an empty graph is rejected by
    // both the local and the daemon validator, and a blank canvas would greet
    // the operator with a red issue before they typed anything.
    graph: {
      nodes: [{ id: 'start', kind: 'value', out: {} }],
      edges: []
    },
    layout: { schema: 1, positions: { start: { x: 160, y: 160 } } }
  };
}

function openFlowCompose() {
  closeFlowAdd();
  // 新建不再先问 id/版本：直接进编辑器，这两项在文档属性里填；id 不合法
  // 时由保存路径上的校验兜底，不再维护第二份 id 规则。
  openV4Editor(emptyFlowDoc('', '0.1.0'), {});
}

function uploadFlowFile(file) {
  if (!file) return;
  const reader = new FileReader();
  reader.onload = function () {
    let definition;
    try {
      definition = JSON.parse(String(reader.result || ''));
    } catch (_) {
      toast('导入失败：文件不是合法 JSON', 'err');
      return;
    }
    if (!definition || typeof definition !== 'object' || Array.isArray(definition)) {
      toast('导入失败：flow 定义必须是 JSON 对象', 'err');
      return;
    }
    importFlowDefinition(definition);
  };
  reader.onerror = function () { toast('导入失败：读不了这个文件', 'err'); };
  reader.readAsText(file);
}

// 导入：校验通过就直接写控制面并刷新列表，不再先开编辑器。缺 id / 校验失败
// 才进编辑器修；同名定义要操作员确认后带 If-Match 覆盖。
function importFlowDefinition(definition) {
  if (!definition.id || typeof definition.id !== 'string') {
    toast('导入未写入：定义缺少 id，已打开编辑器', 'err');
    openImportedEditor(definition);
    return;
  }
  flowPost('/api/v1/flows/validate', definition, 'POST').then(function (result) {
    const issues = (result && result.issues) || [];
    if (issues.length) {
      const first = issues[0] && issues[0].detail ? issues[0].detail : '定义不合法';
      toast('导入校验未通过：' + first + '（共 ' + issues.length + ' 条），已打开编辑器', 'err');
      openImportedEditor(definition);
      return;
    }
    saveImportedFlow(definition);
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('导入校验失败：' + error.message, 'err');
  });
}

function openImportedEditor(definition) {
  try {
    openV4Editor(definition, {});
  } catch (error) {
    // 导入的是 v1 文档或结构不合法时，编辑器会拒绝并抛错。
    toast('导入失败：' + (error && error.message ? error.message : error), 'err');
  }
}

function saveImportedFlow(definition) {
  const id = definition.id;
  const row = FLOW_ROSTER.find(function (flow) { return flow.id === id; });
  if (!row) {
    putImportedFlow(definition, null);
    return;
  }
  confirmAction({
    title: '覆盖已有 flow 定义？',
    message: id + ' 已存在；导入会用文件里的定义覆盖它（revision ' + (row.revision || '未知') + '）。',
    confirmLabel: '覆盖',
    danger: true
  }).then(function (ok) {
    if (ok) putImportedFlow(definition, row.revision || null);
  });
}

// 写回整份定义：带上打开时的 revision 做 If-Match，过期由后端 409 拒绝覆盖。
function saveFlowDefinition(doc, revision) {
  const headers = revision ? { 'If-Match': revision } : null;
  return flowPost('/api/v1/flows/' + encodeURIComponent(doc.id) + '/definition', doc, 'PUT', headers);
}

function putImportedFlow(definition, revision) {
  saveFlowDefinition(definition, revision).then(function () {
    toast('已导入 ' + definition.id, 'ok');
    refreshFlows();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    if (error.status === 409) {
      toast('导入未写入：同名 flow 已存在或已被别人改动，刷新后重试', 'err');
      return;
    }
    toast('导入失败：' + error.message, 'err');
  });
}

function pickFlowFile() {
  closeFlowAdd();
  $('flowFile').click();
}

function toggleFlowAdd(event) {
  if (event) event.stopPropagation();
  const menu = $('flowAddMenu');
  const open = menu.classList.contains('hidden');
  menu.classList.toggle('hidden', !open);
  $('flowAdd').setAttribute('aria-expanded', String(open));
}

// boot.js 的全局 click / Escape 处理器会调用它；菜单不存在时也要安全。
function closeFlowAdd() {
  const menu = $('flowAddMenu');
  if (!menu) return;
  if (menu.classList.contains('hidden')) return;
  menu.classList.add('hidden');
  $('flowAdd').setAttribute('aria-expanded', 'false');
}

function deleteFlow(flow) {
  confirmAction({
    title: '删除 flow 定义？',
    message: flow.id + ' 的定义文件和该 flow 的全部运行记录（journal、snapshot、blob）会一起删除；未结束的 run 会先取消再删除。',
    confirmLabel: '删除',
    danger: true
  }).then(function (ok) {
    if (!ok) return;
    flowPost('/api/v1/flows/' + encodeURIComponent(flow.id), undefined, 'DELETE').then(function (reply) {
      const count = reply && reply.runs_deleted ? '（含 ' + reply.runs_deleted + ' 条运行记录）' : '';
      toast('已删除 ' + flow.id + count, 'ok');
      refreshFlows();
    }).catch(function (error) {
      if (String(error.message) === '需要登录') return;
      toast('删除失败：' + error.message, 'err');
    });
  });
}

// ---- 触发器编辑 ------------------------------------------------------------
//
// 触发器是 flow/2.0 定义的一部分：整份 definition 读出来，改
// `definition.interface.triggers`，再带 If-Match revision 整份写回。服务端
// 的列表是权威的，页面只做逐条校验；409 说明别处先改了，必须重新打开。

function definitionTriggers(definition) {
  const iface = definition && definition.interface;
  return iface && Array.isArray(iface.triggers) ? iface.triggers : [];
}

function triggerDraft(trigger) {
  const value = trigger || {};
  return {
    id: value.id || '',
    kind: value.kind === 'schedule' ? 'schedule' : 'interval',
    cron: value.cron || '',
    tz: value.tz || '',
    // 新行给一个能直接保存的默认周期；从 schedule 切到 interval 时也是它。
    every_secs: value.every_secs ? String(value.every_secs) : '3600'
  };
}

function triggerField(labelText, control) {
  const field = flowEl('label', 'trigger-field');
  field.appendChild(flowEl('span', 'trigger-field-name', labelText));
  field.appendChild(control);
  return field;
}

function triggerRow(draft, remove) {
  const row = flowEl('div', 'trigger-row');
  const idInput = document.createElement('input');
  idInput.type = 'text';
  idInput.value = draft.id;
  idInput.placeholder = '例如 every-hour';
  idInput.dataset.triggerId = '1';

  const kindSelect = document.createElement('select');
  ['schedule', 'interval'].forEach(function (kind) {
    const option = flowEl('option', null, kind);
    option.value = kind;
    kindSelect.appendChild(option);
  });
  kindSelect.value = draft.kind;
  kindSelect.dataset.triggerKind = '1';

  const cronInput = document.createElement('input');
  cronInput.type = 'text';
  cronInput.value = draft.cron;
  cronInput.placeholder = '0 0 3 * * *';
  cronInput.dataset.triggerCron = '1';

  const tzInput = document.createElement('input');
  tzInput.type = 'text';
  tzInput.value = draft.tz;
  tzInput.placeholder = '+08:00（可空）';
  tzInput.dataset.triggerTz = '1';

  const everyInput = document.createElement('input');
  everyInput.type = 'number';
  everyInput.min = '1';
  everyInput.max = '604800';
  everyInput.value = draft.every_secs;
  everyInput.dataset.triggerEvery = '1';

  const scheduleFields = flowEl('div', 'trigger-schedule');
  scheduleFields.appendChild(triggerField('cron（6 段：秒 分 时 日 月 周）', cronInput));
  scheduleFields.appendChild(triggerField('时区（+HH:MM / -HH:MM，可空）', tzInput));
  const intervalFields = flowEl('div', 'trigger-interval');
  intervalFields.appendChild(triggerField('间隔秒数（1–604800）', everyInput));

  // 两种 kind 的字段互斥：切换时整块隐藏，保存只写这个 kind 的字段。
  function syncKind() {
    const schedule = kindSelect.value === 'schedule';
    scheduleFields.hidden = !schedule;
    intervalFields.hidden = schedule;
  }
  kindSelect.onchange = syncKind;
  syncKind();

  const removeButton = flowEl('button', 'trigger-remove', '删除');
  removeButton.type = 'button';
  removeButton.title = '从保存的定义里删掉这条触发器';
  removeButton.onclick = remove;

  row.appendChild(triggerField('id', idInput));
  row.appendChild(triggerField('类型', kindSelect));
  row.appendChild(scheduleFields);
  row.appendChild(intervalFields);
  row.appendChild(removeButton);

  return {
    element: row,
    id: draft.id,
    focus: function () { idInput.focus(); },
    read: function () {
      const id = idInput.value.trim();
      if (!id) throw new Error('触发器 id 不能为空');
      const kind = kindSelect.value;
      const trigger = { id: id, kind: kind };
      if (kind === 'schedule') {
        const cron = cronInput.value.trim();
        if (cron.split(/\s+/).length !== 6) {
          throw new Error('触发器 ' + id + ' 的 cron 必须是 6 段（秒 分 时 日 月 周）');
        }
        trigger.cron = cron;
        const tz = tzInput.value.trim();
        if (tz && !FLOW_TZ_PATTERN.test(tz)) {
          throw new Error('触发器 ' + id + ' 的时区必须是 +HH:MM 或 -HH:MM');
        }
        if (tz) trigger.tz = tz;
      } else {
        const secs = Number(everyInput.value);
        if (!Number.isInteger(secs) || secs < 1 || secs > 604800) {
          throw new Error('触发器 ' + id + ' 的间隔秒数必须是 1–604800 的整数');
        }
        trigger.every_secs = secs;
      }
      return trigger;
    }
  };
}

function openTriggerEditor(flowId, triggerId) {
  api('/api/v1/flows/' + encodeURIComponent(flowId) + '/definition').then(function (record) {
    const definition = record && record.definition !== undefined ? record.definition : record;
    const revision = record && record.revision ? record.revision : null;
    const dialog = openDialog({
      title: '触发器 · ' + flowId,
      className: 'trigger-dialog',
      width: 'min(680px, 96vw)'
    });
    const list = flowEl('div', 'trigger-fields');
    dialog.body.appendChild(list);
    const error = flowEl('p', 'dialog-error');
    error.hidden = true;
    dialog.body.appendChild(error);
    const rows = [];
    function addDraft(draft, focus) {
      let handle = null;
      handle = triggerRow(draft, function () {
        const at = rows.indexOf(handle);
        if (at >= 0) rows.splice(at, 1);
        handle.element.remove();
      });
      rows.push(handle);
      list.appendChild(handle.element);
      if (focus) handle.focus();
      return handle;
    }
    definitionTriggers(definition).forEach(function (trigger) { addDraft(triggerDraft(trigger), false); });
    // 从「+ 触发器」进来时直接带一行可填的触发器，不再先给空弹框再点一次
    // 弹框里的「+ 触发器」；编辑已有条目时不加空行。
    if (!triggerId) addDraft(triggerDraft(null), true);
    const focused = rows.filter(function (row) { return triggerId && row.id === triggerId; })[0];
    if (focused) focused.focus();

    const cancel = button('取消', 'ghost', function () { dialog.close(); });
    const add = button('+ 触发器', 'ghost', function () { addDraft(triggerDraft(null), true); });
    const save = button('保存', '', function () {
      error.hidden = true;
      let next;
      try {
        next = rows.map(function (row) { return row.read(); });
        const seen = {};
        next.forEach(function (trigger) {
          if (seen[trigger.id]) throw new Error('触发器 id 重复：' + trigger.id);
          seen[trigger.id] = true;
        });
      } catch (failure) {
        error.textContent = failure.message;
        error.hidden = false;
        return;
      }
      save.disabled = true;
      cancel.disabled = true;
      // 写回整份定义：只替换触发器列表，其余字段原样保留。
      const nextDefinition = JSON.parse(JSON.stringify(definition));
      if (!nextDefinition.interface || typeof nextDefinition.interface !== 'object') nextDefinition.interface = {};
      nextDefinition.interface.triggers = next;
      saveFlowDefinition(nextDefinition, revision).then(function () {
        toast('已保存 ' + next.length + ' 条触发器', 'ok');
        dialog.close();
        refreshFlows();
      }).catch(function (failure) {
        if (String(failure.message) === '需要登录') return;
        error.textContent = failure.status === 409
          ? '定义已被别处修改，请重新打开触发器编辑器'
          : '保存失败：' + failure.message;
        error.hidden = false;
        save.disabled = false;
        cancel.disabled = false;
      });
    });
    dialog.actions.appendChild(add);
    dialog.actions.appendChild(cancel);
    dialog.actions.appendChild(save);
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('触发器加载失败：' + error.message, 'err');
  });
}

// ---- HTTP 小工具 -----------------------------------------------------------

async function flowPost(path, body, method, extraHeaders) {
  const options = {
    method: method || 'POST',
    credentials: 'same-origin',
    headers: authHeaders(extraHeaders)
  };
  // 只有带 JSON 的调用才声明 Content-Type；无 body 的 POST/DELETE 不声明。
  if (body !== undefined) {
    options.headers = authHeaders(Object.assign({ 'Content-Type': 'application/json' }, extraHeaders || {}));
    options.body = JSON.stringify(body);
  }
  return boundedFetch(path, options, async function (response) {
    if (response.status === 401) {
      showLogin();
      throw new Error('需要登录');
    }
    if (!response.ok) {
      const refusal = await refusalOf(response);
      const error = new Error(refusal.message);
      error.status = response.status;
      error.data = refusal.data;
      error.code = refusal.code;
      error.path = refusal.path;
      throw error;
    }
    return response.json();
  });
}

// ---- 运行状态 --------------------------------------------------------------

function runStateTag(run) {
  return flowTag(RUN_STATE_TEXT[run.status] || run.status, RUN_TAG[run.status] || 'off');
}

function nodeStateTag(node) {
  return flowTag(NODE_STATE_TEXT[node.state] || node.state, NODE_TAG[node.state] || 'off');
}

// ---- 运行记录对话框（旧页的操作列入口） -----------------------------------
//
// 列表只给摘要；历史弹框按流单独拉最近 200 条（与列表同一个上限），
// 在弹框里就能看详情、暂停/恢复、删记录。

function runHistoryUrl(flowId) {
  return '/api/v1/runs?limit=' + FLOW_RUN_LIMIT + '&flow=' + encodeURIComponent(flowId);
}

function openRunHistory(flowId) {
  if (RUN_HISTORY) RUN_HISTORY.dialog.close();
  const dialog = openDialog({
    title: '运行记录 · ' + flowId,
    hint: '按排队时间倒序，最多显示最近 ' + FLOW_RUN_LIMIT + ' 条；清空时可勾选一并清空未结束的 run。',
    className: 'run-history-dialog',
    width: 'min(720px, 96vw)',
    onClose: function () {
      if (RUN_HISTORY && RUN_HISTORY.dialog === dialog) RUN_HISTORY = null;
    }
  });
  const box = flowEl('div', 'run-history');
  dialog.body.appendChild(box);
  const clear = button('清空', 'ghost', function () { clearFlowRuns(flowId); });
  clear.title = '清空运行记录（默认只清已结束的；未结束的可勾选一并清空）';
  dialog.actions.appendChild(clear);
  dialog.actions.appendChild(button('关闭', 'ghost', function () { dialog.close(); }));
  RUN_HISTORY = { flow: flowId, dialog: dialog, box: box, runs: [], loading: false };
  box.appendChild(flowEl('p', 'run-empty', '正在加载运行记录…'));
  refreshRunHistory();
}

function refreshRunHistory() {
  const state = RUN_HISTORY;
  if (!state || state.loading) return Promise.resolve();
  state.loading = true;
  return api(runHistoryUrl(state.flow)).then(function (data) {
    if (!RUN_HISTORY || RUN_HISTORY !== state) return;
    state.runs = runListOf(data).sort(function (left, right) {
      return String(right.queued_at || '').localeCompare(String(left.queued_at || ''));
    });
    renderRunHistory();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    if (!RUN_HISTORY || RUN_HISTORY !== state) return;
    state.box.textContent = '';
    state.box.appendChild(flowEl('p', 'dialog-error', '运行记录加载失败：' + error.message));
    toast('运行记录加载失败：' + error.message, 'err');
  }).finally(function () {
    state.loading = false;
  });
}

function renderRunHistory() {
  const state = RUN_HISTORY;
  if (!state) return;
  state.box.textContent = '';
  const runs = state.runs || [];
  if (!runs.length) {
    state.box.appendChild(flowEl('p', 'run-empty', '这个流还没有运行记录。'));
    return;
  }
  const table = flowEl('table', 'run-history-table');
  const head = flowEl('thead');
  const headRow = flowEl('tr');
  ['状态', '排队', '耗时', '触发器', '操作'].forEach(function (label) {
    headRow.appendChild(flowEl('th', null, label));
  });
  head.appendChild(headRow);
  table.appendChild(head);
  const body = flowEl('tbody');
  runs.forEach(function (run) {
    const row = flowEl('tr');
    const statusCell = flowEl('td');
    statusCell.appendChild(runStateTag(run));
    if (run.partial) statusCell.appendChild(flowTag('部分成功', 'warn'));
    row.appendChild(statusCell);
    const queued = flowEl('td', 'run-history-time', flowTime(run.queued_at));
    queued.title = run.queued_at || '';
    row.appendChild(queued);
    row.appendChild(flowEl('td', 'run-history-time', flowDuration(run)));
    const triggerCell = flowEl('td', 'run-history-trigger', triggerLabel(run.trigger));
    triggerCell.title = triggerCell.textContent;
    row.appendChild(triggerCell);

    const actions = flowEl('td');
    const buttons = flowEl('div', 'flow-actions');
    buttons.appendChild(rowActionButton({
      icon: 'graph', label: '查看运行图 ' + run.run_id, title: '查看运行图',
      run: function () { openRunGraph(run); }
    }));
    buttons.appendChild(rowActionButton({
      icon: 'detail', label: '查看运行详情 ' + run.run_id, title: '查看运行详情',
      run: function () { openRunDetail(run.run_id); }
    }));
    const lifecycle = runLifecycle(run);
    if (lifecycle) {
      buttons.appendChild(rowActionButton({
        icon: lifecycle.icon,
        label: lifecycle.label + ' ' + run.run_id,
        title: lifecycle.kind === 'pause'
          ? '暂停这条运行（已派发的节点继续收尾）'
          : '继续这条手动暂停的运行',
        run: function () { actRun(run.run_id, lifecycle.kind); }
      }));
    }
    buttons.appendChild(rowActionButton({
      icon: 'remove', danger: true,
      label: '删除运行记录 ' + run.run_id,
      title: isTerminalStatus(run.status) ? '删除记录' : '运行中不可删除',
      disabled: !isTerminalStatus(run.status),
      run: function () { deleteRun(run); }
    }));
    actions.appendChild(buttons);
    row.appendChild(actions);
    body.appendChild(row);
  });
  table.appendChild(body);
  state.box.appendChild(table);
}

// ---- 只读运行图（#898） ----------------------------------------------------
//
// 入口在「运行记录」的行操作：眼睛是运行详情弹框，图图标是这张只读图。图页
// 不做任何写操作，只把定义画出来、按 run 状态着色、点节点看输入/输出；要
// 审批/暂停/删除仍然回运行详情弹框。

const RUN_VIEW_POLL_MS = 1000;
// 暂停的 run 只有别人的入口会改状态（提交/取消/恢复），没必要按运行中的节奏
// 去问；2 秒一次足够（#909 验收）。
const RUN_VIEW_POLL_PAUSED_MS = 2000;
const RUN_GRAPH_ZOOM_MIN = 0.25;
const RUN_GRAPH_ZOOM_MAX = 2.5;
let RUN_GRAPH_DRAG = null;

function openRunGraph(run) {
  if (!run || !run.run_id) return;
  // 运行记录是「选一条看」的入口：打开图就把它关掉，别让弹框压在图上（#908）。
  if (RUN_HISTORY) RUN_HISTORY.dialog.close();
  // 运行详情弹框和运行图共用一条 run 事件流：先关掉另一侧，避免两条流。
  if (RUN_DIALOG && RUN_DIALOG.active) RUN_DIALOG.close();
  closeRunGraph();
  const page = document.getElementById('flowRunGraph');
  if (!page) return;
  RUN_GRAPH = {
    id: run.run_id,
    flow: run.flow,
    run: run,
    definition: null,
    selection: null,
    tab: null,
    // #902：下钻位置。path 是复合节点 id 链，iteration 是每个递归节点选中的
    // 帧号（数字或 'all'）；parent 记录从子 run 返回父 run 的去处。
    path: [],
    iteration: {},
    parent: null,
    viewport: { x: 20, y: 20, zoom: 1 },
    boxes: null,
    error: '',
    refreshing: false
  };
  page.classList.remove('hidden');
  document.documentElement.classList.add('frg-open');
  bindRunGraphCanvas();
  renderRunGraph();
  loadRunGraphDefinition();
  // 终态 run 不会再有事件，直接拉一次完整投影即可。
  if (!isTerminalStatus(run.status)) startRunStream(run.run_id);
  // 运行记录的行是列表投影（没有 nodes）；先拉一次完整投影，SSE 快照到了再覆盖。
  refreshRunGraph();
  if (!isTerminalStatus(run.status)) startRunViewPoll();
}

function closeRunGraph() {
  if (!RUN_GRAPH) return;
  RUN_GRAPH = null;
  RUN_GRAPH_DRAG = null;
  stopRunStream();
  stopRunViewPoll();
  const page = document.getElementById('flowRunGraph');
  if (page) page.classList.add('hidden');
  const side = document.getElementById('frgSide');
  if (side) {
    side.classList.add('hidden');
    side.textContent = '';
  }
  document.documentElement.classList.remove('frg-open');
}

function openRunGraphDetail() {
  if (!RUN_GRAPH) return;
  const runId = RUN_GRAPH.id;
  closeRunGraph();
  openRunDetail(runId);
}

function loadRunGraphDefinition() {
  const state = RUN_GRAPH;
  if (!state || !state.id) {
    if (state) {
      state.error = '这条运行没有 id，读不到起跑文档快照';
      renderRunGraph();
    }
    return;
  }
  api('/api/v1/runs/' + encodeURIComponent(state.id) + '/definition').then(function (record) {
    if (!RUN_GRAPH || RUN_GRAPH !== state) return;
    state.definition = record && record.definition !== undefined ? record.definition : record;
    state.error = '';
    renderRunGraph();
    requestAnimationFrameSafe(function () {
      if (RUN_GRAPH === state) fitRunGraph();
    });
  }).catch(function (error) {
    if (!RUN_GRAPH || RUN_GRAPH !== state) return;
    if (String(error.message) === '需要登录') return;
    state.error = '起跑文档快照读取失败：' + error.message;
    renderRunGraph();
  });
}

function refreshRunGraph() {
  const state = RUN_GRAPH;
  if (!state || state.refreshing) return Promise.resolve();
  state.refreshing = true;
  return api('/api/v1/runs/' + encodeURIComponent(state.id)).then(function (run) {
    if (!RUN_GRAPH || RUN_GRAPH !== state || !run) return;
    // 轮询拿回同一份投影时什么都不重画：静置的图页不该每秒重绘（#909）。
    //
    // 「没变」的前提是上一次拿到的就是完整投影：运行记录的行没有 `nodes`，
    // 不能拿它跟完整投影比较，否则打开图的第一帧会停在全灰的列表视图上（#912）。
    const unchanged = projectionUnchanged(state.run, run);
    state.run = run;
    if (unchanged) {
      tickDurations();
      return;
    }
    mergeRunIntoList(run);
    renderRunGraph();
    if (isTerminalStatus(run.status)) {
      stopRunStream();
      stopRunViewPoll();
    }
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    if (!RUN_GRAPH || RUN_GRAPH !== state) return;
    state.error = '运行刷新失败：' + error.message;
    renderRunGraph();
  }).finally(function () {
    state.refreshing = false;
  });
}

function requestAnimationFrameSafe(callback) {
  if (typeof window.requestAnimationFrame === 'function') window.requestAnimationFrame(callback);
  else setTimeout(callback, 0);
}

function runGraphViewportTransform(viewport) {
  const target = viewport || RUN_GRAPH && RUN_GRAPH.viewport || { x: 0, y: 0, zoom: 1 };
  return 'translate(' + target.x + ',' + target.y + ') scale(' + target.zoom + ')';
}

function applyRunGraphViewport() {
  const group = document.getElementById('frgViewport');
  if (group && RUN_GRAPH) group.setAttribute('transform', runGraphViewportTransform(RUN_GRAPH.viewport));
  updateRunGraphMinimapView();
}

function runGraphCanvasHtml(state) {
  const canvas = document.getElementById('frgCanvas');
  const empty = document.getElementById('frgEmpty');
  if (!canvas || !empty) return;
  if (!state.definition) {
    canvas.textContent = '';
    empty.hidden = false;
    empty.textContent = state.error || '正在加载运行图…';
    return;
  }
  const rendered = window.FlowRunCanvas.render(state.definition, state.run, state.selection, {
    path: state.path || [],
    iteration: state.iteration || {}
  });
  state.boxes = rendered.boxes;
  // 内联展开以后画布上有好几层的节点：记住每个节点在哪一层，抽屉才取得到它的
  // 运行数据（递归里的子节点在别的帧上）。
  state.paths = rendered.paths || {};
  canvas.innerHTML =
    '<g id="frgViewport" transform="' + runGraphViewportTransform(state.viewport) + '">' + rendered.html + '</g>';
  empty.hidden = !rendered.empty;
  if (rendered.empty) empty.textContent = '这份定义还没有节点；运行记录仍然可以查看。';
  renderRunGraphMinimap();
}

/// 节点所在的层路径：内联展开的容器 body 里的节点用它自己那层的路径取数据，
/// 其余就用当前下钻路径。
function runGraphNodePath(state, nodeId) {
  const paths = state && state.paths;
  if (paths && paths[nodeId]) return paths[nodeId];
  return (state && state.path) || [];
}

/// 画布右下角的小地图：节点小矩形 + 当前视口高亮框。点一下把视口挪过去。
function renderRunGraphMinimap() {
  const state = RUN_GRAPH;
  const svg = document.getElementById('frgMini');
  const canvas = document.getElementById('frgCanvas');
  if (!state || !svg || !canvas) return;
  const rect = canvas.getBoundingClientRect();
  // 记住画布尺寸：拖动时每帧都读一次 DOM 会逼着重排。
  state.miniSize = { width: rect.width, height: rect.height };
  const view = state.boxes
    ? window.FlowRunCanvas.minimap(state.boxes, state.viewport, rect)
    : null;
  if (!view) {
    state.miniView = null;
    svg.setAttribute('hidden', '');
    svg.textContent = '';
    return;
  }
  state.miniView = view;
  svg.removeAttribute('hidden');
  svg.setAttribute('viewBox', [view.view.x, view.view.y, view.view.w, view.view.h].join(' '));
  svg.innerHTML =
    view.nodes
      .map(function (box) {
        return (
          '<rect class="frg-mini-node" x="' + box.x + '" y="' + box.y +
          '" width="' + box.w + '" height="' + box.h + '" rx="10"></rect>'
        );
      })
      .join('') +
    '<rect class="frg-mini-view" x="' + view.rect.x + '" y="' + view.rect.y +
    '" width="' + view.rect.w + '" height="' + view.rect.h + '"></rect>';
}

/// 拖/缩时只挪小地图上那个高亮框，不重画整张小地图。
function updateRunGraphMinimapView() {
  const state = RUN_GRAPH;
  const svg = document.getElementById('frgMini');
  if (!state || !svg || !state.miniView) return;
  const frame = svg.querySelector('.frg-mini-view');
  if (!frame) return;
  const size = state.miniSize || { width: 900, height: 600 };
  const rect = window.FlowRunCanvas.viewportRect(state.viewport, size);
  // 视口挪出了小地图的 viewBox 就整张重画：只挪高亮框会被裁掉，看着像视口丢了。
  const view = state.miniView.view;
  const outside =
    rect.x < view.x ||
    rect.y < view.y ||
    rect.x + rect.w > view.x + view.w ||
    rect.y + rect.h > view.y + view.h;
  if (outside) {
    renderRunGraphMinimap();
    return;
  }
  frame.setAttribute('x', rect.x);
  frame.setAttribute('y', rect.y);
  frame.setAttribute('width', rect.w);
  frame.setAttribute('height', rect.h);
}

/// 把小地图上的点换算成画布世界坐标（`xMidYMid meet` 的逆映射）。
function runGraphMinimapWorld(event) {
  const svg = document.getElementById('frgMini');
  if (!svg || typeof svg.getBoundingClientRect !== 'function') return null;
  const rect = svg.getBoundingClientRect();
  if (!rect.width || !rect.height) return null;
  const box = String(svg.getAttribute('viewBox') || '')
    .split(/\s+/)
    .map(Number);
  if (box.length !== 4 || !(box[2] > 0) || !(box[3] > 0)) return null;
  const scale = Math.min(rect.width / box[2], rect.height / box[3]);
  if (!(scale > 0)) return null;
  return {
    x: box[0] + (event.clientX - rect.left - (rect.width - box[2] * scale) / 2) / scale,
    y: box[1] + (event.clientY - rect.top - (rect.height - box[3] * scale) / 2) / scale
  };
}

/// 把某个世界坐标点挪到画布正中（小地图点选用）。
function centerRunGraphOn(x, y) {
  const state = RUN_GRAPH;
  const canvas = document.getElementById('frgCanvas');
  if (!state || !canvas) return;
  const rect = canvas.getBoundingClientRect();
  const zoom = state.viewport.zoom > 0 ? state.viewport.zoom : 1;
  state.viewport.x = rect.width / 2 - x * zoom;
  state.viewport.y = rect.height / 2 - y * zoom;
  applyRunGraphViewport();
}

/// 缩放：默认绕画布中心，滚轮会传指针位置进来。上限/下限之外就停住。
function zoomRunGraph(factor, anchorX, anchorY) {
  const state = RUN_GRAPH;
  const canvas = document.getElementById('frgCanvas');
  if (!state || !canvas) return;
  const anchored = typeof anchorX === 'number' && typeof anchorY === 'number';
  const rect = anchored ? null : canvas.getBoundingClientRect();
  const px = anchored ? anchorX : rect.width / 2;
  const py = anchored ? anchorY : rect.height / 2;
  const viewport = state.viewport;
  const next = Math.max(
    RUN_GRAPH_ZOOM_MIN,
    Math.min(RUN_GRAPH_ZOOM_MAX, viewport.zoom * factor)
  );
  if (!(next > 0) || next === viewport.zoom) return;
  const ratio = next / viewport.zoom;
  viewport.x = px - (px - viewport.x) * ratio;
  viewport.y = py - (py - viewport.y) * ratio;
  viewport.zoom = next;
  applyRunGraphViewport();
}

/// 工具条上的「＋ / －」：传倍数，和键盘快捷键同一套量纲。
function zoomRunGraphBy(factor) {
  zoomRunGraph(factor);
}

function renderRunGraph() {
  const state = RUN_GRAPH;
  if (!state) return;
  const flow = document.getElementById('frgFlow');
  const version = document.getElementById('frgVersion');
  const runId = document.getElementById('frgRunId');
  const status = document.getElementById('frgStatus');
  const time = document.getElementById('frgTime');
  const error = document.getElementById('frgError');
  if (flow) flow.textContent = state.flow || '--';
  if (version) version.textContent = state.run && state.run.version ? 'v' + state.run.version : '';
  if (runId) runId.textContent = state.id;
  if (status) {
    status.textContent = '';
    const record = state.run && state.run.status ? state.run : null;
    if (record) status.appendChild(runStateTag(record));
    else status.appendChild(flowEl('span', 'frg-loading', '读取中…'));
  }
  if (time) {
    time.textContent = state.run
      ? (flowTime(state.run.queued_at) + ' · ' + flowDuration(state.run))
      : '';
  }
  if (error) {
    error.hidden = !state.error;
    error.textContent = state.error || '';
  }
  const pause = document.getElementById('frgPause');
  if (pause) {
    const run = state.run || {};
    const reason = run.pause_reason;
    // 兜底轮询每秒都会调进来；内容没变就别重建——按钮被换掉的瞬间点下去会丢
    // （「点两次才弹」就是这么来的，见 #909）。
    const signature = [run.status, reason, run.pause_node].join('|');
    if (pause.dataset.pauseSignature !== signature) {
      pause.dataset.pauseSignature = signature;
      pause.textContent = reason
        ? '暂停：' + (PAUSE_TEXT[reason] || reason) +
          (run.pause_node ? ' · ' + run.pause_node : '')
        : '';
      // 提示末尾直接给下一步动作（#906）：gate 是「审批」，其余暂停是「继续」。
      const step = reason && run.status === 'paused' ? pauseAction(reason) : null;
      if (step) {
        const action = button(step.label, 'frg-pause-action', function () {
          runGraphContinue();
        });
        action.title = step.label === '审批'
          ? '提交这次审批后继续'
          : '继续这条暂停的运行';
        pause.appendChild(action);
      }
    }
    pause.hidden = !reason;
  }
  runGraphCanvasHtml(state);
  renderRunGraphCrumbs(state);
  renderRunGraphActions(state);
  renderRunGraphPanel();
  if (state.selection) ensureRunGraphNodeVisible(state.selection);
}

/// 图页顶部与标题条上的操作（#906）。
///
/// 设计：状态徽标旁边只在暂停时出现「继续」，有表单就弹框填；暂停 / 取消 /
/// 删除这类一次性动作放右侧动作组，和「定位 / 运行详情 / 关闭」同排。表单与
/// 提交逻辑复用运行详情那份 `pausePanel`，只有一份实现。
function renderRunGraphActions(state) {
  const run = state.run;
  const pauseBtn = document.getElementById('frgPauseBtn');
  const cancelBtn = document.getElementById('frgCancelBtn');
  const deleteBtn = document.getElementById('frgDeleteBtn');
  if (pauseBtn) pauseBtn.hidden = !(run && run.status === 'running');
  if (cancelBtn) cancelBtn.hidden = !(run && (run.status === 'running' || run.status === 'queued' || run.status === 'parked'));
  if (deleteBtn) deleteBtn.hidden = !(run && isTerminalStatus(run.status));
}

/// 这次暂停是不是「有数据要填」：gate / 等数据 / 等信号 / 中断裁决 / journal 超限。
/// 暂停原因决定「继续」这一步要什么（#906 / #916）：`form` 类要先填数据弹框，
/// `manual` 直接继续。提示末尾的按钮文案也取这里，新增原因只改一张表。
const PAUSE_ACTIONS = {
  gate: { label: '审批', form: true },
  wait_input: { label: '继续', form: true },
  wait: { label: '继续', form: true },
  interrupted: { label: '继续', form: true },
  journal_limit: { label: '继续', form: true },
  manual: { label: '继续', form: false }
};

function pauseAction(reason) {
  return Object.prototype.hasOwnProperty.call(PAUSE_ACTIONS, reason) ? PAUSE_ACTIONS[reason] : null;
}

function hasPauseForm(run) {
  const action = run && run.status === 'paused' ? pauseAction(run.pause_reason) : null;
  return !!action && action.form;
}

function runGraphContinue() {
  const state = RUN_GRAPH;
  const run = state && state.run;
  if (!run) return;
  if (!hasPauseForm(run)) {
    actRun(run.run_id, 'continue');
    return;
  }
  openRunContinue(run);
}

/// 「继续」弹框：复用运行详情的暂停面板（表单 + 提交动作），提交后图自动刷新。
function openRunContinue(run) {
  if (RUN_CONTINUE && RUN_CONTINUE.active) RUN_CONTINUE.close();
  const dialog = openDialog({
    title: '继续运行',
    hint: 'run ' + run.run_id + (run.pause_node ? ' 停在节点 ' + run.pause_node : ' 已暂停') + '，填好后提交即可继续。',
    className: 'run-continue-dialog',
    width: '560px',
    onClose: function () {
      if (RUN_CONTINUE && RUN_CONTINUE.close === dialog.close) RUN_CONTINUE = null;
    }
  });
  dialog.body.appendChild(pausePanel(run, RUN_GRAPH && RUN_GRAPH.definition));
  mountOutputClamps(dialog.body);
  dialog.actions.appendChild(button('关闭', 'ghost', function () { dialog.close(); }));
  RUN_CONTINUE = { active: true, close: dialog.close };
}

function runGraphPause() {
  const run = RUN_GRAPH && RUN_GRAPH.run;
  if (run) actRun(run.run_id, 'pause');
}

function runGraphCancel() {
  const run = RUN_GRAPH && RUN_GRAPH.run;
  if (run) cancelRun(run);
}

function runGraphDelete() {
  const run = RUN_GRAPH && RUN_GRAPH.run;
  if (run) deleteRun(run);
}

let RUN_CONTINUE = null;

/// 面包屑的内容签名：路径与父 run。迭代选择器已从运行图移走，签名不再追帧号。
function runGraphCrumbsSignature(state) {
  const path = state.path || [];
  return [state.id, path.join('/'), state.parent ? state.parent.id : ''].join('|');
}

/// 面包屑：`流 › io › numbers`；根层没有可回路径时整条收起。
function renderRunGraphCrumbs(state) {
  const box = document.getElementById('frgCrumbs');
  if (!box) return;
  if (!state || !state.definition) {
    box.textContent = '';
    box.hidden = true;
    if (state) state.crumbsSignature = '';
    return;
  }
  // 运行中的 SSE 每帧都会重画；内容（路径 / 帧选择 / 帧列表）没变就不重建。
  // 循环跑出新帧时内容确实变了，选择器会刷新——下拉框这时可能被关掉，是这
  // 种「边跑边看」下可接受的代价。
  const signature = runGraphCrumbsSignature(state);
  if (state.crumbsSignature === signature) return;
  state.crumbsSignature = signature;
  box.textContent = '';
  const path = state.path || [];
  // 根层没有路径可回，也没有迭代选择器了：整条面包屑收起来，把画布让出来。
  if (!path.length && !state.parent) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const crumb = function (label, depth) {
    const isLast = depth === path.length;
    const element = document.createElement(isLast ? 'span' : 'button');
    element.className = 'frg-crumb' + (isLast ? ' is-current' : '');
    element.textContent = label;
    if (isLast) element.setAttribute('aria-current', 'step');
    if (!isLast) {
      element.type = 'button';
      element.title = '回到这一层';
      element.onclick = function () { leaveRunGraphTo(depth); };
    }
    box.appendChild(element);
  };
  crumb(state.flow || '流', 0);
  path.forEach(function (id, depth) { crumb(id, depth + 1); });
  // 尾部（返回父 run + 迭代选择器）共用一个右对齐容器，别让两个
  // `margin-left:auto` 抢同一段空白。
  const tail = flowEl('span', 'frg-crumb-tail');
  if (state.parent) {
    const back = flowEl('button', 'frg-crumb is-back', '← ' + (state.parent.flow || '父 run'));
    back.type = 'button';
    back.title = '回到 ' + state.parent.id;
    back.onclick = function () { returnToParentRun(); };
    tail.appendChild(back);
  }
  if (tail.childNodes.length) box.appendChild(tail);
}

/// 某个节点自己那层的观察位置：抽屉、输入页、子 run 都按它取数据。
function runGraphNodeView(state, nodeId) {
  return {
    path: runGraphNodePath(state, nodeId),
    iteration: (state && state.iteration) || {}
  };
}

/// 节点自己那层路径 / 帧号下的节点视图；选「全部迭代」时退回按逻辑 id 聚合（#902）。
function runGraphNode(run, nodeId) {
  if (!RUN_GRAPH) return null;
  const view = runGraphNodeView(RUN_GRAPH, nodeId);
  return window.FlowRunCanvas.nodeAt(
    run, RUN_GRAPH.definition, view.path, view.iteration, nodeId);
}

/// 进入复合节点：region / recursion 有体内节点，subflow 去子 run。
function enterRunGraphNode(nodeId) {
  const state = RUN_GRAPH;
  if (!state || !state.definition) return;
  const path = runGraphNodePath(state, nodeId);
  const body = window.FlowRunCanvas.bodyAt(state.definition, path);
  const node = (body.nodes || []).find(function (candidate) { return candidate.id === nodeId; });
  if (!node) return;
  if (node.kind === 'subflow') {
    openRunGraphChild(node);
    return;
  }
  if (!window.FlowRunCanvas.drillable(node)) return;
  state.path = path.concat([nodeId]);
  if (node.kind === 'recursion') {
    // 进入递归默认落在最新一帧，而不是「全部」：抽屉里能看到具体某次的数据。
    const frames = window.FlowRunCanvas.iterations(
      state.run, state.definition, path, state.iteration, node.id);
    const latest = frames.length ? frames[frames.length - 1] : 1;
    state.iteration = Object.assign({}, state.iteration, { [node.id]: latest });
  }
  state.selection = null;
  state.tab = null;
  renderRunGraph();
  requestAnimationFrameSafe(fitRunGraph);
}

/// 回到路径的第 `depth` 层（0 = 根）。
function leaveRunGraphTo(depth) {
  const state = RUN_GRAPH;
  if (!state) return;
  state.path = (state.path || []).slice(0, Math.max(0, depth));
  state.selection = null;
  state.tab = null;
  renderRunGraph();
  requestAnimationFrameSafe(fitRunGraph);
}

/// 打开 subflow 的子 run：子 run id 与引擎的 `child_run_id` 同构。
function openRunGraphChild(node) {
  const state = RUN_GRAPH;
  if (!state || !node) return;
  const view = runGraphNodeView(state, node.id);
  const key = window.FlowRunCanvas.eventKeyAt(
    state.run, state.definition, view.path, view.iteration, node.id);
  const current = state.run && state.run.nodes ? state.run.nodes[key] : null;
  const attempts = current && current.attempts ? current.attempts : 1;
  const childId = window.FlowRunCanvas.childRunId(state.id, key, attempts, node.flow);
  if (!childId) {
    toast('这个子流节点还没有选 flow', 'err');
    return;
  }
  const parent = {
    id: state.id,
    flow: state.flow,
    path: state.path,
    iteration: state.iteration,
    selection: state.selection,
    // 从子 run 再进子 run 时，返回要能一层层退回去。
    parent: state.parent,
    status: state.run && state.run.status
  };
  // 子 run 的真实状态还不知道：不带 status 打开，标题栏显示「读取中」，
  // 第一次投影回来就换成真的（#902）。
  openRunGraph({ run_id: childId, flow: node.flow });
  if (RUN_GRAPH) {
    RUN_GRAPH.parent = parent;
    renderRunGraph();
  }
}

/// 从子 run 回到父 run，停在进入时的位置。
function returnToParentRun() {
  const state = RUN_GRAPH;
  if (!state || !state.parent) return;
  const parent = state.parent;
  openRunGraph({
    run_id: parent.id,
    flow: parent.flow,
    status: parent.status || 'running'
  });
  if (!RUN_GRAPH) return;
  RUN_GRAPH.path = parent.path || [];
  RUN_GRAPH.iteration = parent.iteration || {};
  RUN_GRAPH.selection = parent.selection || null;
  // 父 run 自己也可能是从子 run 进去的：把它的上一层接回来。
  RUN_GRAPH.parent = parent.parent || null;
  renderRunGraph();
  requestAnimationFrameSafe(fitRunGraph);
}

/// 定义里的节点：flow/2.0 校验保证同一份定义里 id 唯一（`validate.rs`），
/// 所以按 id 在整棵树里找就是这一层的那一个。
function definitionNodeById(definition, nodeId) {
  const graph = (definition && definition.graph) || {};
  function find(nodes) {
    for (let index = 0; index < nodes.length; index += 1) {
      const node = nodes[index];
      if (node && node.id === nodeId) return node;
      if (node && node.body && Array.isArray(node.body.nodes)) {
        const found = find(node.body.nodes);
        if (found) return found;
      }
    }
    return null;
  }
  return find(Array.isArray(graph.nodes) ? graph.nodes : []);
}

function inputTabBody(container, run, nodeId, node, definition) {
  if (!node) {
    container.appendChild(flowEl('p', 'frg-note', '这个节点还没有执行。'));
    return;
  }
  if (node.input !== undefined) {
    container.appendChild(flowEl('pre', 'frg-json', JSON.stringify(node.input, null, 2)));
    return;
  }
  if (node.input_blob) {
    if (node.input_preview) container.appendChild(flowEl('pre', 'frg-json', node.input_preview));
    const full = button('查看完整输入', 'ghost', function () {
      openFullOutput(run, node.input_blob, '完整输入');
    });
    container.appendChild(full);
    return;
  }
  if (node.state === 'idle' || !node.state) {
    container.appendChild(flowEl('p', 'frg-note', '这个节点还没有执行。'));
    return;
  }
  if (node.state === 'skipped') {
    container.appendChild(flowEl('p', 'frg-note', '这个节点被跳过，没有输入。'));
    return;
  }
  const definitionNode = definitionNodeById(definition, nodeId);
  if (definitionNode && definitionNode.in !== undefined) {
    container.appendChild(flowEl('p', 'frg-note', '这条运行没有可显示的输入（输入求值失败，或运行早于输入记录功能）。'));
    return;
  }
  // #903：`value` / `wait` / `human` / `region` 在 flow/2.0 里没有 `in` 映射。
  // 面板要回答的是「这个节点读到了什么」：把 `out` 里的 `$from` 指针按当前
  // 帧解析成上游值；原始表达式收进折叠区，别让「定义」冒充「输入」。
  const kind = definitionNode && definitionNode.kind;
  const mapping = definitionNode && (definitionNode.out !== undefined ? definitionNode.out : definitionNode.for);
  // `human` / `region` 的 `out` 是可选的：没有映射也照样要显示「这个 kind 怎么
  // 拿值」和已提交的载荷，不能在这里提前返回（#902 / #907 的验收）。
  const view = runGraphNodeView(RUN_GRAPH, nodeId);
  // journal 现在记了派发时的上下文（#913），面板优先用它解析 /frame、/item、/index。
  const collected = mapping === undefined
    ? { sources: [], pointers: [] }
    : window.FlowRunCanvas.inputSources(
      run, definition, view.path, view.iteration, definitionNode, node);
  if (kind === 'value') {
    container.appendChild(flowEl('p', 'frg-note', '该节点没有输入映射：它按 out 读取上游的值，结果就是「输出」。'));
  } else if (kind === 'wait') {
    container.appendChild(flowEl('p', 'frg-note', '该节点没有输入映射：它按等待声明挂起。'));
  } else if (kind === 'human') {
    container.appendChild(flowEl('p', 'frg-note', '该节点没有输入映射：它按表单 schema 收集值。'));
  } else if (kind === 'region') {
    container.appendChild(flowEl('p', 'frg-note', '该节点没有输入映射：它按区域声明调度体内的节点。'));
  } else if (mapping === undefined) {
    container.appendChild(flowEl('p', 'frg-note', '该节点类型没有输入映射。'));
  }
  // 等待 / 人工节点收到的值就是它的输出（signal payload / 表单值）：把它摆在
  // 输入页上，省得去输出页对着看（#907）。
  if ((kind === 'wait' || kind === 'human') && node.output !== undefined) {
    container.appendChild(flowEl('p', 'frg-caption', '已提交的载荷（就是它的输出）'));
    const submitted = JSON.stringify(node.output, null, 2);
    container.appendChild(flowEl('pre', 'frg-json',
      submitted && submitted.length > 600 ? submitted.slice(0, 600) + '\n…（已截断）' : submitted));
  }
  // 人工 / wait 没有 `in` 映射，但操作员仍需要看到直接上游的结果；按定义
  // 入边和当前帧取 run 视图里的节点输出，不进入表单 schema 也不参与求值。
  if ((kind === 'wait' || kind === 'human') && definition) {
    const eventId = window.FlowRunCanvas.eventKeyAt(
      run, definition, view.path, view.iteration, nodeId);
    const upstream = upstreamResultsSection(run, definition, eventId);
    if (upstream) container.appendChild(upstream);
  }
  if (collected.sources.length) {
    container.appendChild(flowEl('p', 'frg-caption', '读到的上游值'));
    const list = flowEl('div', 'frg-sources');
    collected.sources.forEach(function (source) {
      const row = flowEl('div', 'frg-source');
      row.appendChild(flowEl('code', 'frg-source-label', source.label || source.pointer));
      if (source.note) row.appendChild(flowEl('p', 'frg-note', source.note));
      if (source.value !== undefined) {
        const text = JSON.stringify(source.value, null, 2);
        const shown = text && text.length > 600 ? text.slice(0, 600) + '\n…（已截断）' : text;
        row.appendChild(flowEl('pre', 'frg-json', shown === undefined ? 'null' : shown));
      }
      list.appendChild(row);
    });
    container.appendChild(list);
  } else if (kind && mapping !== undefined) {
    container.appendChild(flowEl('p', 'frg-note', '这个节点不读任何上游值，只按常量求值。'));
  }
  // 原始表达式：想核对求值规则时展开看。
  if (mapping !== undefined) {
    const details = flowEl('details', 'frg-details');
    details.appendChild(flowEl('summary', null, kind === 'value' ? 'out 表达式' : '定义'));
    details.appendChild(flowEl('pre', 'frg-json', JSON.stringify(mapping, null, 2)));
    container.appendChild(details);
  }
  mountOutputClamps(container);
}

function outputTabBody(container, run, nodeId, node) {
  if (!node) {
    container.appendChild(flowEl('p', 'frg-note', '这个节点还没有执行。'));
    return;
  }
  if (!node.error && !node.pruned && !node.blob && !node.preview && node.output === undefined) {
    container.appendChild(flowEl('p', 'frg-note', node.state === 'skipped' ? '这个节点被跳过，没有输出。' : '还没有输出。'));
    return;
  }
  appendOutputBlocks(container, run, node, { nodeId: nodeId });
  mountOutputClamps(container);
}

function executionTabBody(container, node) {
  if (!node) {
    container.appendChild(flowEl('p', 'frg-note', '这个节点还没有执行。'));
    return;
  }
  const list = flowEl('dl', 'frg-kv');
  const add = function (label, value) {
    list.appendChild(flowEl('dt', null, label));
    list.appendChild(flowEl('dd', null, value));
  };
  add('状态', NODE_STATE_TEXT[node.state] || node.state || '--');
  add('尝试', node.attempts === undefined ? '--' : String(node.attempts));
  if (node.error) add('错误', (node.error.class ? node.error.class + '：' : '') + (node.error.detail || ''));
  if (node.pruned) add('输出', '已按保留策略删除');
  if (node.blob && node.blob.bytes !== undefined) add('输出大小', node.blob.bytes + ' 字节');
  container.appendChild(list);
}

function renderRunGraphPanel() {
  const state = RUN_GRAPH;
  const side = document.getElementById('frgSide');
  if (!state || !side) return;
  const nodeId = state.selection;
  if (!nodeId) {
    side.classList.add('hidden');
    side.textContent = '';
    // 关掉抽屉就忘了签名：下次选中同一个节点要能重建。
    delete side.dataset.panelSignature;
    return;
  }
  const node = runGraphNode(state.run, nodeId);
  const nodeState = node ? node.state : 'idle';
  const tab = state.tab || (nodeState === 'failed' ? 'input' : 'output');
  // 兜底轮询每秒都会调进来，内容没变就别重建：重建会把展开着的 `<details>`
  // 和滚动位置一起丢掉（#905）。last_seq 变了说明 run 真有新事件。
  const signature = [
    state.id,
    nodeId,
    tab,
    state.run && state.run.last_seq,
    JSON.stringify(node || null)
  ].join('|');
  if (side.dataset.panelSignature === signature && !side.classList.contains('hidden')) return;
  side.dataset.panelSignature = signature;
  side.classList.remove('hidden');
  // 重建时保住交互状态：滚动位置与每个 `<details>` 的展开状态。
  const scrolledSide = side.scrollTop;
  const previousBody = side.querySelector('.frg-tab-body');
  const scrolledBody = previousBody ? previousBody.scrollTop : 0;
  const opened = Array.prototype.map.call(side.querySelectorAll('details'), function (element) {
    return element.open;
  });
  side.textContent = '';

  const head = flowEl('div', 'frg-side-head');
  const title = flowEl('div', 'frg-side-title');
  title.appendChild(flowEl('strong', null, nodeId));
  const definitionNode = definitionNodeById(state.definition, nodeId);
  if (definitionNode) title.appendChild(flowTag(window.FlowRunCanvas.kindLabel(definitionNode.kind), 'off'));
  // 这个节点所在的体跑在第几次迭代：取最深的、会产帧的祖先，中间的 region 不算。
  const view = runGraphNodeView(state, nodeId);
  const frames = window.FlowRunCanvas.frameOwners(state.definition, view.path);
  if (frames.length) {
    const deepest = frames[frames.length - 1].node;
    const frame = view.iteration[deepest.id];
    if (typeof frame === 'number') title.appendChild(flowTag(deepest.id + ' 第 ' + frame + ' 次', 'off'));
  }
  head.appendChild(title);
  // 失败节点：图页里直接重试，不用回弹框（#906）。
  if (node && node.state === 'failed' && state.run) {
    const retry = button('从这个节点重试', 'ghost', function () {
      retryRunFromNode(state.run, nodeId);
    });
    retry.title = '从 ' + nodeId + ' 继续：重跑它和下游，已成功的节点不重跑';
    const actions = flowEl('div', 'frg-side-actions');
    actions.appendChild(retry);
    head.appendChild(actions);
  } else if (definitionNode && window.FlowRunCanvas.drillable(definitionNode)) {
    const actions = flowEl('div', 'frg-side-actions');
    if (definitionNode.kind === 'subflow') {
      const open = button('打开子 run', 'ghost', function () { openRunGraphChild(definitionNode); });
      open.title = '打开 ' + (definitionNode.flow || '子流') + ' 的运行';
      actions.appendChild(open);
    } else {
      const enter = button('进入内部', 'ghost', function () { enterRunGraphNode(definitionNode.id); });
      enter.title = '看这个' + window.FlowRunCanvas.kindLabel(definitionNode.kind) + '里的节点';
      actions.appendChild(enter);
    }
    head.appendChild(actions);
  }
  const close = flowEl('button', 'frg-icon', '×');
  close.type = 'button';
  close.setAttribute('aria-label', '关闭节点详情');
  close.onclick = function () { selectRunGraphNode(null); };
  head.appendChild(close);
  side.appendChild(head);

  const meta = flowEl('div', 'frg-side-meta');
  meta.appendChild(nodeStateTag({ state: nodeState }));
  if (node && node.attempts !== undefined) meta.appendChild(flowEl('span', null, '尝试 ' + node.attempts + ' 次'));
  if (node) {
    const duration = window.FlowRunCanvas.durationAt(
      state.run, state.definition, view.path, (state.iteration || {}), nodeId, Date.now());
    if (duration) meta.appendChild(flowEl('span', null, '耗时 ' + duration));
  }
  // 递归 / 循环的完整次数：徽标只写次数，上限与结束条件在这里交代（#904）。
  if (definitionNode) {
    const summary = window.FlowRunCanvas.iterationSummary(
      state.run, state.definition, view.path, (state.iteration || {}), definitionNode);
    if (summary) meta.appendChild(flowEl('span', null, summary));
  }
  side.appendChild(meta);

  if (node && node.error) {
    side.appendChild(flowEl('div', 'frg-side-error',
      (node.error.class ? node.error.class + '：' : '') + (node.error.detail || '')));
  }

  const tabs = flowEl('div', 'frg-tabs');
  [['输入', 'input'], ['输出', 'output'], ['执行', 'run']].forEach(function (pair) {
    const buttonEl = flowEl('button', tab === pair[1] ? 'on' : '', pair[0]);
    buttonEl.type = 'button';
    buttonEl.onclick = function () { setRunGraphTab(pair[1]); };
    tabs.appendChild(buttonEl);
  });
  side.appendChild(tabs);

  const body = flowEl('div', 'frg-tab-body');
  if (tab === 'input') inputTabBody(body, state.run, nodeId, node, state.definition);
  else if (tab === 'run') executionTabBody(body, node);
  else outputTabBody(body, state.run, nodeId, node);
  side.appendChild(body);
  Array.prototype.forEach.call(side.querySelectorAll('details'), function (element, index) {
    if (opened[index]) element.open = true;
  });
  side.scrollTop = scrolledSide;
  const nextBody = side.querySelector('.frg-tab-body');
  if (nextBody) nextBody.scrollTop = scrolledBody;
}

function setRunGraphTab(tab) {
  if (!RUN_GRAPH) return;
  RUN_GRAPH.tab = tab;
  renderRunGraphPanel();
}

function selectRunGraphNode(nodeId) {
  if (!RUN_GRAPH) return;
  const hadSelection = !!RUN_GRAPH.selection;
  RUN_GRAPH.selection = nodeId || null;
  RUN_GRAPH.tab = null;
  renderRunGraph();
  // 抽屉开关会改变画布宽度：重新适配一次，避免右侧节点被抽屉盖住。
  if ((RUN_GRAPH.selection && !hadSelection) || (!RUN_GRAPH.selection && hadSelection)) {
    requestAnimationFrameSafe(fitRunGraph);
  }
}

function bindRunGraphCanvas() {
  if (RUN_GRAPH_BOUND) return;
  const canvas = document.getElementById('frgCanvas');
  if (!canvas) return;
  RUN_GRAPH_BOUND = true;
  canvas.addEventListener('wheel', function (event) {
    if (!RUN_GRAPH) return;
    event.preventDefault();
    const rect = canvas.getBoundingClientRect();
    // deltaMode 1 是「行」、2 是「页」：不归一的话触控板与部分鼠标缩不动。
    const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? 400 : 1;
    if (event.ctrlKey || event.metaKey) {
      const factor = Math.exp(-event.deltaY * unit * 0.002);
      zoomRunGraph(factor, event.clientX - rect.left, event.clientY - rect.top);
      return;
    }
    // 默认滚轮平移；Shift 固定横向，触控板的 deltaX 也照常。
    if (event.shiftKey) {
      RUN_GRAPH.viewport.x -= event.deltaY * unit;
    } else {
      RUN_GRAPH.viewport.x -= event.deltaX * unit;
      RUN_GRAPH.viewport.y -= event.deltaY * unit;
    }
    applyRunGraphViewport();
  }, { passive: false });

  // 小地图：点一下把视口挪到那里。
  const mini = document.getElementById('frgMini');
  if (mini) {
    mini.addEventListener('click', function (event) {
      if (!RUN_GRAPH) return;
      const point = runGraphMinimapWorld(event);
      if (point) centerRunGraphOn(point.x, point.y);
    });
  }

  canvas.addEventListener('dblclick', function (event) {
    if (!RUN_GRAPH) return;
    const node = event.target && event.target.closest ? event.target.closest('[data-frg-node]') : null;
    if (!node) return;
    const drill = node.getAttribute('data-frg-drill');
    if (!drill) return;
    event.preventDefault();
    const id = node.getAttribute('data-frg-node');
    if (drill === 'child') {
      const body = window.FlowRunCanvas.bodyAt(
        RUN_GRAPH.definition, runGraphNodePath(RUN_GRAPH, id));
      const definitionNode = (body.nodes || []).find(function (candidate) { return candidate.id === id; });
      if (definitionNode) openRunGraphChild(definitionNode);
    } else {
      enterRunGraphNode(id);
    }
  });

  canvas.addEventListener('pointerdown', function (event) {
    if (!RUN_GRAPH || event.button !== 0) return;
    RUN_GRAPH_DRAG = {
      x: event.clientX,
      y: event.clientY,
      ox: RUN_GRAPH.viewport.x,
      oy: RUN_GRAPH.viewport.y,
      moved: false
    };
    window.addEventListener('pointermove', onRunGraphPointerMove);
    window.addEventListener('pointerup', onRunGraphPointerUp);
  });

  canvas.addEventListener('keydown', function (event) {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    const node = event.target && event.target.closest ? event.target.closest('[data-frg-node]') : null;
    if (!node) return;
    event.preventDefault();
    selectRunGraphNode(node.getAttribute('data-frg-node'));
  });

  document.addEventListener('keydown', function (event) {
    if (!RUN_GRAPH) return;
    const tag = event.target && event.target.tagName;
    const typing = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
    if (!typing && (event.key === '+' || event.key === '=')) {
      event.preventDefault();
      zoomRunGraph(1.25);
      return;
    }
    if (!typing && (event.key === '-' || event.key === '_')) {
      event.preventDefault();
      zoomRunGraph(0.8);
      return;
    }
    if (!typing && event.key === '0') {
      event.preventDefault();
      fitRunGraph();
      return;
    }
    if (!typing && (event.key === 'ArrowLeft' || event.key === 'ArrowRight'
      || event.key === 'ArrowUp' || event.key === 'ArrowDown')) {
      event.preventDefault();
      const step = event.shiftKey ? 240 : 80;
      const viewport = RUN_GRAPH.viewport;
      if (event.key === 'ArrowLeft') viewport.x += step;
      if (event.key === 'ArrowRight') viewport.x -= step;
      if (event.key === 'ArrowUp') viewport.y += step;
      if (event.key === 'ArrowDown') viewport.y -= step;
      applyRunGraphViewport();
      return;
    }
    if (event.key !== 'Escape') return;
    if (RUN_GRAPH.selection) selectRunGraphNode(null);
    else closeRunGraph();
  });
}

function onRunGraphPointerMove(event) {
  if (!RUN_GRAPH || !RUN_GRAPH_DRAG) return;
  const drag = RUN_GRAPH_DRAG;
  const dx = event.clientX - drag.x;
  const dy = event.clientY - drag.y;
  if (Math.abs(dx) + Math.abs(dy) > 3) drag.moved = true;
  RUN_GRAPH.viewport.x = drag.ox + dx;
  RUN_GRAPH.viewport.y = drag.oy + dy;
  applyRunGraphViewport();
}

function onRunGraphPointerUp(event) {
  const drag = RUN_GRAPH_DRAG;
  RUN_GRAPH_DRAG = null;
  window.removeEventListener('pointermove', onRunGraphPointerMove);
  window.removeEventListener('pointerup', onRunGraphPointerUp);
  if (!RUN_GRAPH || !drag) return;
  if (drag.moved) return;
  const target = event.target;
  const node = target && target.closest ? target.closest('[data-frg-node]') : null;
  selectRunGraphNode(node ? node.getAttribute('data-frg-node') : null);
}

/// 打开节点抽屉后画布变窄：把选中的节点平移回可视区，不改变缩放。
function ensureRunGraphNodeVisible(nodeId) {
  const state = RUN_GRAPH;
  const canvas = document.getElementById('frgCanvas');
  if (!state || !canvas || !state.boxes || !state.boxes[nodeId]) return;
  const box = state.boxes[nodeId];
  const rect = canvas.getBoundingClientRect();
  const viewport = state.viewport;
  const margin = 24;
  const left = viewport.x + box.x * viewport.zoom;
  const top = viewport.y + box.y * viewport.zoom;
  const right = left + box.w * viewport.zoom;
  const bottom = top + box.h * viewport.zoom;
  if (right > rect.width - margin) viewport.x -= right - (rect.width - margin);
  if (left < margin) viewport.x += margin - left;
  if (bottom > rect.height - margin) viewport.y -= bottom - (rect.height - margin);
  if (top < margin) viewport.y += margin - top;
  applyRunGraphViewport();
}

function fitRunGraph() {
  const state = RUN_GRAPH;
  const canvas = document.getElementById('frgCanvas');
  if (!state || !canvas) return;
  const boxes = state.boxes;
  const bounds = boxes ? window.FlowRunCanvas.bounds(boxes) : null;
  const rect = canvas.getBoundingClientRect();
  if (!bounds || !rect.width || !rect.height) return;
  state.miniSize = { width: rect.width, height: rect.height };
  const padding = 60;
  const zoom = Math.max(
    RUN_GRAPH_ZOOM_MIN,
    Math.min(1.4, (rect.width - padding * 2) / bounds.w, (rect.height - padding * 2) / bounds.h)
  );
  state.viewport = {
    zoom: zoom,
    x: (rect.width - bounds.w * zoom) / 2 - bounds.x * zoom,
    y: (rect.height - bounds.h * zoom) / 2 - bounds.y * zoom
  };
  applyRunGraphViewport();
}


// 单条暂停/恢复：运行记录与运行详情共用。
function actRun(runId, kind) {
  const label = kind === 'pause' ? '暂停' : '恢复';
  flowPost(runControlPath(runId, kind)).then(function () {
    toast('已' + label + ' ' + runId, 'ok');
    // refreshRuns 会顺带刷新详情与运行记录（都只在打开时发请求）。
    refreshRuns();
    refreshRunDialog();
    refreshRunGraph();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast(label + '失败：' + error.message, 'err');
  });
}

// journal 上限暂停的操作员动作（#800）：压缩 journal 由 run 线程完成并继续；
// 409 表示状态不对（不是 paused(journal_limit)），把 daemon 的 detail 原样给操作员。
function compactRun(run) {
  flowPost(runControlPath(run.run_id, 'compact')).then(function () {
    toast('已压缩 journal 并继续 ' + run.run_id, 'ok');
    refreshRuns();
    refreshRunDialog();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('压缩 journal 失败：' + error.message, 'err');
  });
}

// ---- 起 run ----------------------------------------------------------------

function openRunDialog(flowId) {
  if (!(FLOW_ROSTER || []).length) {
    toast('编排列表还没有加载，先刷新', 'info');
    return;
  }
  const dialog = openDialog({
    title: '执行一次',
    hint: 'input 是 JSON 文本；params 按 contract.params 生成表单；bindings 必须为每条 uses 显式选 provider。',
    className: 'run-start-dialog',
    width: '720px'
  });
  const flowField = flowEl('label', 'flow-field');
  flowField.appendChild(flowEl('span', 'flow-field-name', '流'));
  const flowSelect = document.createElement('select');
  (FLOW_ROSTER || []).forEach(function (flow) {
    const option = flowEl('option', null, flowDisplayId(flow) + (flow.version ? ' @' + flow.version : '') + (flow.valid === false ? '（无效定义）' : ''));
    option.value = flow.id;
    flowSelect.appendChild(option);
  });
  flowSelect.value = flowId || (FLOW_ROSTER[0] && FLOW_ROSTER[0].id) || '';
  flowField.appendChild(flowSelect);

  const inputField = flowEl('label', 'flow-field');
  inputField.appendChild(flowEl('span', 'flow-field-name', 'input（JSON）'));
  const inputArea = flowEl('textarea', 'flow-textarea');
  inputArea.placeholder = '{}';
  inputArea.value = '{}';
  inputField.appendChild(inputArea);

  const paramsBox = flowEl('div', 'flow-params');
  const bindingsBox = flowEl('div', 'flow-bindings');
  const warn = flowEl('p', 'flow-warn');
  warn.hidden = true;
  const error = flowEl('p', 'dialog-error');
  error.hidden = true;

  dialog.body.appendChild(flowField);
  dialog.body.appendChild(inputField);
  dialog.body.appendChild(flowEl('p', 'flow-section-title', '参数（contract.params）'));
  dialog.body.appendChild(paramsBox);
  dialog.body.appendChild(flowEl('p', 'flow-section-title', '绑定（bindings）'));
  dialog.body.appendChild(bindingsBox);

  dialog.body.appendChild(warn);
  dialog.body.appendChild(error);

  const cancel = button('取消', 'ghost', function () { dialog.close(); });
  const submit = button('执行', '', function () {
    submitRun({ dialog: dialog, flowSelect: flowSelect, inputArea: inputArea, paramsBox: paramsBox, bindingsBox: bindingsBox, error: error, submit: submit, cancel: cancel });
  });
  dialog.actions.appendChild(cancel);
  dialog.actions.appendChild(submit);

  const ui = { dialog: dialog, flowSelect: flowSelect, inputArea: inputArea, paramsBox: paramsBox, bindingsBox: bindingsBox, warn: warn, error: error, submit: submit };
  loadStartContext(ui);
  flowSelect.onchange = function () { loadStartContext(ui); };
}

function loadStartContext(ui) {
  const flowId = ui.flowSelect.value;
  // 连续切流时只认最后一次选择：先返回的旧定义不能盖掉新选的流。
  ui.seq = (ui.seq || 0) + 1;
  const seq = ui.seq;
  ui.error.hidden = true;
  ui.warn.hidden = true;
  ui.paramsBox.textContent = '';
  ui.bindingsBox.textContent = '';
  // 定义 / 能力目录没回来之前 bindings 还是空对象，先别让用户提交一个必被拒绝的 run。
  ui.submit.disabled = true;
  if (!flowId) return;
  ui.paramsBox.appendChild(flowEl('p', 'flow-hint', '正在加载定义…'));
  const definitionPromise = api('/api/v1/flows/' + encodeURIComponent(flowId) + '/definition');
  const targetsPromise = loadFlowTargets().catch(function () { return null; });
  Promise.all([definitionPromise, targetsPromise]).then(function (result) {
    if (seq !== ui.seq) return;
    if (ui.dialog.body.isConnected === false) return;
    const record = result[0] || {};
    const definition = record.definition !== undefined ? record.definition : record;
    ui.definition = definition;
    renderParamFields(ui.paramsBox, definition && definition.contract && definition.contract.params);
    if (hasFixedBindings(definition)) {
      ui.bindingsBox.appendChild(flowEl('p', 'flow-hint', 'bindings 已随定义固定，起 run 时不再指定。'));
    } else {
      renderBindingRows(ui.bindingsBox, usesList(definition), result[1]);
    }
    ui.submit.disabled = false;
    if (record.valid === false) {
      ui.warn.textContent = '这份定义当前无效，执行会被控制面拒绝；先打开编辑器修好再试。';
      ui.warn.hidden = false;
    }
  }).catch(function (error) {
    if (seq !== ui.seq) return;
    if (String(error.message) === '需要登录') return;
    ui.paramsBox.textContent = '';
    showDialogError(ui.error, '定义加载失败：' + error.message);
  });
}

function loadFlowTargets() {
  if (FLOW_TARGETS) return Promise.resolve(FLOW_TARGETS);
  return api('/api/v1/flows/targets').then(function (body) {
    FLOW_TARGETS = body && Array.isArray(body.targets) ? body.targets : (Array.isArray(body) ? body : []);
    return FLOW_TARGETS;
  });
}

function showDialogError(node, message) {
  node.textContent = message;
  node.hidden = false;
}

// 文档里所有 task/activity 的 uses（含 region / recursion 的 body）：bindings
// 要覆盖每一条，哪怕本轮执行不到那条分支——绑定是 run 的属性。
function usesList(definition) {
  const found = [];
  function walk(graph) {
    const nodes = graph && Array.isArray(graph.nodes) ? graph.nodes : [];
    nodes.forEach(function (node) {
      if (!node || typeof node !== 'object') return;
      if ((node.kind === 'task' || node.kind === 'activity') && node.uses) {
        found.push(String(node.uses));
      }
      if (node.body && typeof node.body === 'object') walk(node.body);
    });
  }
  walk(definition && definition.graph);
  return found.filter(function (uses, index) {
    return found.indexOf(uses) === index;
  });
}

// targets 的行把能力暴露成 service/capability/major；编辑器与文档里的 uses
// 可能写成 <service>.<capability>@<major>，也可能只写 <capability>@<major>。
function targetUses(row) {
  const major = row && row.major !== undefined && row.major !== null ? row.major : 1;
  return String((row && row.service) || '') + '.' + String((row && row.capability) || '') + '@' + major;
}

function targetMatchesUses(row, uses) {
  if (targetUses(row) === uses) return true;
  const major = row && row.major !== undefined && row.major !== null ? row.major : 1;
  return String((row && row.capability) || '') + '@' + major === uses;
}

function renderParamFields(container, params) {
  container.textContent = '';
  const names = params && typeof params === 'object' ? Object.keys(params) : [];
  if (!names.length) {
    container.appendChild(flowEl('p', 'flow-hint', '这个流没有声明 contract.params，params 不发送。'));
    return;
  }
  names.forEach(function (name) {
    const param = params[name] || {};
    const schema = param.schema && typeof param.schema === 'object' ? param.schema : {};
    const types = Array.isArray(schema.type) ? schema.type.filter(function (type) { return type !== 'null'; }) : [schema.type];
    const type = types[0] || 'json';
    container.appendChild(paramField(name, schema, param.default, type));
  });
}

function paramField(name, schema, fallback, type) {
  const field = flowEl('label', 'flow-field');
  const title = flowEl('span', 'flow-field-name', name);
  title.appendChild(flowEl('em', null, schema.description || schema.title || type || 'json'));
  field.appendChild(title);
  let control;
  if (Array.isArray(schema.enum) && schema.enum.length) {
    control = document.createElement('select');
    const blank = flowEl('option', null, '（使用默认值）');
    blank.value = '';
    control.appendChild(blank);
    schema.enum.forEach(function (value) {
      const option = flowEl('option', null, String(value));
      option.value = String(value);
      if (fallback !== undefined && String(fallback) === String(value)) option.selected = true;
      control.appendChild(option);
    });
    control.dataset.paramKind = 'string';
  } else if (type === 'boolean') {
    control = document.createElement('select');
    [['', '（使用默认值）'], ['true', 'true'], ['false', 'false']].forEach(function (pair) {
      const option = flowEl('option', null, pair[1]);
      option.value = pair[0];
      if (fallback !== undefined && pair[0] === String(fallback)) option.selected = true;
      control.appendChild(option);
    });
    control.dataset.paramKind = 'bool';
  } else if (type === 'number' || type === 'integer') {
    control = document.createElement('input');
    control.type = 'number';
    if (type === 'integer') control.step = '1';
    if (fallback !== undefined && fallback !== null) control.value = String(fallback);
    control.dataset.paramKind = type;
  } else if (type === 'object' || type === 'array' || type === 'json' || !type) {
    control = flowEl('textarea', 'flow-textarea');
    if (fallback !== undefined) control.value = JSON.stringify(fallback, null, 2);
    control.dataset.paramKind = 'json';
  } else {
    control = document.createElement('input');
    control.type = 'text';
    if (fallback !== undefined && fallback !== null) control.value = String(fallback);
    control.dataset.paramKind = 'string';
  }
  control.dataset.param = name;
  field.appendChild(control);
  return field;
}

function gatherParams(container) {
  const values = {};
  const controls = container.querySelectorAll('[data-param]');
  for (let index = 0; index < controls.length; index += 1) {
    const control = controls[index];
    const name = control.dataset.param;
    const kind = control.dataset.paramKind;
    const raw = control.value;
    if (raw === '') continue;
    if (kind === 'json') {
      try {
        values[name] = JSON.parse(raw);
      } catch (_) {
        throw new Error('参数 ' + name + ' 不是合法 JSON');
      }
    } else if (kind === 'number') {
      const number = Number(raw);
      if (!isFinite(number)) throw new Error('参数 ' + name + ' 不是数字');
      values[name] = number;
    } else if (kind === 'integer') {
      const number = Number(raw);
      if (!isFinite(number) || number % 1 !== 0) throw new Error('参数 ' + name + ' 必须是整数');
      values[name] = number;
    } else if (kind === 'bool') {
      values[name] = raw === 'true';
    } else {
      values[name] = raw;
    }
  }
  return values;
}

function renderBindingRows(container, uses, targets) {
  container.textContent = '';
  if (!uses.length) {
    container.appendChild(flowEl('p', 'flow-hint', '这个流没有外部调用，bindings 传空对象 {}。'));
    return;
  }
  container.appendChild(flowEl('p', 'flow-hint', '每条 uses 都要绑定 provider；多个 provider 时必须自己选。'));
  if (!targets) {
    container.appendChild(flowEl('p', 'flow-warn', '能力目录加载失败，请手填 bindings JSON。'));
    const area = flowEl('textarea', 'flow-textarea');
    area.dataset.bindingsJson = '1';
    area.placeholder = '{"<capability>@<major>": {"provider": "<service id>"}}';
    container.appendChild(area);
    return;
  }
  uses.forEach(function (usesKey) {
    const field = flowEl('label', 'flow-field');
    field.appendChild(flowEl('span', 'flow-field-name', usesKey));
    const candidates = targets.filter(function (row) { return targetMatchesUses(row, usesKey); });
    let control;
    if (candidates.length === 1) {
      control = document.createElement('select');
      const option = flowEl('option', null, candidates[0].service);
      option.value = candidates[0].service;
      option.selected = true;
      control.appendChild(option);
    } else if (candidates.length > 1) {
      control = document.createElement('select');
      const blank = flowEl('option', null, '请选择 provider');
      blank.value = '';
      control.appendChild(blank);
      candidates.forEach(function (row) {
        const option = flowEl('option', null, row.service + (row.version ? ' @' + row.version : ''));
        option.value = row.service;
        control.appendChild(option);
      });
    } else {
      control = document.createElement('input');
      control.type = 'text';
      control.placeholder = 'provider（service id）';
    }
    control.dataset.uses = usesKey;
    field.appendChild(control);
    container.appendChild(field);
  });
}

// 「立即触发」没有「执行一次」表单可点：bindings 从文档的 uses 推导。
// 唯一 provider 直接预填；多个或没有 provider 都拒绝——provider 是 run 的
// 属性，控制台不替用户猜，提示先手动执行一次再选。没有外部调用时传 {}。
function hasFixedBindings(doc) {
  return !!(doc && doc.bindings && typeof doc.bindings === 'object' && !Array.isArray(doc.bindings));
}

function docBindings(doc, targets) {
  const uses = usesList(doc);
  if (!uses.length) return {};
  if (!targets) throw new Error('能力目录加载失败，先手动执行一次选 provider');
  const bindings = {};
  uses.forEach(function (usesKey) {
    const candidates = targets.filter(function (row) { return targetMatchesUses(row, usesKey); });
    if (candidates.length === 1) {
      bindings[usesKey] = { provider: candidates[0].service };
      return;
    }
    if (!candidates.length) throw new Error('找不到 ' + usesKey + ' 的 provider，先手动执行一次选 provider');
    throw new Error(usesKey + ' 有多个 provider，先手动执行一次选 provider');
  });
  return bindings;
}

function gatherBindings(container, targets) {
  // 立即触发按文档推导，没有表单可选 provider。
  if (arguments.length > 1) return docBindings(container, targets);
  const jsonArea = container.querySelector('[data-bindings-json]');
  if (jsonArea) {
    let parsed;
    try {
      parsed = JSON.parse(jsonArea.value || '{}');
    } catch (_) {
      throw new Error('bindings 不是合法 JSON');
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      throw new Error('bindings 必须是 JSON 对象');
    }
    return parsed;
  }
  const bindings = {};
  const controls = container.querySelectorAll('[data-uses]');
  for (let index = 0; index < controls.length; index += 1) {
    const control = controls[index];
    const uses = control.dataset.uses;
    const provider = String(control.value || '').trim();
    if (!provider) throw new Error('为 ' + uses + ' 选择 provider');
    bindings[uses] = { provider: provider };
  }
  return bindings;
}

function submitRun(ui) {
  if (ui.submit.disabled) return;
  ui.error.hidden = true;
  const flow = flowById(ui.flowSelect.value);
  if (!flow) {
    showDialogError(ui.error, '请选择一条流');
    return;
  }
  let input;
  let params;
  let bindings;
  const fixed = hasFixedBindings(ui.definition);
  try {
    const raw = ui.inputArea.value.trim();
    input = raw ? JSON.parse(raw) : undefined;
  } catch (_) {
    showDialogError(ui.error, 'input 不是合法 JSON');
    return;
  }
  try {
    params = gatherParams(ui.paramsBox);
    if (!fixed) bindings = gatherBindings(ui.bindingsBox);
  } catch (error) {
    showDialogError(ui.error, error.message);
    return;
  }
  const body = { flow: flow.id, bindings: bindings };
  if (fixed) delete body.bindings;
  if (flow.version) body.version = flow.version;
  if (input !== undefined) body.input = input;
  if (Object.keys(params).length) body.params = params;
  ui.submit.disabled = true;
  ui.cancel.disabled = true;
  flowPost('/api/v1/runs', body).then(function (reply) {
    const runId = reply && reply.run_id;
    toast('已接受 run ' + (runId || ''), 'ok');
    ui.dialog.close();
    if (runId) openRunDetail(runId);
    refreshRuns();
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    showDialogError(ui.error, '执行失败：' + error.message);
  }).finally(function () {
    // 失败时对话框还开着，按钮必须还回来，否则没法重试。
    ui.submit.disabled = false;
    ui.cancel.disabled = false;
  });
}

// ---- run 详情 --------------------------------------------------------------

function openRunDetail(runId) {
  if (!runId) return;
  if (RUN_HISTORY) RUN_HISTORY.dialog.close();
  if (RUN_GRAPH) closeRunGraph();
  if (RUN_DIALOG && RUN_DIALOG.active) RUN_DIALOG.close();
  stopRunStream();
  const dialog = openDialog({
    title: '运行详情',
    hint: '事件流按 Last-Event-ID 断线续传；关闭对话框就断开这条流。',
    className: 'run-dialog',
    width: '900px',
    onClose: function () {
      stopRunStream();
      stopRunViewPoll();
      if (RUN_DIALOG && RUN_DIALOG.close === dialog.close) RUN_DIALOG = null;
      // 详情里看到的是权威投影；列表的 FLOW_RUNS 还是打开前的快照，
      // 关闭时重拉一次，终态与暂停元数据立刻回到列表。
      refreshRuns();
    }
  });
  const close = button('关闭', 'ghost', function () { dialog.close(); });
  dialog.actions.appendChild(close);
  RUN_DIALOG = {
    active: true,
    id: runId,
    run: null,
    dialog: dialog,
    close: dialog.close,
    loading: false,
    definition: null,
    nodeOrder: null,
    orderError: ''
  };
  dialog.body.appendChild(flowEl('p', 'flow-hint', '正在加载运行…'));
  refreshRunDialog();
  startRunStream(runId);
  startRunViewPoll();
}

// 运行详情只算一次节点序：定义拿不到就退回事件顺序（#865），但把原因显式
// 带到界面上，不再静默吞掉（#875）。
function loadRunDefinition(runId) {
  return api('/api/v1/runs/' + encodeURIComponent(runId) + '/definition').then(function (record) {
    return record && record.definition !== undefined ? record.definition : record;
  });
}

function loadRunOrder(state) {
  if (!state || state.nodeOrder || !state.id) return;
  state.nodeOrder = [];
  loadRunDefinition(state.id).then(function (definition) {
    state.definition = definition;
    state.nodeOrder = graphOrder(definition);
    state.orderError = '';
    if (RUN_DIALOG === state && state.run) renderRunDetail(state.run);
  }).catch(function (error) {
    state.nodeOrder = [];
    state.orderError = (error && error.message) || '起跑文档快照读取失败';
    if (RUN_DIALOG === state && state.run) renderRunDetail(state.run);
  });
}

function refreshRunDialog() {
  const state = RUN_DIALOG;
  if (!state || !state.active || state.loading) return Promise.resolve();
  state.loading = true;
  return api('/api/v1/runs/' + encodeURIComponent(state.id)).then(function (run) {
    if (!RUN_DIALOG || RUN_DIALOG !== state) return;
    // 兜底轮询每秒都会调进来；投影没变就别重建弹框内容——否则正在输入的
    // 等待数据表单每秒被清空一次，字根本打不进去（#910）。
    const unchanged = projectionUnchanged(state.run, run);
    state.run = run;
    if (!unchanged) {
      mergeRunIntoList(run);
      loadRunOrder(state);
      renderRunDetail(run);
    } else {
      // 没有新事件时只刷新运行中节点的耗时文字，不能重建表单（#910）。
      tickDurations();
    }
    if (isTerminalStatus(run.status)) {
      stopRunStream();
      stopRunViewPoll();
      // 终态：列表快照已合并这行，重画一次让「最新状态」立刻跟上（#824）。
      if (PAGE === 'flows') renderFlows();
    } else if (!RUN_STREAM || RUN_STREAM.id !== run.run_id) {
      startRunStream(run.run_id);
    }
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    if (!RUN_DIALOG || RUN_DIALOG !== state) return;
    state.dialog.body.replaceChildren(flowEl('p', 'dialog-error', '加载运行失败：' + error.message));
    stopRunStream();
  }).finally(function () {
    state.loading = false;
  });
}

function renderRunDetail(run) {
  const state = RUN_DIALOG;
  if (!state || !state.active) return;
  const body = state.dialog.body;
  const scrollTop = body.scrollTop;
  body.textContent = '';
  body.appendChild(runHead(run));
  body.appendChild(runMeta(run));
  body.appendChild(runControls(run, state.definition));
  body.appendChild(runNodes(run, state.nodeOrder, state.orderError));
  body.appendChild(runResult(run));
  mountNodeTables(body);
  mountOutputClamps(body);
  body.scrollTop = scrollTop;
}

function runHead(run) {
  const head = flowEl('div', 'run-title');
  head.appendChild(flowEl('span', 'run-id', run.run_id));
  head.appendChild(flowTag(flowDisplayId(run.flow) + (run.version ? ' @' + run.version : ''), 'info'));
  head.appendChild(runStateTag(run));
  if (run.partial) head.appendChild(flowTag('部分成功', 'warn'));
  return head;
}

function metaField(list, label, value, wide) {
  const term = flowEl('dt', null, label);
  const detail = flowEl('dd', wide ? 'run-meta-wide' : null);
  if (value instanceof Element || (value && value.nodeType)) detail.appendChild(value);
  else detail.textContent = value === undefined || value === null || value === '' ? '--' : String(value);
  list.appendChild(term);
  list.appendChild(detail);
}

function jsonPreview(value) {
  const pre = flowEl('pre', 'input-preview', JSON.stringify(value, null, 2));
  return pre;
}

function runMeta(run) {
  const list = flowEl('dl', 'run-meta');
  metaField(list, '状态', RUN_STATE_TEXT[run.status] || run.status);
  // 事件序号（`last_seq`）只是 SSE 续传的内部字段，运维看不出用途（#882）。
  metaField(list, '暂停原因', run.pause_reason ? (PAUSE_TEXT[run.pause_reason] || run.pause_reason) : '--');
  metaField(list, '暂停节点', run.pause_node || '--');
  // journal 上限现场（#800）：events/bytes/cause 原样来自 RunView.journal_limit。
  if (run.journal_limit) metaField(list, 'journal 上限现场', journalLimitText(run.journal_limit));
  metaField(list, 'wait_id', run.wait_id || '--');
  metaField(list, '子 run', run.child_run || '--');
  if (run.deadline_ms) metaField(list, '截止', flowTime(run.deadline_ms));
  if (run.signal) metaField(list, '信号', run.signal);
  if (run.input !== undefined && run.input !== null) metaField(list, 'input', jsonPreview(run.input), true);
  if (run.params !== undefined && run.params !== null) metaField(list, 'params', jsonPreview(run.params), true);
  const bindings = run.requested_bindings || run.bindings;
  if (bindings) metaField(list, 'bindings', jsonPreview(bindings), true);
  return list;
}

function runControls(run, definition) {
  const box = flowEl('div', 'run-controls');
  const actions = flowEl('div', 'run-actions');
  // 暂停/恢复与提交、审批、取消并存，按状态显隐：运行中能暂停，手动暂停
  // 才能恢复；gate/interrupted 等暂停原因仍走下面的 pausePanel。
  if (run.status === 'running') {
    actions.appendChild(button('暂停运行', '', function () { actRun(run.run_id, 'pause'); }));
  }
  if (run.status === 'paused' && run.pause_reason === 'manual') {
    actions.appendChild(button('恢复运行', '', function () { actRun(run.run_id, 'continue'); }));
  }
  if (run.status === 'running' || run.status === 'queued' || run.status === 'parked') {
    actions.appendChild(button('取消运行', 'danger', function () { cancelRun(run); }));
  }
  if (isTerminalStatus(run.status)) {
    actions.appendChild(button('删除运行记录', 'danger', function () { deleteRun(run); }));
  }
  if (actions.children.length) box.appendChild(actions);
  if (run.status === 'paused') box.appendChild(pausePanel(run, definition));
  return box;
}

// 暂停标题：优先节点描述，没有描述就显示节点 id（按逻辑 id 取定义节点）。
function pauseTitle(run, definition, fallback) {
  const nodeId = run && run.pause_node ? logicalNodeId(run.pause_node) : '';
  const node = nodeId ? definitionNodeById(definition, nodeId) : null;
  const desc = node && typeof node.desc === 'string' ? node.desc.trim() : '';
  if (desc) return desc;
  return nodeId || fallback || '';
}

// 暂停面板的标题与副标题：标题优先节点描述/名称，信号名/原因放副标题。
function pauseHeading(title, hint) {
  const head = flowEl('div', 'run-pause-head');
  head.appendChild(flowEl('h4', 'run-pause-title', title));
  if (hint) head.appendChild(flowEl('p', 'run-pause-hint', hint));
  return head;
}

// 暂停面板 / 输入页的只读上游上下文：按定义入边取直接上游节点，复用节点
// 输出的 preview/blob/error 投影，操作员不用切到别的节点找上下文。
function upstreamResultsSection(run, definition, eventId) {
  if (!run || !definition || !eventId || !window.FlowRunCanvas) return null;
  const results = window.FlowRunCanvas.upstreamResults(run, definition, eventId);
  if (!results.length) return null;
  const section = flowEl('section', 'run-upstream');
  section.appendChild(flowEl('h5', 'run-upstream-title', '上游结果'));
  let shown = 0;
  results.forEach(function (item) {
    const node = item.node;
    if (!node) return;
    if (!node.error && !node.pruned && !node.blob && !node.preview && node.output === undefined) return;
    const row = flowEl('div', 'run-upstream-item');
    const head = flowEl('div', 'run-upstream-head');
    head.appendChild(flowEl('code', 'run-upstream-id', item.key));
    if (node.state) head.appendChild(nodeStateTag(node));
    row.appendChild(head);
    if (!node.error && !node.pruned && !node.blob && !node.preview && node.output !== undefined) {
      row.appendChild(clampedPreview(JSON.stringify(node.output, null, 2)));
    } else {
      appendOutputBlocks(row, run, node, { nodeId: item.key });
    }
    section.appendChild(row);
    shown += 1;
  });
  return shown ? section : null;
}

function appendPauseUpstream(panel, run, definition) {
  const upstream = upstreamResultsSection(run, definition, run && run.pause_node);
  if (upstream) panel.appendChild(upstream);
}

function displayValueText(value) {
  if (typeof value === 'string') return value;
  if (value === undefined) return '';
  return JSON.stringify(value, null, 2);
}

// 人工节点 display 映射的求值结果（run.display）：审核页按字段名只读展示。
function appendPauseDisplay(container, run) {
  const display = run && run.display;
  if (!display || typeof display !== 'object' || Array.isArray(display)) return false;
  const keys = Object.keys(display);
  if (!keys.length) return false;
  const section = flowEl('div', 'run-display');
  keys.forEach(function (key) {
    const row = flowEl('div', 'run-display-row');
    row.appendChild(flowEl('span', 'run-display-key', key));
    const value = flowEl('div', 'run-display-value');
    value.appendChild(clampedPreview(displayValueText(display[key])));
    row.appendChild(value);
    section.appendChild(row);
  });
  container.appendChild(section);
  return true;
}

function appendPauseContext(panel, run, definition) {
  if (appendPauseDisplay(panel, run)) return;
  appendPauseUpstream(panel, run, definition);
}

function pausePanel(run, definition) {
  const panel = flowEl('div', 'run-pause');
  const actions = flowEl('div', 'run-pause-actions');
  if (run.pause_reason === 'gate') {
    panel.appendChild(pauseHeading(pauseTitle(run, definition, '等待审批')));
    appendPauseContext(panel, run, definition);
    actions.appendChild(button('提交', '', function () { approveRun(run); }));
  } else if (run.pause_reason === 'wait_input') {
    panel.appendChild(pauseHeading(pauseTitle(run, definition, '等待数据')));
    appendPauseContext(panel, run, definition);
    panel.appendChild(runFormFields(run.form));
    actions.appendChild(button('提交', '', function () { submitRunForm(run, panel); }));
  } else if (run.pause_reason === 'wait') {
    panel.appendChild(pauseHeading(
      pauseTitle(run, definition, '等待数据'),
      run.signal ? '信号 ' + run.signal : undefined));
    appendPauseContext(panel, run, definition);
    const schema = run.form || run.signal_schema;
    if (schema && schema.properties && Object.keys(schema.properties).length) {
      // 字段由引擎从下游引用推导（#828）；值按 JSON 解析，解析不了按字符串。
      panel.appendChild(runFormFields(schema));
      actions.appendChild(button('提交', '', function () { signalRunForm(run, panel); }));
      // 提交前先看清会发什么（#907）：这里的字段没有类型声明时就是字符串。
      mountSignalPreview(panel, run);
    } else {
      const payloadField = flowEl('label', 'flow-field');
      payloadField.appendChild(flowEl('span', 'flow-field-name', 'payload（JSON，可留空）'));
      const payload = flowEl('textarea', 'flow-textarea');
      payload.dataset.signalPayload = '1';
      payloadField.appendChild(payload);
      panel.appendChild(payloadField);
      actions.appendChild(button('提交', '', function () { signalRun(run, payload); }));
    }
  } else if (run.pause_reason === 'interrupted') {
    panel.appendChild(pauseHeading(
      pauseTitle(run, definition, '等待裁决'),
      '中断恢复：选一个节点，决定重试、判失败还是直接给成功结果。'));
    appendPauseContext(panel, run, definition);
    panel.appendChild(recoverFields(run));
    actions.appendChild(button('提交', '', function () { recoverRun(run, panel); }));
  } else if (run.pause_reason === 'manual') {
    panel.appendChild(pauseHeading('已暂停', '手动暂停：点上方「恢复运行」继续执行。'));
  } else if (run.pause_reason === 'journal_limit') {
    // 上限现场由 daemon 的 journal store 给（events/bytes/先到的阈值），
    // 压缩后由同一个控制方法直接继续，不需要再点一次恢复。
    panel.appendChild(pauseHeading('journal 超限',
      'journal 达到保留上限（' + journalLimitText(run.journal_limit) + '）：压缩 journal 后继续执行。'));
    actions.appendChild(button('提交', '', function () { compactRun(run); }));
  } else {
    panel.appendChild(pauseHeading('暂停原因未知', '先刷新查看控制面状态。'));
  }
  if (actions.childElementCount) {
    actions.appendChild(button('取消任务', 'ghost', function () { cancelRun(run); }));
    panel.appendChild(actions);
  }
  return panel;
}

// journal 上限现场的单行文本；缺字段时显示 --，不编造计数。
function journalLimitText(limit) {
  if (!limit || typeof limit !== 'object') return '--';
  const cause = limit.cause === 'bytes' ? '字节数' : '事件数';
  return 'events=' + (limit.events === undefined ? '--' : String(limit.events))
    + '，bytes=' + (limit.bytes === undefined ? '--' : String(limit.bytes))
    + '，先到：' + cause;
}

function formField(name, schema, required) {
  const field = flowEl('label', 'flow-field');
  // 输入框前只显示字段描述（title/description），没有描述才退回字段名。
  const description = schema.title || schema.description || '';
  const label = flowEl('span', 'flow-field-name', (description || name) + (required ? ' *' : ''));
  field.appendChild(label);
  const type = Array.isArray(schema.type) ? schema.type.filter(function (item) { return item !== 'null'; })[0] : schema.type;
  let control;
  if (Array.isArray(schema.enum) && schema.enum.length) {
    control = document.createElement('select');
    schema.enum.forEach(function (value) {
      const option = flowEl('option', null, String(value));
      option.value = String(value);
      control.appendChild(option);
    });
    control.dataset.formKind = 'string';
  } else if (type === 'boolean') {
    control = document.createElement('select');
    [['true', 'true'], ['false', 'false']].forEach(function (pair) {
      const option = flowEl('option', null, pair[1]);
      option.value = pair[0];
      control.appendChild(option);
    });
    control.dataset.formKind = 'bool';
  } else if (type === 'number' || type === 'integer') {
    control = document.createElement('input');
    control.type = 'number';
    if (type === 'integer') control.step = '1';
    control.dataset.formKind = type;
  } else if (type === 'object' || type === 'array') {
    control = flowEl('textarea', 'flow-textarea');
    control.dataset.formKind = 'json';
  } else {
    control = document.createElement('input');
    control.type = 'text';
    control.dataset.formKind = 'string';
  }
  control.dataset.formField = name;
  field.appendChild(control);
  return field;
}

function runFormFields(form) {
  const box = flowEl('div', 'run-form');
  const schema = form && typeof form === 'object' ? form : {};
  const properties = schema.properties && typeof schema.properties === 'object' ? schema.properties : null;
  if (!properties || !Object.keys(properties).length) {
    const field = flowEl('label', 'flow-field');
    field.appendChild(flowEl('span', 'flow-field-name', 'values（JSON）'));
    const area = flowEl('textarea', 'flow-textarea');
    area.dataset.formJson = '1';
    area.value = '{}';
    field.appendChild(area);
    box.appendChild(field);
    return box;
  }
  const required = Array.isArray(schema.required) ? schema.required : [];
  Object.keys(properties).forEach(function (name) {
    const field = properties[name] && typeof properties[name] === 'object' ? properties[name] : {};
    box.appendChild(formField(name, field, required.indexOf(name) >= 0));
  });
  return box;
}

function gatherFormValues(container) {
  const jsonArea = container.querySelector('[data-form-json]');
  if (jsonArea) {
    let parsed;
    try {
      parsed = JSON.parse(jsonArea.value || '{}');
    } catch (_) {
      throw new Error('表单值不是合法 JSON');
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('表单值必须是 JSON 对象');
    return parsed;
  }
  const values = {};
  const controls = container.querySelectorAll('[data-form-field]');
  for (let index = 0; index < controls.length; index += 1) {
    const control = controls[index];
    const name = control.dataset.formField;
    const kind = control.dataset.formKind;
    const raw = control.value;
    if (raw === '') continue;
    if (kind === 'json') {
      try {
        values[name] = JSON.parse(raw);
      } catch (_) {
        throw new Error('字段 ' + name + ' 不是合法 JSON');
      }
    } else if (kind === 'number') {
      values[name] = Number(raw);
    } else if (kind === 'integer') {
      values[name] = Number(raw);
    } else if (kind === 'bool') {
      values[name] = raw === 'true';
    } else {
      values[name] = raw;
    }
  }
  return values;
}

function recoverFields(run) {
  const box = flowEl('div', 'run-recover');
  const nodes = run.nodes || {};
  const ids = Object.keys(nodes).sort();
  const nodeField = flowEl('label', 'flow-field');
  nodeField.appendChild(flowEl('span', 'flow-field-name', '节点'));
  const nodeSelect = document.createElement('select');
  nodeSelect.dataset.recoverNode = '1';
  ids.forEach(function (id) {
    const option = flowEl('option', null, id + ' · ' + (NODE_STATE_TEXT[nodes[id].state] || nodes[id].state));
    option.value = id;
    nodeSelect.appendChild(option);
  });
  if (run.pause_node && ids.indexOf(run.pause_node) >= 0) nodeSelect.value = run.pause_node;
  nodeField.appendChild(nodeSelect);
  box.appendChild(nodeField);

  const actionField = flowEl('label', 'flow-field');
  actionField.appendChild(flowEl('span', 'flow-field-name', '动作'));
  const actionSelect = document.createElement('select');
  actionSelect.dataset.recoverAction = '1';
  [['retry', '重试（重新派发）'], ['fail', '判为失败'], ['success', '直接给成功输出']].forEach(function (pair) {
    const option = flowEl('option', null, pair[1]);
    option.value = pair[0];
    actionSelect.appendChild(option);
  });
  actionField.appendChild(actionSelect);
  box.appendChild(actionField);

  const outputField = flowEl('label', 'flow-field');
  outputField.appendChild(flowEl('span', 'flow-field-name', 'output（仅 success 时使用，JSON）'));
  const output = flowEl('textarea', 'flow-textarea');
  output.dataset.recoverOutput = '1';
  outputField.appendChild(output);
  box.appendChild(outputField);

  const noteField = flowEl('label', 'flow-field');
  noteField.appendChild(flowEl('span', 'flow-field-name', '备注（可留空）'));
  const note = document.createElement('input');
  note.type = 'text';
  note.dataset.recoverNote = '1';
  noteField.appendChild(note);
  box.appendChild(noteField);
  return box;
}

function runError(message) {
  toast(message, 'err');
}

/// 两次拉回来的投影是不是同一份：列表投影的 `nodes` 是空对象而不是缺省，只判
/// truthy 会把列表行当完整投影（#912 / #914）；暂停元数据与表单 schema 任一
/// 变化都算变了。图页与运行详情共用这一条判定。
function projectionUnchanged(previous, run) {
  return !!previous &&
    previous.nodes !== undefined &&
    Object.keys(previous.nodes).length > 0 &&
    previous.last_seq === run.last_seq &&
    previous.status === run.status &&
    previous.pause_reason === run.pause_reason &&
    previous.wait_id === run.wait_id &&
    previous.pause_node === run.pause_node &&
    JSON.stringify(previous.form || null) === JSON.stringify(run.form || null) &&
    JSON.stringify(previous.signal_schema || null) === JSON.stringify(run.signal_schema || null);
}

function controlDone(message) {
  toast(message, 'ok');
  // 动作成功就说明这次暂停已经解决：把「继续运行」弹框收掉（#909）。失败时
  // 弹框保持打开，操作者可以改值重试。
  closeRunContinue();
  refreshRuns();
  refreshRunDialog();
  refreshRunGraph();
}

/// 关掉「继续运行」弹框（如果开着）。
function closeRunContinue() {
  if (!RUN_CONTINUE) return;
  const dialog = RUN_CONTINUE;
  RUN_CONTINUE = null;
  try { dialog.close(); } catch (_) {}
}

function controlFailed(prefix, error) {
  if (String(error.message) === '需要登录') return;
  const detail = error.path ? error.path + '：' + error.message : error.message;
  runError(prefix + '：' + detail);
  refreshRunDialog();
  refreshRunGraph();
}

function waitIdOf(run) {
  if (run.wait_id) return run.wait_id;
  throw new Error('这条 run 没有 wait_id，控制面不能兑现这个动作');
}

function approveRun(run) {
  let waitId;
  try {
    waitId = waitIdOf(run);
  } catch (error) {
    runError(error.message);
    return;
  }
  flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/approve', { wait_id: waitId }).then(function () {
    controlDone('已批准 ' + run.run_id);
  }).catch(function (error) { controlFailed('批准失败', error); });
}

function submitRunForm(run, panel) {
  let values;
  let waitId;
  try {
    waitId = waitIdOf(run);
    // 表单在调用方给的面板里（运行详情或运行图的继续弹框），不依赖 RUN_DIALOG。
    const form = panel && panel.querySelector ? panel.querySelector('.run-form') : null;
    if (!form) throw new Error('没有可提交的表单，先刷新这条运行');
    values = gatherFormValues(form);
  } catch (error) {
    runError(error.message);
    return;
  }
  flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/submit', { wait_id: waitId, values: values }).then(function () {
    controlDone('已提交表单 ' + run.run_id);
  }).catch(function (error) { controlFailed('提交失败', error); });
}

// wait 的 payload 字段由引擎从下游引用推导（#828）：gatherFormValues 已经把
// number/bool/json 控件转成对应类型；只有无类型的文本值再按 JSON 解析一次
// （"7" → 7），解析不了按字符串。
//
// schema 声明了类型时要按类型校验（#907）：提示里写着 number 的字段填 `o`，
// 以前照收成字符串，等到下游 `$add` 才炸；现在当场报错，run 不动。
function signalPayloadFromForm(panel, schema) {
  const values = gatherFormValues(panel);
  const declared = schema && schema.properties && typeof schema.properties === 'object'
    ? schema.properties
    : {};
  const payload = {};
  Object.keys(values).forEach(function (name) {
    const value = values[name];
    if (value === undefined || value === null) return;
    if (typeof value !== 'string') {
      payload[name] = value;
      return;
    }
    const raw = value.trim();
    if (!raw) return;
    const field = declared[name] && typeof declared[name] === 'object' ? declared[name] : {};
    const type = Array.isArray(field.type)
      ? field.type.filter(function (item) { return item !== 'null'; })[0]
      : field.type;
    if (type === 'number' || type === 'integer') {
      const number = Number(raw);
      if (!Number.isFinite(number)) throw new Error('字段 ' + name + ' 需要数字，收到 ' + raw);
      payload[name] = type === 'integer' ? Math.trunc(number) : number;
      return;
    }
    if (type === 'boolean') {
      if (raw !== 'true' && raw !== 'false') {
        throw new Error('字段 ' + name + ' 需要 true / false，收到 ' + raw);
      }
      payload[name] = raw === 'true';
      return;
    }
    try {
      payload[name] = JSON.parse(raw);
    } catch (_) {
      payload[name] = raw;
    }
  });
  return payload;
}

/// 发送前的载荷预览：把「会提交什么」摆在提交按钮旁边，少一次试错（#907）。
function mountSignalPreview(panel, run) {
  const form = panel.querySelector('.run-form');
  if (!form) return;
  const preview = flowEl('pre', 'run-payload-preview');
  const refresh = function () {
    let text;
    try {
      text = '将提交：' + JSON.stringify(signalPayloadFromForm(form, run.form || run.signal_schema));
    } catch (error) {
      text = '将提交：' + error.message;
    }
    preview.textContent = text;
  };
  form.addEventListener('input', refresh);
  form.addEventListener('change', refresh);
  refresh();
  panel.appendChild(preview);
}

// 两个入口共用一次 POST：payload 为 undefined 时请求体不带 payload 字段。
function postSignal(run, payload) {
  const body = { wait_id: waitIdOf(run) };
  if (payload !== undefined) body.payload = payload;
  flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/signal', body).then(function () {
    controlDone('已发送信号 ' + run.run_id);
  }).catch(function (error) { controlFailed('发送信号失败', error); });
}

function signalRunForm(run, panel) {
  let payload;
  try {
    payload = signalPayloadFromForm(panel && panel.querySelector ? panel.querySelector('.run-form') || panel : panel, run.form || run.signal_schema);
  } catch (error) {
    runError(error.message);
    return;
  }
  postSignal(run, payload);
}

function signalRun(run, payloadArea) {
  const raw = payloadArea ? payloadArea.value.trim() : '';
  let payload;
  try {
    payload = raw ? JSON.parse(raw) : undefined;
  } catch (error) {
    runError(error instanceof SyntaxError ? 'payload 不是合法 JSON' : error.message);
    return;
  }
  postSignal(run, payload);
}

function recoverRun(run, panel) {
  const recover = panel && panel.querySelector ? panel.querySelector('.run-recover') : null;
  if (!recover) {
    runError('没有可提交的裁决表单，先刷新这条运行');
    return;
  }
  const node = recover.querySelector('[data-recover-node]');
  const action = recover.querySelector('[data-recover-action]');
  const outputArea = recover.querySelector('[data-recover-output]');
  const noteInput = recover.querySelector('[data-recover-note]');
  const body = { node: node ? node.value : '', action: action ? action.value : 'retry' };
  if (!body.node) {
    runError('先选一个节点');
    return;
  }
  const raw = outputArea ? outputArea.value.trim() : '';
  if (raw) {
    try {
      body.output = JSON.parse(raw);
    } catch (_) {
      runError('output 不是合法 JSON');
      return;
    }
  }
  if (noteInput && noteInput.value.trim()) body.note = noteInput.value.trim();
  flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/recover', body).then(function () {
    controlDone('已提交恢复动作 ' + run.run_id);
  }).catch(function (error) { controlFailed('恢复失败', error); });
}

function cancelRun(run) {
  confirmAction({
    title: '取消运行？',
    message: 'run ' + run.run_id + ' 会收到取消请求；已派发的步骤按控制面的收尾规则结束。',
    confirmLabel: '取消运行',
    danger: true
  }).then(function (ok) {
    if (!ok) return;
    flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/cancel?reason=' + encodeURIComponent('控制台取消')).then(function () {
      controlDone('已请求取消 ' + run.run_id);
    }).catch(function (error) { controlFailed('取消失败', error); });
  });
}

function deleteRun(run) {
  confirmAction({
    title: '删除运行记录？',
    message: 'run ' + run.run_id + ' 的 journal 会被删除，记录不可恢复。',
    confirmLabel: '删除',
    danger: true
  }).then(function (ok) {
    if (!ok) return;
    flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id), undefined, 'DELETE').then(function () {
      toast('已删除 run ' + run.run_id, 'ok');
      if (RUN_DIALOG && RUN_DIALOG.run && RUN_DIALOG.run.run_id === run.run_id) RUN_DIALOG.dialog.close();
      if (RUN_GRAPH && RUN_GRAPH.id === run.run_id) closeRunGraph();
      refreshRuns();
    }).catch(function (error) { controlFailed('删除失败', error); });
  });
}

// blob 投影（#798）：视图里只有 preview + 引用；「查看完整输出」按需向 face
// 直接读盘（不经过控制帧，大输出不受帧限制）。
function blobDigest(blob) {
  return String((blob && blob.id) || '').replace(/^sha256:/, '');
}

function openFullOutput(run, blob, label) {
  const title = label || '完整输出';
  const digest = blobDigest(blob);
  if (!digest) return;
  api('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/blobs/' + encodeURIComponent(digest)).then(function (value) {
    // blob 里的值可能是图片/视频 URL（#840）：大输出走 blob 以后也要能渲染，
    // 不能一律塞进 <pre>。
    if (mediaKindOf(value)) {
      openContentValue(title, value);
      return;
    }
    openOutputDialog(
      title,
      JSON.stringify(value, null, 2),
      (blob.bytes || 0) + ' 字节（完整值只按需读取，视图里只保留 preview）。'
    );
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast(title + '读取失败：' + error.message, 'err');
  });
}

function fullOutputButton(run, blob) {
  return button('查看完整输出', 'ghost', function () { openFullOutput(run, blob); });
}

// 详情页输出只露 5 行（#825）：限高由 CSS 做，挂载后测量真实溢出，
// 溢出才补「查看完整输出」按钮；单行超长折行同样算没显示全。
// 大输出只把前 500 字符放进 DOM：完整文本留在元素的 JS 属性里，点
// 「查看完整输出」再展示（#838/#839）。CSS 的 5 行裁剪仍是第二道保险。
function clampedPreview(text, options) {
  const settings = options || {};
  const full = text === undefined || text === null ? '' : String(text);
  const pre = flowEl('pre', 'preview clamped', full);
  pre.dataset.clamped = '1';
  // blob/truncated 输出自己就有「查看完整输出」（按需走 blob 或 content 接口），
  // 不再挂第二个同名按钮。
  if (settings.noButton) pre.dataset.noClampButton = '1';
  if (settings.button) pre.dataset.clampButton = settings.button;
  if (settings.title) pre.dataset.clampTitle = settings.title;
  return pre;
}

function mountOutputClamps(root) {
  const pres = root.querySelectorAll('pre[data-clamped]');
  for (let index = 0; index < pres.length; index += 1) {
    const pre = pres[index];
    if (pre.dataset.noClampButton) continue;
    if (pre.scrollHeight <= pre.clientHeight + 1) continue;
    const label = pre.dataset.clampButton || '查看完整输出';
    const title = pre.dataset.clampTitle || '完整输出';
    const full = flowEl('button', 'ghost', label);
    full.type = 'button';
    full.onclick = function () {
      openOutputDialog(title, pre.textContent);
    };
    pre.parentNode.insertBefore(full, pre.nextSibling);
  }
}

// 完整输出按需读回（#840）：文本走 /content，blob 走现有 /blobs 静态服务。
function fullNodeContentButton(run, nodeId) {
  return button('查看完整输出', 'ghost', function () { openFullNodeContent(run, nodeId); });
}

function openFullNodeContent(run, nodeId) {
  const url = '/api/v1/runs/' + encodeURIComponent(run.run_id) + '/content'
    + (nodeId ? '?node=' + encodeURIComponent(nodeId) : '');
  api(url).then(function (payload) {
    if (!payload || payload.kind === 'empty') {
      toast('这个输出没有可读内容', 'info');
      return;
    }
    if (payload.kind === 'blob') {
      openFullOutput(run, { id: payload.digest, bytes: payload.bytes || 0 });
      return;
    }
    openContentValue(nodeId ? '节点 ' + nodeId + ' 输出' : 'run 输出', payload.value);
  }).catch(function (error) {
    if (String(error.message) === '需要登录') return;
    toast('读取完整输出失败：' + error.message, 'err');
  });
}

// 媒体输出（图片/视频）只认可访问 URL 或 data URL；其余按 JSON 文本展示。
function mediaKindOf(value) {
  const text = typeof value === 'string'
    ? value
    : (value && typeof value === 'object'
      ? (typeof value.url === 'string' ? value.url : (typeof value.src === 'string' ? value.src : ''))
      : '');
  if (!text) return null;
  if (/^data:image\//i.test(text) || /^https?:\/\/.*\.(png|jpe?g|gif|webp|svg)(\?|$)/i.test(text)) return 'image';
  if (/^data:video\//i.test(text) || /^https?:\/\/.*\.(mp4|webm|mov|m4v)(\?|$)/i.test(text)) return 'video';
  return null;
}

function openContentValue(title, value) {
  const kind = mediaKindOf(value);
  if (!kind) {
    openOutputDialog(title, typeof value === 'string' ? value : JSON.stringify(value, null, 2));
    return;
  }
  const src = typeof value === 'string' ? value : (value.url || value.src);
  const dialog = openDialog({
    title: title,
    hint: kind === 'image' ? '图片输出（可访问 URL）' : '视频输出（可访问 URL）',
    className: 'run-dialog',
    width: '900px'
  });
  const media = flowEl(kind === 'image' ? 'img' : 'video', 'run-media');
  media.src = src;
  if (kind === 'video') media.controls = true;
  dialog.body.appendChild(media);
  dialog.actions.appendChild(button('关闭', 'ghost', function () { dialog.close(); }));
}

function openOutputDialog(title, text, hint) {
  const dialog = openDialog({
    title: title,
    hint: hint || '按文本原样展示；关闭后回到运行详情。',
    className: 'run-dialog',
    width: '900px'
  });
  const area = flowEl('textarea', 'preview run-output-text');
  area.readOnly = true;
  area.spellcheck = false;
  area.value = text;
  dialog.body.appendChild(area);
  // Opening the dialog is a copy operation most of the time: select the whole
  // value so Ctrl+C works immediately, while Ctrl+A still re-selects it.
  area.focus();
  area.select();
  // select() 把视口滚到选区末尾：几十 KB 的输出一打开就停在最后一行。
  // 打开弹框是来读的，把头放回去；全选范围不变，Ctrl+C 仍能整段复制。
  area.scrollTop = 0;
  dialog.actions.appendChild(button('关闭', 'ghost', function () { dialog.close(); }));
}

// 失败节点重试（#829）：同一 run 从该节点继续，复用已成功节点的输出；只对
// failed run 的顶层失败节点给入口，嵌套节点的错误由后端拒绝。
/// 从失败节点继续同一条 run；弹框的节点行与运行图的抽屉共用这一份。
function retryRunFromNode(run, nodeId, options) {
  const settings = options || {};
  const ask = settings.confirm === false
    ? Promise.resolve(true)
    : confirmAction({
      title: '从失败节点重试？',
      message: 'run ' + run.run_id + ' 会从节点 ' + nodeId + ' 继续：重跑该节点及其下游，已成功的节点不重跑。',
      confirmLabel: '重试'
    });
  ask.then(function (ok) {
    if (!ok) return;
    flowPost('/api/v1/runs/' + encodeURIComponent(run.run_id) + '/retry', { node: nodeId }).then(function () {
      controlDone('已重试节点 ' + nodeId);
    }).catch(function (error) { controlFailed('重试失败', error); });
  });
}

function retryNodeButton(run, nodeId) {
  const retry = flowEl('button', 'run-node-retry');
  retry.innerHTML = ROW_ACTION_ICONS.retry;
  retry.type = 'button';
  retry.title = '从这个失败节点继续执行';
  retry.setAttribute('aria-label', '重试');
  retry.onclick = function () { retryRunFromNode(run, nodeId); };
  return retry;
}

// ---- 节点表：按逻辑节点聚合循环/区域的执行轮次（#830） --------------------
//
// 事件 id 是帧限定的：`loop#100/step`（嵌套再叠 `parent/<node>#<frame>`）。
// 平铺会让 100 轮递归变成 100 行；这里折叠成逻辑节点一行，执行次数按帧号
// 排序，每次执行是一个带状态色的数字按钮，点开看该次输出。

// 图上的节点顺序（#865）：从入度为 0 的节点按文档顺序出发，沿边 BFS 展开，
// 同一节点的多条出边按边的先后；`body` 里的嵌套节点跟在它的容器后面。
// 运行详情的节点表按这份序号从上到下排，跟画布的连线一致。
function graphOrder(definition) {
  const graph = (definition && definition.graph) || {};
  const topNodes = Array.isArray(graph.nodes) ? graph.nodes : [];
  const entries = [];
  const visit = function (node) {
    if (!node || !node.id) return;
    entries.push(node.id);
    const body = node.body;
    if (body && Array.isArray(body.nodes)) body.nodes.forEach(visit);
  };
  topNodes.forEach(visit);
  const outgoing = new Map();
  const indegree = new Map();
  entries.forEach(function (id) { indegree.set(id, 0); });
  (Array.isArray(graph.edges) ? graph.edges : []).forEach(function (edge) {
    if (!edge || !edge.from || !edge.to) return;
    const list = outgoing.get(edge.from) || [];
    list.push(edge.to);
    outgoing.set(edge.from, list);
    if (indegree.has(edge.to)) indegree.set(edge.to, indegree.get(edge.to) + 1);
  });
  const queue = topNodes
    .map(function (node) { return node && node.id; })
    .filter(function (id) { return id && indegree.get(id) === 0; });
  const order = [];
  const seen = new Set();
  while (queue.length) {
    const id = queue.shift();
    if (seen.has(id)) continue;
    seen.add(id);
    order.push(id);
    (outgoing.get(id) || []).forEach(function (to) {
      if (!indegree.has(to)) return;
      indegree.set(to, indegree.get(to) - 1);
      if (indegree.get(to) === 0) queue.push(to);
    });
  }
  // 环里剩下的节点（理论上有 compile 拦着）按文档顺序补在后面。
  entries.forEach(function (id) { if (!seen.has(id)) order.push(id); });
  return order;
}

function logicalNodeId(id) {
  const last = String(id).split('/').pop();
  return last.replace(/#\d+$/, '');
}

function nodeRunOrder(id) {
  const frames = String(id).match(/#\d+/g);
  return frames ? Number(frames[frames.length - 1].slice(1)) : 0;
}

function groupNodeRuns(nodes) {
  const groups = new Map();
  Object.keys(nodes).forEach(function (id) {
    const logical = logicalNodeId(id);
    const entries = groups.get(logical) || [];
    entries.push({ id: id, node: nodes[id] });
    groups.set(logical, entries);
  });
  groups.forEach(function (entries) {
    entries.sort(function (left, right) {
      const byOrder = nodeRunOrder(left.id) - nodeRunOrder(right.id);
      return byOrder !== 0 ? byOrder : left.id.localeCompare(right.id);
    });
  });
  return groups;
}

// 组内汇总：按优先级 failed > started > pending > cancelled > skipped > succeeded，
// retry 后的 Pending 不会被旧的成功记录盖住（#832）。
function nodeGroupState(entries) {
  const states = entries.map(function (entry) { return entry.node.state; });
  if (states.includes('failed')) return 'failed';
  if (states.includes('started')) return 'started';
  if (states.includes('pending')) return 'pending';
  if (states.includes('cancelled')) return 'cancelled';
  if (states.includes('skipped')) return 'skipped';
  return 'succeeded';
}

function nodeRunClass(state) {
  if (state === 'succeeded') return 'ok';
  if (state === 'failed') return 'bad';
  if (state === 'started') return 'run';
  return 'muted';
}

function nodeRunButton(run, entry, ordinal) {
  const state = entry.node.state;
  const button = flowEl('button', 'run-node-run ' + nodeRunClass(state), String(ordinal));
  button.type = 'button';
  button.title = '第 ' + ordinal + ' 次执行：' + (NODE_STATE_TEXT[state] || state)
    + ((entry.node.attempts || 0) > 1 ? '（' + entry.node.attempts + ' 次尝试）' : '');
  button.onclick = function () { openNodeRunDialog(run, entry, ordinal); };
  return button;
}

// 只有循环/区域节点需要折叠（事件 id 带 `#<frame>/` 前缀，或同一逻辑节点
// 执行多次）；普通节点保持旧的一行内联输出（#837）。
function isLoopGroup(entries, logical) {
  return entries.length > 1 || entries[0].id !== logical;
}

// 普通节点的输出单元格：错误/保留策略/blob/内联输出，与 #825/#829 一致。
// 输出块（#840 / #863）：错误 / 保留策略 / blob / preview 一条级联。节点表、
// 单次执行弹框与 run 输出共用它，免得同一套判断写三遍。
function appendOutputBlocks(container, run, source, options) {
  const settings = options || {};
  const nodeId = settings.nodeId || null;
  if (source.error) {
    container.appendChild(flowEl('div', 'preview bad', (source.error.class ? source.error.class + '：' : '') + (source.error.detail || '')));
  } else if (source.pruned) {
    // blob 被删、preview 还在：只画 preview，不再说输出没了（#869）；截断的
    // 这份保留预览仍要能展开看全（#875），按钮只开这一份文本，不打已删的 blob。
    if (source.preview) {
      container.appendChild(
        clampedPreview(source.preview, { button: '查看保留的输出', title: '保留的输出' })
      );
    } else {
      container.appendChild(flowEl('div', 'preview', '输出已按保留策略删除'));
    }
  } else if (source.blob) {
    container.appendChild(clampedPreview(source.preview || '', { noButton: true }));
    container.appendChild(fullOutputButton(run, source.blob));
  } else if (source.preview) {
    // 后端只给前 500 字符预览（#840）；truncated 时按钮按需取完整内容。
    container.appendChild(clampedPreview(source.preview, source.truncated ? { noButton: true } : undefined));
    if (source.truncated) container.appendChild(fullNodeContentButton(run, nodeId));
  }
  return container;
}

function nodeOutputCell(run, nodeId, node) {
  const cell = flowEl('td');
  if (node.error || node.pruned || node.blob || node.preview) {
    appendOutputBlocks(cell, run, node, { nodeId: nodeId });
  } else {
    cell.textContent = '--';
  }
  return cell;
}

function runNodes(run, nodeOrder, orderError) {
  const section = flowEl('section', 'run-section');
  section.appendChild(flowEl('h3', 'run-section-title', '节点'));
  // 节点序从调用方传进来（#875）：这一层只排表，不自己去找运行详情状态。
  if (orderError) {
    section.appendChild(
      flowEl('p', 'flow-hint', '按定义排节点失败（' + orderError + '），下面按事件顺序显示。')
    );
  }
  const nodes = run.nodes || {};
  const groups = groupNodeRuns(nodes);
  if (!groups.size) {
    section.appendChild(flowEl('p', 'run-empty', '还没有节点事件。'));
    return section;
  }
  const orderRank = new Map();
  (nodeOrder || []).forEach(function (id, index) { if (!orderRank.has(id)) orderRank.set(id, index); });
  const rankOf = function (id) {
    return orderRank.has(id) ? orderRank.get(id) : Number.MAX_SAFE_INTEGER;
  };
  // 兜底比较用码点：localeCompare 跟宿主 locale 走，顺序会因机器而异（#874）。
  const byCodepoint = function (left, right) {
    return left < right ? -1 : left > right ? 1 : 0;
  };
  const logicalIds = Array.from(groups.keys()).sort(function (left, right) {
    const delta = rankOf(left) - rankOf(right);
    return delta !== 0 ? delta : byCodepoint(left, right);
  });
  const wrap = flowEl('div', 'run-nodes-wrap');
  const table = flowEl('table', 'run-nodes');
  const head = flowEl('thead');
  const headRow = flowEl('tr');
  ['节点', '状态', '尝试', '耗时', '输出 / 执行次数'].forEach(function (label) {
    headRow.appendChild(flowEl('th', null, label));
  });
  head.appendChild(headRow);
  table.appendChild(head);
  const body = flowEl('tbody');
  logicalIds.forEach(function (logical) {
    const entries = groups.get(logical);
    const row = flowEl('tr');
    row.appendChild(flowEl('td', 'run-node-id', logical));
    const stateCell = flowEl('td');
    if (isLoopGroup(entries, logical)) {
      // 循环/区域：一行聚合，执行次数按钮点开看单次输出。
      const groupState = nodeGroupState(entries);
      stateCell.appendChild(nodeStateTag({ state: nodeGroupState(entries) }));
      row.appendChild(stateCell);
      row.appendChild(flowEl('td', 'run-node-attempts', '--'));
      const groupDuration = flowEl(
        'td',
        'run-node-duration' + (groupState === 'started' ? ' run' : ''),
        groupDurationText(entries)
      );
      groupDuration.title = groupDurationTitle(entries);
      groupDuration.dataset.duration = JSON.stringify(
        entries.map(function (entry) { return timingOf(entry.node); })
      );
      row.appendChild(groupDuration);
      const runsCell = flowEl('td', 'run-node-runs');
      entries.forEach(function (entry, index) {
        runsCell.appendChild(nodeRunButton(run, entry, index + 1));
      });
      row.appendChild(runsCell);
    } else {
      // 普通节点：保持以前的内联输出。
      const node = entries[0].node;
      stateCell.appendChild(nodeStateTag(node));
      if (node.state === 'failed' && run.status === 'failed') {
        stateCell.appendChild(retryNodeButton(run, entries[0].id));
      }
      row.appendChild(stateCell);
      row.appendChild(flowEl('td', 'run-node-attempts', String(node.attempts || 0)));
      const duration = flowEl(
        'td',
        'run-node-duration' + (node.state === 'started' ? ' run' : ''),
        nodeDurationText(node)
      );
      if (node.started_at) {
        duration.title = node.finished_at
          ? node.started_at + ' → ' + node.finished_at
          : '开始于 ' + node.started_at;
      }
      duration.dataset.duration = JSON.stringify([timingOf(node)]);
      row.appendChild(duration);
      row.appendChild(nodeOutputCell(run, entries[0].id, node));
    }
    body.appendChild(row);
  });
  table.appendChild(body);
  wrap.appendChild(table);
  section.appendChild(wrap);
  return section;
}

// 节点表最多露 5 行（含表头）：必须等表格挂进文档后再测行高，否则
// offsetHeight 全是 0，max-height 会被设成 0 把表压没（#836）。
function mountNodeTables(root) {
  root.querySelectorAll('.run-nodes-wrap').forEach(function (wrap) {
    const head = wrap.querySelector('thead');
    const rows = wrap.querySelectorAll('tbody tr');
    if (!head || !rows.length || rows.length <= 5) return;
    wrap.style.maxHeight = (head.offsetHeight + rows[0].offsetHeight * 5) + 'px';
  });
}

// 单次执行的输出弹框：错误/保留策略/blob/preview 与原来节点表里的展示一致，
// 但只在点数字时打开（#830）。
function openNodeRunDialog(run, entry, ordinal) {
  const node = entry.node || {};
  const dialog = openDialog({
    title: logicalNodeId(entry.id) + ' · 第 ' + ordinal + ' 次执行',
    hint: '事件 id：' + entry.id,
    className: 'run-dialog',
    width: '900px'
  });
  const meta = flowEl('dl', 'run-meta');
  metaField(meta, '状态', NODE_STATE_TEXT[node.state] || node.state);
  metaField(meta, '尝试', String(node.attempts || 0));
  metaField(meta, '耗时', nodeDurationText(node));
  dialog.body.appendChild(meta);
  appendOutputBlocks(dialog.body, run, node, { nodeId: entry.id });
  if (!node.error && !node.pruned && !node.blob && !node.preview) {
    dialog.body.appendChild(flowEl('p', 'run-empty', '还没有输出。'));
  }
  mountOutputClamps(dialog.body);
  dialog.actions.appendChild(button('关闭', 'ghost', function () { dialog.close(); }));
}

function failureCounts(run) {
  const nodes = run.nodes || {};
  let failed = 0;
  let skipped = 0;
  Object.keys(nodes).forEach(function (id) {
    if (nodes[id].state === 'failed') failed += 1;
    if (nodes[id].state === 'skipped') skipped += 1;
  });
  return { failed: failed, skipped: skipped };
}

function runResult(run) {
  const section = flowEl('section', 'run-section');
  section.appendChild(flowEl('h3', 'run-section-title', '输出'));
  appendOutputBlocks(section, run, run, { nodeId: null });
  // `wire()` 恒清空 output（#840），空态只能看 preview/blob/error 三个投影字段。
  if (!run.error && !run.blob && !run.preview) {
    section.appendChild(flowEl('p', 'run-empty', 'run 还没有输出。'));
  }
  if (run.partial) {
    const counts = failureCounts(run);
    section.appendChild(flowEl('p', 'run-note', '部分成功：' + counts.failed + ' 个步骤失败、' + counts.skipped + ' 个跳过。'));
  }
  return section;
}

// ---- 运行事件流（SSE + Last-Event-ID） -------------------------------------
//
// EventSource 断线重连时浏览器不会带 Last-Event-ID，续传点会丢；这里用
// fetch + ReadableStream 自己读帧：`id:` 记进 lastEventId，重连时放进
// Last-Event-ID 请求头。帧里的 event 名仍是事件类型，snapshot 帧带整条 RunView。

// 图页 / 详情页的兜底轮询：SSE 是快路径，但它一旦中断（渲染抛错、连接被
// 中间设备掐掉、重连退避期间），画面就会冻在最后一帧。视图打开且 run 非终态
// 时每秒拉一次权威投影，终态或关闭时停（#904）。
let RUN_VIEW_POLL = null;

function startRunViewPoll() {
  if (RUN_VIEW_POLL) return;
  RUN_VIEW_POLL = setTimeout(tickRunViewPoll, RUN_VIEW_POLL_MS);
}

/// 自己排下一次：暂停中的 run 用 2 秒间隔，运行中 1 秒（#909）。
function tickRunViewPoll() {
  RUN_VIEW_POLL = null;
  if (!RUN_GRAPH && !(RUN_DIALOG && RUN_DIALOG.active)) return;
  if (RUN_GRAPH) refreshRunGraph();
  else refreshRunDialog();
  if (!RUN_GRAPH && !(RUN_DIALOG && RUN_DIALOG.active)) return;
  const paused = (RUN_GRAPH && RUN_GRAPH.run && RUN_GRAPH.run.status === 'paused') ||
    (RUN_DIALOG && RUN_DIALOG.active && RUN_DIALOG.run && RUN_DIALOG.run.status === 'paused');
  RUN_VIEW_POLL = setTimeout(tickRunViewPoll, paused ? RUN_VIEW_POLL_PAUSED_MS : RUN_VIEW_POLL_MS);
}

function stopRunViewPoll() {
  if (!RUN_VIEW_POLL) return;
  clearTimeout(RUN_VIEW_POLL);
  RUN_VIEW_POLL = null;
}

function startRunStream(runId) {
  if (!runId) return;
  stopRunStream();
  const state = { id: runId, lastEventId: 0, controller: null, retry: 0, closed: false, timer: null, refresh: null };
  RUN_STREAM = state;
  FLOW_EVENTS_LIVE = true;
  openRunStream(state);
}

// 断开一条 run 事件流：清掉重连/刷新计时器、中止正在读的 fetch。
function abortRunStream(state) {
  if (!state) return;
  state.closed = true;
  if (state.timer) {
    clearTimeout(state.timer);
    state.timer = null;
  }
  if (state.refresh) {
    clearTimeout(state.refresh);
    state.refresh = null;
  }
  if (state.controller) {
    try { state.controller.abort(); } catch (_) {}
  }
}

function stopRunStream() {
  const state = RUN_STREAM;
  RUN_STREAM = null;
  FLOW_EVENTS_LIVE = false;
  if (!state) return;
  abortRunStream(state);
}

function openRunStream(state) {
  if (!state || state.closed) return;
  const controller = new AbortController();
  state.controller = controller;
  const headers = authHeaders({ Accept: 'text/event-stream' });
  if (state.lastEventId > 0) headers['Last-Event-ID'] = String(state.lastEventId);
  // 响应体是一条长连接，不能放进 boundedFetch 的 15 秒截止；关闭对话框时
  // 用 AbortController 主动断开，重连由 scheduleRunStream 负责。
  fetch('/api/v1/runs/' + encodeURIComponent(state.id) + '/events', {
    credentials: 'same-origin',
    headers: headers,
    signal: controller.signal,
    cache: 'no-store'
  }).then(function (response) {
    if (!state || state.closed) return null;
    if (response.status === 401) {
      showLogin();
      stopRunStream();
      return null;
    }
    if (!response.ok) throw new Error('事件流 HTTP ' + response.status);
    if (!response.body || typeof response.body.getReader !== 'function') {
      throw new Error('这个浏览器读不了 run 事件流');
    }
    state.retry = 0;
    return pumpRunStream(state, response.body.getReader());
  }).catch(function (error) {
    if (!state || state.closed) return;
    if (error && error.name === 'AbortError') return;
    scheduleRunStream(state);
  });
}

function pumpRunStream(state, reader) {
  const decoder = new TextDecoder();
  let buffer = '';
  function read() {
    return reader.read().then(function (chunk) {
      if (!state || state.closed) return undefined;
      if (chunk.done) {
        scheduleRunStream(state);
        return undefined;
      }
      buffer += decoder.decode(chunk.value, { stream: true });
      let at = buffer.indexOf('\n\n');
      while (at >= 0) {
        const frame = buffer.slice(0, at);
        buffer = buffer.slice(at + 2);
        // 一帧渲染抛错只影响那一帧：读循环继续，下一条事件还能救回来（#904）。
        try {
          handleRunFrame(state, frame);
        } catch (error) {
          if (RUN_GRAPH) {
            RUN_GRAPH.error = '这一帧没能渲染：' + (error && error.message ? error.message : error);
            renderRunGraph();
          }
        }
        at = buffer.indexOf('\n\n');
      }
      return read();
    });
  }
  return read();
}

function scheduleRunStream(state) {
  if (!state || state.closed) return;
  const delay = RUN_STREAM_BACKOFF[Math.min(state.retry, RUN_STREAM_BACKOFF.length - 1)];
  state.retry += 1;
  state.timer = setTimeout(function () {
    state.timer = null;
    openRunStream(state);
  }, delay);
}

/// 同一条 run 事件流只服务一个视图：运行详情弹框或只读运行图。
function activeRunView(runId) {
  if (RUN_DIALOG && RUN_DIALOG.active && RUN_DIALOG.id === runId) return RUN_DIALOG;
  if (RUN_GRAPH && RUN_GRAPH.id === runId) return RUN_GRAPH;
  return null;
}

function handleRunFrame(state, frame) {
  let event = 'message';
  let data = '';
  const lines = frame.split('\n');
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    if (line.indexOf('event:') === 0) event = line.slice(6).trim();
    else if (line.indexOf('data:') === 0) data += line.slice(5).replace(/^ /, '');
    else if (line.indexOf('id:') === 0) state.lastEventId = Number(line.slice(3).trim()) || state.lastEventId;
  }
  if (!data) return;
  let parsed;
  try {
    parsed = JSON.parse(data);
  } catch (_) {
    return;
  }
  if (event === 'snapshot') {
    const target = activeRunView(state.id);
    if (!target || !parsed || parsed.run_id !== state.id) return;
    if (target === RUN_DIALOG) {
      RUN_DIALOG.run = parsed;
      mergeRunIntoList(parsed);
      loadRunOrder(RUN_DIALOG);
      renderRunDetail(parsed);
    } else {
      RUN_GRAPH.run = parsed;
      mergeRunIntoList(parsed);
      renderRunGraph();
    }
    if (isTerminalStatus(parsed.status)) {
      stopRunStream();
      stopRunViewPoll();
      if (PAGE === 'flows') renderFlows();
    }
    return;
  }
  // 普通事件只推进续传点并触发一次权威投影刷新；客户端不重放状态机。
  if (RUN_STREAM !== state) return;
  if (state.refresh) return;
  state.refresh = setTimeout(function () {
    state.refresh = null;
    if (RUN_DIALOG && RUN_DIALOG.active && RUN_DIALOG.id === state.id) refreshRunDialog();
    else if (RUN_GRAPH && RUN_GRAPH.id === state.id) refreshRunGraph();
  }, 350);
}

// boot.js 在页签隐藏时调用它：SSE 是一条长连接，隐藏页签就断开。
function stopFlowPoll() {
  stopRunStream();
}
