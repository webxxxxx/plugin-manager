// 工作流编辑器（#608/#623）：状态、模型、能力目录与保存。
//
// 目录与校验来自服务端：GET /api/v1/flows/targets 给能力与两套 schema，
// POST /api/v1/flows/validate 给结构化 issue，GET/PUT /flows/{id}/definition
// 读写定义。编辑器自身只补服务端不查的那一层：inputSchema 的必填/类型/枚举、
// 目录里不认识的参数键，以及引用是否落在 needs 上。
//
// 画布语义按“标准工作流编辑器”收口：
//   - start 节点代表 flow 自身属性，end 节点代表回复；
//   - step 之间的实线是值引用，虚线是纯 needs；
//   - 节点与连线都可以选中，节点工具栏给出复制/展开/删除；
//   - flow 节点展开后在原地长出红色分组框，收起后回到原位置。
//
// 编辑器不认识任何具体能力：表单与端口全部由 schema 生成。

let FLOW_EDITOR = null;

const FE_NODE_W = 248;
const FE_STEP_X = 268;
const FE_COL_W = 300;
const FE_ROW_H = 154;
const FE_BODY_TOP = 96;
const FE_GROUP_PAD = 14;
// A server with hundreds of tools should not render the whole catalog at once;
// searching bypasses this cap so a match past the first page is still visible.
const FE_MCP_TOOL_PAGE = 50;
// 画布上的合成节点。`$` 不是合法 step id 的首字符，所以不会和真实 step 撞 id。
const FE_START_ID = '$start';
const FE_END_ID = '$end';

function feNodeText(id) {
  if (id === FE_START_ID) return 'start';
  if (id === FE_END_ID) return 'end';
  return id;
}

function flowEditorTemplate() {
  return { schema: 1, id: '', version: '0.1.0', desc: '', layout: { schema: 1, positions: {} }, flow: { steps: [] } };
}

// 一个文档的编辑器条目：`doc` 就是 FlowDoc 的 definition，所有读写走同一份
// 对象，避免 model 与编辑器各持一份克隆后分叉。
function feDocEntry(definition, revision, root) {
  const model = new FlowModel.FlowDoc(definition, revision);
  return {
    doc: model.definition,
    model: model,
    revision: revision || '',
    dirty: false,
    root: root
  };
}

function openFlowEditor(flowId) {
  if (typeof BUSY !== 'undefined' && BUSY) return;
  const shell = $('flowEditor');
  if (!shell) return;
  shell.classList.remove('hidden');
  document.documentElement.classList.add('fe-open');
  const rootKey = flowId || '$new';
  const state = {
    rootKey: rootKey,
    docs: {},
    positions: {},
    expanded: {},
    links: {},
    endPos: {},
    targets: [],
    targetIndex: {},
    mcp: {
      status: 'idle',
      servers: [],
      error: '',
      openServer: null,
      autoOpened: false,
      tools: {},
      toolLimits: {},
      serversPending: null
    },
    mcpIssues: [],
    query: '',
    kind: 'all',
    nodeOpen: true,
    group: null,
    selection: null,
    connect: null,
    mobileTab: 'canvas',
    issues: [],
    lint: [],
    checked: false,
    validation: { status: 'idle' },
    validationTimer: null,
    validationSeq: 0,
    touchedDoc: null,
    busy: true,
    dragTarget: null,
    keyHandler: null
  };
  FLOW_EDITOR = state;
  state.docs[rootKey] = feDocEntry(flowEditorTemplate(), '', true);
  state.selection = { kind: 'node', docKey: rootKey, id: FE_START_ID };
  feApplyMobileTab();
  state.keyHandler = function (event) {
    if (document.querySelector('.modal')) return;
    if (event.key === 'Escape') {
      if (state.connect) {
        state.connect = null;
        document.removeEventListener('pointermove', feConnMove);
        document.removeEventListener('pointerup', feConnUp);
        feClearDropMarks();
        flowEditorRender();
        return;
      }
      closeFlowEditor();
      return;
    }
    if (event.key !== 'Delete' && event.key !== 'Backspace') return;
    const active = document.activeElement;
    if (active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA' ||
      active.tagName === 'SELECT' || active.isContentEditable)) return;
    if (!state.selection) return;
    event.preventDefault();
    if (state.selection.kind === 'edge') {
      const edge = state.selection.edge;
      flowEditorDeleteEdge(state.selection.docKey, edge.kind, edge.from, edge.to);
      return;
    }
    if (state.selection.id === FE_START_ID || state.selection.id === FE_END_ID) return;
    flowEditorDeleteStep(state.selection.docKey, state.selection.id);
  };
  document.addEventListener('keydown', state.keyHandler);
  $('feError').hidden = true;
  $('feQuery').value = '';
  $('feConnectBar').hidden = true;
  const scroll = $('feScroll');
  if (scroll) {
    scroll.scrollLeft = 0;
    scroll.scrollTop = 0;
  }
  if (flowId) flowEditorLoad(flowId);
  else flowEditorBoot();
}

function closeFlowEditor(force) {
  const state = FLOW_EDITOR;
  const shell = $('flowEditor');
  if (!state) return;
  if (state.confirmClose) return;
  const dirty = Object.keys(state.docs).filter(function (key) { return state.docs[key].dirty; }).length;
  if (!force && dirty && typeof confirmAction === 'function') {
    state.confirmClose = true;
    confirmAction({
      title: '放弃未保存的改动？',
      message: '有 ' + dirty + ' 份流定义还没保存，关闭编辑器会丢掉这些改动。',
      confirmLabel: '放弃并关闭'
    }).then(function (ok) {
      if (FLOW_EDITOR !== state) return;
      state.confirmClose = false;
      if (ok) closeFlowEditor(true);
    });
    return;
  }
  document.removeEventListener('keydown', state.keyHandler);
  document.removeEventListener('pointermove', feConnMove);
  document.removeEventListener('pointerup', feConnUp);
  document.body.classList.remove('fe-node-moving');
  FLOW_EDITOR = null;
  document.documentElement.classList.remove('fe-open');
  if (shell) shell.classList.add('hidden');
}

function flowEditorLoad(flowId) {
  const owner = FLOW_EDITOR;
  flowEditorFetch(flowId).then(function (record) {
    if (FLOW_EDITOR !== owner || owner.rootKey !== flowId) return;
    owner.docs[flowId] = feDocEntry(record.definition, record.revision || '', true);
    flowEditorBoot();
  }).catch(function (error) {
    if (FLOW_EDITOR !== owner) return;
    owner.busy = false;
    flowEditorFail('读取流定义失败：' + error.message);
    flowEditorRender();
  });
}

function flowEditorFetch(flowId) {
  return api('/api/v1/flows/' + encodeURIComponent(flowId) + '/definition');
}

function flowEditorBoot() {
  const state = FLOW_EDITOR;
  if (!state) return;
  state.busy = true;
  flowEditorRender();
  api('/api/v1/flows/targets').then(function (body) {
    if (FLOW_EDITOR !== state) return;
    state.targets = Array.isArray(body.targets) ? body.targets : [];
    const index = {};
    state.targets.forEach(function (row) {
      index[row.service + '.' + row.capability] = row;
    });
    state.targetIndex = index;
    state.busy = false;
    flowEditorTouched();
    // MCP 工具目录是第二套 schema 源（#616）：能力目录只有 `mcp.call`
    // 一行，server 与工具必须从宿主只读路由另取。没有 MCP 步骤时它只
    // 影响 MCP 标签页，不会拦住普通保存。
    flowEditorMcpLoadServers();
  }).catch(function (error) {
    if (FLOW_EDITOR !== state) return;
    state.busy = false;
    flowEditorFail('能力目录加载失败：' + error.message);
    flowEditorRender();
  });
}

// 任何改动都让上一次校验失效：状态栏不能还写着“校验通过”。服务端校验是
// 权威；本地 lint 只做即时提示，350ms 后再问一次 /flows/validate。
function flowEditorTouched() {
  const state = FLOW_EDITOR;
  if (!state) return;
  const docKey = state.touchedDoc || state.rootKey;
  state.issues = state.issues.filter(function (issue) { return issue.docKey !== docKey; });
  state.checked = false;
  state.validation = { status: 'pending' };
  state.lint = flowEditorLintAll();
  state.mcpIssues = flowEditorMcpIssues();
  flowEditorRender();
  flowEditorScheduleValidate(docKey);
}

function flowEditorScheduleValidate(docKey) {
  const state = FLOW_EDITOR;
  if (!state || !state.docs[docKey]) return;
  if (state.validationTimer) clearTimeout(state.validationTimer);
  const seq = state.validationSeq + 1;
  state.validationSeq = seq;
  state.validation = { status: 'pending' };
  state.validationTimer = setTimeout(function () {
    if (FLOW_EDITOR !== state) return;
    state.validationTimer = null;
    const entry = state.docs[docKey];
    if (!entry) return;
    state.validation = { status: 'checking' };
    flowEditorRender();
    api('/api/v1/flows/validate', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(entry.doc)
    }).then(function (result) {
      if (FLOW_EDITOR !== state || state.validationSeq !== seq) return;
      const issues = (result.issues || []).map(function (issue) {
        const copy = Object.assign({}, issue);
        copy.docKey = docKey;
        return copy;
      });
      state.issues = state.issues
        .filter(function (issue) { return issue.docKey !== docKey; })
        .concat(issues);
      state.checked = issues.length === 0;
      state.validation = { status: issues.length ? 'invalid' : 'ok' };
      flowEditorRender();
    }).catch(function (error) {
      if (FLOW_EDITOR !== state || state.validationSeq !== seq) return;
      state.checked = false;
      state.validation = { status: 'error', detail: error.message };
      flowEditorRender();
    });
  }, 350);
}

function flowEditorFieldIssues(docKey, step, field) {
  const state = FLOW_EDITOR;
  if (!state || !step) return [];
  const steps = flowEditorSteps(docKey);
  const index = steps.findIndex(function (item) { return item.id === step.id; });
  if (index < 0) return [];
  const prefix = '/flow/steps/' + index + '/' + field;
  return (state.issues || []).concat(state.mcpIssues || []).filter(function (issue) {
    return issue.docKey === docKey && issue.path &&
      (issue.path === prefix || issue.path.indexOf(prefix + '/') === 0);
  });
}

function feFieldWithIssues(label, control, required, docKey, step, field) {
  const row = feFieldRow(label, control, required);
  const ctl = row.querySelector('.ctl');
  flowEditorFieldIssues(docKey, step, field).forEach(function (issue) {
    const note = feEl('p', 'fe-field-error', feIssueChinese(issue));
    note.title = (issue.code ? issue.code + ' · ' : '') + (issue.path || '');
    ctl.appendChild(note);
  });
  return row;
}

function flowEditorFlowFieldIssues(docKey, field) {
  const state = FLOW_EDITOR;
  if (!state) return [];
  const prefix = '/flow/capability/' + field;
  return (state.issues || []).filter(function (issue) {
    return issue.docKey === docKey && issue.path &&
      (issue.path === prefix || issue.path.indexOf(prefix + '/') === 0);
  });
}

function feFlowFieldWithIssues(label, control, docKey, field) {
  const row = feFieldRow(label, control);
  const ctl = row.querySelector('.ctl');
  flowEditorFlowFieldIssues(docKey, field).forEach(function (issue) {
    const note = feEl('p', 'fe-field-error', feIssueChinese(issue));
    note.title = (issue.code ? issue.code + ' · ' : '') + (issue.path || '');
    ctl.appendChild(note);
  });
  return row;
}

function flowEditorFail(message) {
  const box = $('feError');
  if (!box) return;
  box.textContent = message;
  box.hidden = false;
}

function flowEditorEntry(docKey) {
  return FLOW_EDITOR && FLOW_EDITOR.docs[docKey];
}

function flowEditorDoc(docKey) {
  const entry = flowEditorEntry(docKey === undefined ? (FLOW_EDITOR && FLOW_EDITOR.rootKey) : docKey);
  return entry ? entry.doc : null;
}

function flowEditorSteps(docKey) {
  const key = docKey === undefined ? (FLOW_EDITOR && FLOW_EDITOR.rootKey) : docKey;
  const doc = flowEditorDoc(key);
  return (doc && doc.flow && Array.isArray(doc.flow.steps)) ? doc.flow.steps : [];
}

function flowEditorStep(docKey, id) {
  const steps = flowEditorSteps(docKey);
  for (let i = 0; i < steps.length; i += 1) if (steps[i].id === id) return steps[i];
  return null;
}

function flowEditorMarkDirty(docKey) {
  const entry = flowEditorEntry(docKey);
  if (entry) entry.dirty = true;
  if (FLOW_EDITOR) FLOW_EDITOR.touchedDoc = docKey;
}

function flowEditorRow(target) {
  const state = FLOW_EDITOR;
  if (!state || typeof target !== 'string') return null;
  if (state.targetIndex[target]) return state.targetIndex[target];
  const dot = target.indexOf('.');
  if (dot < 0) return null;
  const service = target.slice(0, dot);
  const capability = target.slice(dot + 1);
  for (let i = 0; i < state.targets.length; i += 1) {
    if (state.targets[i].service === service && state.targets[i].capability === capability) return state.targets[i];
  }
  return null;
}

function flowEditorKindOf(row) {
  if (!row) return 'unknown';
  // 宿主 core 包的 id 是 `mcp`（#615），不是 `mcp-xxx`；旧前缀也一并认，
  // 免得目录里的 MCP 行落到 builtin 分类。
  if (String(row.service) === 'mcp' || String(row.service).indexOf('mcp-') === 0) return 'mcp';
  if (row.kind === 'flow') return 'flow';
  if (row.kind === 'plugin') return 'plugin';
  return 'builtin';
}

function flowEditorKindLabel(kind) {
  if (kind === 'builtin') return '内置';
  if (kind === 'plugin') return '插件';
  if (kind === 'flow') return '流';
  if (kind === 'mcp') return 'MCP';
  if (kind === 'value') return '值节点';
  return kind;
}

// 输入槽：有 inputSchema 才有具名槽；没有就只有一个整块 input。
function flowEditorInputs(step) {
  const row = flowEditorRow(step.target);
  const schema = row && row.inputSchema;
  const props = schema && schema.properties;
  const required = (schema && schema.required) || [];
  if (!props || !Object.keys(props).length) return [{ key: 'input', whole: true, schema: null, required: false }];
  return Object.keys(props).map(function (key) {
    return { key: key, whole: false, schema: props[key], required: required.indexOf(key) >= 0 };
  });
}

// 输出端口：有 output 映射就按映射字段；否则按 capability.outputSchema。
function flowEditorOutputs(step) {
  return FlowModel.outputPorts(step, flowEditorRow(step.target));
}

function flowEditorSlot(step, key, whole) {
  const input = step.input || {};
  if (whole) {
    if (input && typeof input === 'object' && typeof input.$from === 'string') return { kind: 'ref', path: input.$from, value: input };
    return { kind: 'literal', value: input };
  }
  if (!Object.prototype.hasOwnProperty.call(input, key)) return { kind: 'empty' };
  const value = input[key];
  if (value && typeof value === 'object' && typeof value.$from === 'string') return { kind: 'ref', path: value.$from, value: value };
  return { kind: 'literal', value: value };
}

function flowEditorExtraKeys(step) {
  const row = flowEditorRow(step.target);
  const schema = row && row.inputSchema;
  const props = (schema && schema.properties) || {};
  if (!schema || !Object.keys(props).length) return [];
  return Object.keys(step.input || {}).filter(function (key) {
    return key.charAt(0) !== '$' && !Object.prototype.hasOwnProperty.call(props, key);
  });
}

function flowEditorRefs(step) {
  return FlowModel.stepRefs(step);
}

function flowEditorRefStep(path) {
  const match = /^\/steps\/([^/]+)\//.exec(String(path || ''));
  return match ? match[1] : null;
}

function flowEditorAncestors(docKey, id) {
  const seen = {};
  const pending = [id];
  while (pending.length) {
    const step = flowEditorStep(docKey, pending.pop());
    if (!step) continue;
    (step.needs || []).forEach(function (need) {
      if (!seen[need] && need !== id) {
        seen[need] = true;
        pending.push(need);
      }
    });
  }
  return seen;
}

function fePosKey(docKey, id) {
  return docKey + '\u0000' + id;
}

function fePos(docKey, id) {
  const entry = FLOW_EDITOR && FLOW_EDITOR.docs[docKey];
  const layout = entry && entry.doc && entry.doc.layout;
  const stored = layout && layout.positions && layout.positions[id];
  return stored || (FLOW_EDITOR && FLOW_EDITOR.positions[fePosKey(docKey, id)]) || null;
}

function feSetPos(docKey, id, x, y) {
  if (!FLOW_EDITOR) return;
  const point = { x: Math.round(x), y: Math.round(y) };
  FLOW_EDITOR.positions[fePosKey(docKey, id)] = point;
  const entry = FLOW_EDITOR.docs[docKey];
  if (entry && entry.doc) {
    const layout = FlowModel.layoutOf(entry.doc);
    layout.positions[id] = point;
    entry.doc.layout = layout;
  }
}

function feMove(docKey, id, x, y) {
  const entry = FLOW_EDITOR && FLOW_EDITOR.docs[docKey];
  if (entry && entry.model) {
    entry.model.move(id, x, y);
    FLOW_EDITOR.positions[fePosKey(docKey, id)] = { x: Math.round(x), y: Math.round(y) };
  } else {
    feSetPos(docKey, id, x, y);
  }
  flowEditorMarkDirty(docKey);
}

function feStartPos() {
  return { x: 16, y: FE_BODY_TOP };
}

function feEndPos(docKey) {
  const state = FLOW_EDITOR;
  const entry = state && state.docs[docKey];
  const layout = entry && entry.doc && entry.doc.layout;
  const stored = (layout && layout.end) || (state && state.endPos[docKey]);
  return stored || { x: FE_STEP_X + 3 * FE_COL_W, y: FE_BODY_TOP };
}

function feSetEndPos(docKey, x) {
  if (!FLOW_EDITOR) return;
  const point = { x: Math.max(FE_STEP_X, x), y: FE_BODY_TOP };
  FLOW_EDITOR.endPos[docKey] = point;
  const entry = FLOW_EDITOR.docs[docKey];
  if (entry && entry.doc) {
    const layout = FlowModel.layoutOf(entry.doc);
    layout.end = point;
    entry.doc.layout = layout;
  }
}

function feEnsureLayout(docKey) {
  const steps = flowEditorSteps(docKey);
  const defaults = FlowModel.defaultPositions(steps);
  steps.forEach(function (step) {
    if (fePos(docKey, step.id)) return;
    const point = defaults[step.id] || { x: FE_STEP_X, y: FE_BODY_TOP };
    feSetPos(docKey, step.id, point.x, point.y);
  });
}

// 每个 step 的入边/出边（只算 step 之间的 refs / needs），给起点/终点推断与
// 连接校验共用。
function feStepDegree(docKey) {
  const steps = flowEditorSteps(docKey);
  const byId = {};
  steps.forEach(function (step) { byId[step.id] = step; });
  const incoming = {};
  const outgoing = {};
  steps.forEach(function (step) {
    (step.needs || []).forEach(function (need) {
      if (!byId[need]) return;
      incoming[step.id] = true;
      outgoing[need] = true;
    });
    flowEditorRefs(step).forEach(function (ref) {
      const fromId = flowEditorRefStep(ref.path);
      if (!fromId || !byId[fromId]) return;
      incoming[step.id] = true;
      outgoing[fromId] = true;
    });
  });
  return { incoming: incoming, outgoing: outgoing };
}

// start / end 是编辑器里的合成节点，flow 文档没有对应字段。它们的连线只在
// 浏览器里维护：从已有文档第一次打开时按根/叶推断；之后新增的节点不会自动
// 连上，必须手动连。这样保存/校验通过的文档在重新打开后仍能按根/叶还原。
function feEnsureLinks(docKey) {
  const state = FLOW_EDITOR;
  if (!state) return { start: {}, end: {} };
  if (!state.links[docKey]) {
    const degree = feStepDegree(docKey);
    const links = { start: {}, end: {} };
    flowEditorSteps(docKey).forEach(function (step) {
      if (!degree.incoming[step.id]) links.start[step.id] = true;
      if (!degree.outgoing[step.id]) links.end[step.id] = true;
    });
    state.links[docKey] = links;
  }
  return state.links[docKey];
}

function flowEditorStartLink(docKey, stepId) {
  const step = flowEditorStep(docKey, stepId);
  if (!step) return '步骤不存在';
  const links = feEnsureLinks(docKey);
  if (links.start[stepId]) return 'start 已经连到 ' + stepId;
  if (feStepDegree(docKey).incoming[stepId]) {
    return stepId + ' 已经有上游 step；先断开上游再连 start';
  }
  links.start[stepId] = true;
  flowEditorTouched();
  return '已把 start 连到 ' + stepId;
}

function flowEditorEndLink(docKey, stepId) {
  const step = flowEditorStep(docKey, stepId);
  if (!step) return '步骤不存在';
  const links = feEnsureLinks(docKey);
  if (links.end[stepId]) return stepId + ' 已经连到 end';
  if (feStepDegree(docKey).outgoing[stepId]) {
    return stepId + ' 已经有下游 step；先断开下游再连 end';
  }
  links.end[stepId] = true;
  flowEditorTouched();
  return '已把 ' + stepId + ' 连到 end';
}

function feSelectNode(docKey, id) {
  if (FLOW_EDITOR) FLOW_EDITOR.selection = { kind: 'node', docKey: docKey, id: id };
}

function feSelectEdge(docKey, edge) {
  if (FLOW_EDITOR) FLOW_EDITOR.selection = { kind: 'edge', docKey: docKey, edge: edge };
}

function feClearSelection() {
  if (FLOW_EDITOR) FLOW_EDITOR.selection = null;
}

function feSameSelection(left, right) {
  if (!left || !right || left.kind !== right.kind || left.docKey !== right.docKey) return false;
  if (left.kind === 'node') return left.id === right.id;
  return left.edge.kind === right.edge.kind && left.edge.from === right.edge.from && left.edge.to === right.edge.to;
}

function feCurrentDocKey() {
  const state = FLOW_EDITOR;
  if (!state) return null;
  const sel = state.selection;
  if (sel && state.docs[sel.docKey]) return sel.docKey;
  return state.rootKey;
}

function feIsNarrow() {
  return typeof window !== 'undefined' && !!window.matchMedia &&
    window.matchMedia('(max-width:1100px)').matches;
}

function feApplyMobileTab() {
  const state = FLOW_EDITOR;
  const shell = $('flowEditor');
  if (!state || !shell) return;
  const tab = state.mobileTab === 'catalog' || state.mobileTab === 'inspector' ? state.mobileTab : 'canvas';
  shell.setAttribute('data-mobile-tab', tab);
  const tabs = shell.querySelectorAll('.fe-mobile-tabs button');
  Array.prototype.forEach.call(tabs, function (button) {
    const on = button.getAttribute('data-tab') === tab;
    button.classList.toggle('on', on);
    button.setAttribute('aria-selected', on ? 'true' : 'false');
  });
}

function flowEditorMobileTab(tab) {
  const state = FLOW_EDITOR;
  if (!state) return;
  if (tab !== 'catalog' && tab !== 'canvas' && tab !== 'inspector') return;
  if (state.mobileTab === tab) return;
  state.mobileTab = tab;
  feApplyMobileTab();
  if (tab === 'canvas') {
    // 画布隐藏时量不到节点尺寸；切回来必须重建一次，否则连线和滚动区是空的。
    flowEditorRender();
    return;
  }
  if (tab === 'catalog') flowEditorRenderCatalog();
  else flowEditorRenderInspector();
}

function feShowInspectorIfNarrow() {
  const state = FLOW_EDITOR;
  if (!state || !feIsNarrow()) return;
  state.mobileTab = 'inspector';
  feApplyMobileTab();
  flowEditorRenderInspector();
}

function feNextId(docKey) {
  let index = 1;
  while (flowEditorStep(docKey, 's' + index)) index += 1;
  return 's' + index;
}

function feCopyId(base, index) {
  const suffix = 'copy' + index;
  const head = base.length + suffix.length > 64 ? base.slice(0, 64 - suffix.length) : base;
  return head + suffix;
}

function flowEditorAdd(docKey, target, point, input, label) {
  const state = FLOW_EDITOR;
  if (!state) return;
  // 先固定这份文档的起止连接，避免第一次渲染把刚加的节点按根/叶自动连上。
  feEnsureLinks(docKey);
  const row = flowEditorRow(target);
  if (!row) {
    toast('目录里找不到能力 ' + target, 'err');
    return;
  }
  const step = {
    id: feNextId(docKey),
    target: target,
    input: JSON.parse(JSON.stringify(input || {}))
  };
  if (row.stream) step.stream = { mode: 'collect' };
  flowEditorEntry(docKey).model.addStep(step);
  const fromPoint = point && typeof point.x === 'number' && typeof point.y === 'number';
  if (fromPoint) feSetPos(docKey, step.id, Math.max(8, point.x - FE_NODE_W / 2), Math.max(8, point.y - 46));
  flowEditorMarkDirty(docKey);
  feSelectNode(docKey, step.id);
  flowEditorTouched();
  const doc = flowEditorDoc(docKey);
  toast('已加入 ' + (label || target) + (docKey === state.rootKey ? '' : '（子流 ' + ((doc && doc.id) || docKey) + '）'), 'ok');
  if (feIsNarrow() && state.mobileTab !== 'canvas') flowEditorMobileTab('canvas');
}

function flowEditorAddValue() {
  const docKey = feCurrentDocKey();
  if (!docKey) return;
  const entry = flowEditorEntry(docKey);
  if (!entry || !entry.model) return;
  feEnsureLinks(docKey);
  const step = { id: feNextId(docKey), output: { value: { $from: '/input' } } };
  entry.model.addStep(step);
  flowEditorMarkDirty(docKey);
  feSelectNode(docKey, step.id);
  flowEditorTouched();
  toast('已加入值节点 ' + step.id + '：在检查器里写 output，不需要 target', 'ok');
  if (feIsNarrow() && FLOW_EDITOR.mobileTab !== 'canvas') flowEditorMobileTab('canvas');
}

function flowEditorAddMcpClient() {
  const state = FLOW_EDITOR;
  if (!state) return;
  if (!flowEditorRow('mcp.call')) {
    toast('MCP 能力还没有注册：先安装并启动系统组件 mcp', 'err');
    return;
  }
  // 空 input：server 与工具由这个节点自己的检查器选，和其他 MCP 节点互不影响。
  flowEditorAdd(feCurrentDocKey(), 'mcp.call', null, {}, 'MCP 客户端');
}

/// 左侧「节点」分类只放新建动作，不是 `flow.targets` 里的能力行。
function flowEditorNodeEntries() {
  return [
    {
      key: 'value',
      label: '值节点',
      desc: '只求值 output，不派发调用',
      add: flowEditorAddValue
    },
    {
      key: 'mcp',
      label: 'MCP 客户端',
      desc: '选 server 和工具，按工具 schema 填参数',
      add: flowEditorAddMcpClient
    }
  ];
}

function flowEditorNodeMatches(query) {
  const entries = flowEditorNodeEntries();
  if (!query) return entries;
  return entries.filter(function (entry) {
    return (entry.label + ' ' + entry.desc).toLowerCase().indexOf(query) >= 0;
  });
}

// ---- MCP 工具目录（#616） ------------------------------------------------
//
// `flow.targets` 只有 `mcp.call` / `mcp.tools` 两个契约行；server 与具体工具
// 是动态目录，由宿主只读路由提供：GET /api/v1/mcp/servers 与
// POST /api/v1/mcp/tools。编辑器不为任何具体工具写特判，表单只按所选工具的
// inputSchema 生成。加载期与 flow.validate 不联网（ADR-0050），所以保存前
// 还要用同一对路由做一次 preflight，坏路径不能落盘。

function flowEditorMcp() {
  return FLOW_EDITOR ? FLOW_EDITOR.mcp : null;
}

function flowEditorIsMcpStep(step) {
  // 编辑器只创建 mcp.call 节点；mcp.tools 是目录能力，不在这里当工具节点。
  return !!step && step.target === 'mcp.call';
}

function flowEditorMcpErrorText(error) {
  const message = (error && error.message) || '未知错误';
  if (error && error.timeout) return '读取 MCP 目录超时：' + message;
  if (error && error.status === 404) {
    // /mcp/servers 的 404 有两种：组件没装，或装了但还没配置。宿主文本
    // 已经区分；这里不要一律写成“未安装”。
    return (/未安装/.test(message) ? 'MCP 系统组件未安装：' : 'MCP 配置不可用：') + message;
  }
  if (error && error.status === 409) {
    return (/未运行/.test(message) ? 'MCP 系统组件未运行：' : 'MCP 配置不可用：') + message;
  }
  if (error && (error.status === 401 || error.status === 403)) return 'MCP 鉴权失败：' + message;
  if (/超时|timeout/i.test(message)) return 'MCP 工具调用超时：' + message;
  if (/鉴权|unauthorized|forbidden|(^|[^0-9])(401|403)([^0-9]|$)/i.test(message)) return 'MCP 鉴权失败：' + message;
  if (/回环|loopback/i.test(message)) return 'MCP 回环拒绝：' + message;
  return '读取 MCP 目录失败：' + message;
}

function flowEditorMcpServer(name) {
  const mcp = flowEditorMcp();
  if (!mcp || typeof name !== 'string') return null;
  for (let i = 0; i < mcp.servers.length; i += 1) {
    if (mcp.servers[i].name === name) return mcp.servers[i];
  }
  return null;
}

function flowEditorMcpTransport(server) {
  const transport = server && server.transport;
  if (transport === undefined || transport === null || transport === '') return '';
  if (typeof transport === 'string') return transport;
  try {
    return JSON.stringify(transport);
  } catch (error) {
    return String(transport);
  }
}

/// 读取 server 列表。`force` 会清掉工具缓存：设置页改过配置后，旧的工具
/// 清单不能再被当成当前值。
function flowEditorMcpLoadServers(force) {
  const state = FLOW_EDITOR;
  if (!state || !state.mcp) return Promise.resolve([]);
  const mcp = state.mcp;
  if (!force && mcp.serversPending) return mcp.serversPending;
  if (!force && mcp.status === 'ready') return Promise.resolve(mcp.servers);
  const seq = (mcp.serversSeq || 0) + 1;
  mcp.serversSeq = seq;
  if (force) mcp.serversPending = null;
  mcp.status = 'loading';
  mcp.error = '';
  const request = api('/api/v1/mcp/servers', { timeout: 20000 }).then(function (body) {
    if (FLOW_EDITOR !== state || mcp.serversSeq !== seq) return [];
    const servers = (Array.isArray(body.servers) ? body.servers : []).filter(function (server) {
      return server && typeof server.name === 'string' && server.name;
    });
    mcp.servers = servers;
    mcp.status = 'ready';
    mcp.error = '';
    if (force) {
      mcp.tools = {};
      mcp.toolLimits = {};
      mcp.openServer = null;
    }
    if (mcp.openServer && !flowEditorMcpServer(mcp.openServer)) mcp.openServer = null;
    flowEditorMcpRefreshIssues();
    return servers;
  }).catch(function (error) {
    if (FLOW_EDITOR !== state || mcp.serversSeq !== seq) return [];
    mcp.status = 'error';
    mcp.error = flowEditorMcpErrorText(error);
    flowEditorMcpRefreshIssues();
    return [];
  });
  mcp.serversPending = request;
  request.then(function () {
    if (mcp.serversPending === request) mcp.serversPending = null;
  });
  return request;
}

function flowEditorMcpToolState(server) {
  const mcp = flowEditorMcp();
  return mcp && mcp.tools ? mcp.tools[server] : null;
}

function flowEditorMcpTool(server, tool) {
  const state = flowEditorMcpToolState(server);
  if (!state || state.status !== 'ready') return null;
  for (let i = 0; i < state.tools.length; i += 1) {
    if (state.tools[i].name === tool) return state.tools[i];
  }
  return null;
}

/// 读取一个 server 的工具清单。`refreshHost` 透传给宿主（true 让包重新拉取）；
/// `forceLocal` 只控制编辑器是否复用本地缓存。
function flowEditorMcpLoadTools(server, refreshHost, forceLocal) {
  const state = FLOW_EDITOR;
  if (!state || !state.mcp || !server || !flowEditorMcpServer(server)) return Promise.resolve(null);
  const mcp = state.mcp;
  const current = mcp.tools[server];
  if (!forceLocal && current && current.status === 'ready') return Promise.resolve(current);
  if (current && current.pending) return current.pending;
  const seq = ((current && current.seq) || 0) + 1;
  const entry = {
    status: 'loading',
    tools: current && current.tools ? current.tools : [],
    error: '',
    seq: seq,
    pending: null
  };
  mcp.tools[server] = entry;
  const body = refreshHost ? { server: server, refresh: true } : { server: server };
  const request = api('/api/v1/mcp/tools', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
    timeout: 20000
  }).then(function (result) {
    if (FLOW_EDITOR !== state || mcp.tools[server] !== entry || entry.seq !== seq) return entry;
    entry.tools = (Array.isArray(result.tools) ? result.tools : []).filter(function (tool) {
      return tool && typeof tool.name === 'string' && tool.name;
    });
    entry.status = 'ready';
    entry.error = '';
    flowEditorMcpRefreshIssues();
    return entry;
  }).catch(function (error) {
    if (FLOW_EDITOR !== state || mcp.tools[server] !== entry || entry.seq !== seq) return entry;
    entry.status = 'error';
    entry.error = flowEditorMcpErrorText(error);
    flowEditorMcpRefreshIssues();
    return entry;
  }).then(function (value) {
    entry.pending = null;
    return value;
  });
  entry.pending = request;
  return request;
}

function flowEditorMcpUsedServers() {
  const state = FLOW_EDITOR;
  const seen = {};
  if (!state) return [];
  Object.keys(state.docs).forEach(function (docKey) {
    flowEditorSteps(docKey).forEach(function (step) {
      if (!flowEditorIsMcpStep(step)) return;
      const input = step.input && typeof step.input === 'object' ? step.input : {};
      if (typeof input.server === 'string' && input.server.trim()) seen[input.server.trim()] = true;
    });
  });
  return Object.keys(seen);
}

function flowEditorHasMcpSteps() {
  const state = FLOW_EDITOR;
  if (!state) return false;
  return Object.keys(state.docs).some(function (docKey) {
    return flowEditorSteps(docKey).some(flowEditorIsMcpStep);
  });
}

/// 工具 schema 是否足以生成字段表单。没有 schema、schema 不是对象或没有
/// properties 时都退回原始 JSON 文本域，并在检查器里说明原因。
function flowEditorMcpToolSchema(tool) {
  const schema = tool && tool.inputSchema;
  if (!schema || typeof schema !== 'object' || Array.isArray(schema)) return null;
  const props = schema.properties;
  if (!props || typeof props !== 'object' || Array.isArray(props) || !Object.keys(props).length) return null;
  return schema;
}

function flowEditorMcpIssue(list, docKey, step, path, code, detail) {
  list.push({ docKey: docKey, step: step.id, path: path, code: code, detail: detail });
}

/// 目录/工具/schema 的即时反馈。它是本地问题，不混进服务端 issue；保存前
/// 的 preflight 会先刷新目录，再调用同一个函数做最终拦截。
function flowEditorMcpIssues() {
  const state = FLOW_EDITOR;
  const out = [];
  if (!state) return out;
  const mcp = state.mcp;
  Object.keys(state.docs).forEach(function (docKey) {
    flowEditorSteps(docKey).forEach(function (step, index) {
      if (!flowEditorIsMcpStep(step)) return;
      const base = '/flow/steps/' + index + '/input';
      const input = step.input && typeof step.input === 'object' ? step.input : {};
      if (!mcp || mcp.status === 'idle' || mcp.status === 'loading') return;
      if (mcp.status === 'error') {
        flowEditorMcpIssue(out, docKey, step, base, 'mcp.component', mcp.error);
        return;
      }
      const server = typeof input.server === 'string' ? input.server.trim() : '';
      if (!server) {
        flowEditorMcpIssue(out, docKey, step, base + '/server', 'mcp.server_missing', '还没有选择 MCP server。');
        return;
      }
      if (!flowEditorMcpServer(server)) {
        flowEditorMcpIssue(out, docKey, step, base + '/server', 'mcp.server_unknown', 'server "' + server + '" 不在当前 MCP 配置里；在 MCP 设置里添加或改名。');
        return;
      }
      const tools = flowEditorMcpToolState(server);
      if (!tools || tools.status === 'loading') return;
      if (tools.status === 'error') {
        flowEditorMcpIssue(out, docKey, step, base + '/server', 'mcp.tools_failed', tools.error);
        return;
      }
      const tool = typeof input.tool === 'string' ? input.tool.trim() : '';
      if (!tool) {
        flowEditorMcpIssue(out, docKey, step, base + '/tool', 'mcp.tool_missing', '还没有选择工具。');
        return;
      }
      const row = flowEditorMcpTool(server, tool);
      if (!row) {
        flowEditorMcpIssue(out, docKey, step, base + '/tool', 'mcp.tool_unknown', '工具 "' + tool + '" 不在 server "' + server + '" 的当前工具清单里。');
        return;
      }
      const schema = flowEditorMcpToolSchema(row);
      const wholeRef = input.arguments && typeof input.arguments === 'object' &&
        typeof input.arguments.$from === 'string';
      if (!wholeRef && (!input.arguments || typeof input.arguments !== 'object' ||
        Array.isArray(input.arguments))) {
        flowEditorMcpIssue(
          out,
          docKey,
          step,
          base + '/arguments',
          'mcp.arguments_missing',
          'arguments 必须是对象（可以是工具 schema 生成的字段，或一个上游引用）。'
        );
        return;
      }
      if (!schema || wholeRef) return;
      const args = input.arguments;
      (Array.isArray(schema.required) ? schema.required : []).forEach(function (key) {
        if (args[key] !== undefined) return;
        flowEditorMcpIssue(
          out,
          docKey,
          step,
          base + '/arguments/' + key,
          'mcp.required',
          '工具 "' + tool + '" 的必填参数 ' + key + ' 没有填。'
        );
      });
    });
  });
  return out;
}

function flowEditorMcpRefreshIssues() {
  const state = FLOW_EDITOR;
  if (!state) return;
  state.mcpIssues = flowEditorMcpIssues();
  flowEditorRender();
}

/// 保存/手动校验前的最终检查：先刷新 server 列表（可能已在设置页改动），
/// 再让每个用到的 server 重新取工具清单，最后按最新目录判断。
function flowEditorMcpPreflight(forceRefresh) {
  const state = FLOW_EDITOR;
  if (!state || !flowEditorHasMcpSteps()) return Promise.resolve([]);
  return flowEditorMcpLoadServers(true).then(function () {
    if (FLOW_EDITOR !== state || !state.mcp || state.mcp.status !== 'ready') {
      return flowEditorMcpIssues();
    }
    const calls = flowEditorMcpUsedServers()
      .filter(function (name) { return !!flowEditorMcpServer(name); })
      .map(function (name) { return flowEditorMcpLoadTools(name, forceRefresh !== false, true); });
    return Promise.all(calls).then(function () {
      return FLOW_EDITOR === state ? flowEditorMcpIssues() : [];
    });
  });
}

function flowEditorMcpAddTool(server, tool) {
  const state = FLOW_EDITOR;
  if (!state) return;
  const serverName = typeof server === 'string' ? server : (server && server.name);
  const toolName = typeof tool === 'string' ? tool : (tool && tool.name);
  if (!serverName || !toolName) return;
  if (!flowEditorRow('mcp.call')) {
    toast('MCP 能力还没有注册：先安装并启动系统组件 mcp', 'err');
    return;
  }
  flowEditorAdd(feCurrentDocKey(), 'mcp.call', null, {
    server: serverName,
    tool: toolName,
    arguments: {}
  });
}

function flowEditorMcpSettingsButton() {
  const settings = feEl('button', 'ghost small', '配置 server');
  settings.type = 'button';
  settings.onclick = flowEditorOpenMcpSettings;
  return settings;
}

function flowEditorOpenMcpSettings() {
  if (typeof openSettings === 'function') {
    openSettings('系统组件', function () {
      // 设置页是 server 的唯一编辑入口；关闭后重新取目录，避免编辑器继续
      // 拿旧的工具清单做校验。没有改动时多取一次也无副作用。
      if (FLOW_EDITOR) flowEditorMcpLoadServers(true);
    });
    return;
  }
  toast('在设置里维护 MCP server', 'info');
}

function flowEditorCopyStep(docKey, id) {
  const steps = flowEditorSteps(docKey);
  const source = flowEditorStep(docKey, id);
  if (!source || id === FE_START_ID || id === FE_END_ID) return;
  feEnsureLinks(docKey);
  let index = 1;
  let copyId = feCopyId(source.id, index);
  while (flowEditorStep(docKey, copyId)) {
    index += 1;
    copyId = feCopyId(source.id, index);
  }
  const copy = JSON.parse(JSON.stringify(source));
  copy.id = copyId;
  steps.splice(steps.indexOf(source) + 1, 0, copy);
  const at = fePos(docKey, id) || { x: FE_STEP_X, y: FE_BODY_TOP };
  feSetPos(docKey, copyId, at.x, at.y + index * 20);
  flowEditorMarkDirty(docKey);
  feSelectNode(docKey, copyId);
  flowEditorTouched();
  toast('已复制节点 ' + id + ' → ' + copyId, 'ok');
}

function flowEditorDeleteStep(docKey, id) {
  const state = FLOW_EDITOR;
  if (!state || id === FE_START_ID || id === FE_END_ID) return;
  const step = flowEditorStep(docKey, id);
  if (!step) return;
  const entry = flowEditorEntry(docKey);
  if (!entry || !entry.model) return;
  // 删除、清 needs/input/output/when/loop/repeat 引用、清 layout 与
  // on_complete/on_error 都走 FlowDoc；编辑器不再维护第二份删除逻辑。
  entry.model.removeStep(id);
  delete state.expanded[feExpansionKey(docKey, id)];
  delete state.positions[fePosKey(docKey, id)];
  const links = feEnsureLinks(docKey);
  delete links.start[id];
  delete links.end[id];
  if (state.selection && state.selection.kind === 'node' && state.selection.id === id) feClearSelection();
  if (state.selection && state.selection.kind === 'edge' &&
    (state.selection.edge.from === id || state.selection.edge.to === id)) feClearSelection();
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function feExpansionKey(docKey, stepId) {
  return docKey + '::' + stepId;
}

function feDocVisible(docKey) {
  const state = FLOW_EDITOR;
  if (!state) return false;
  if (docKey === state.rootKey) return true;
  return Object.keys(state.expanded).some(function (key) {
    if (state.expanded[key] !== docKey) return false;
    return feDocVisible(key.slice(0, key.indexOf('::')));
  });
}

function flowEditorExpandedChild(docKey, stepId) {
  const state = FLOW_EDITOR;
  const childKey = state && state.expanded[feExpansionKey(docKey, stepId)];
  return childKey && state.docs[childKey] ? childKey : null;
}

function feDocAncestors(docKey) {
  const state = FLOW_EDITOR;
  const parents = {};
  if (!state) return [];
  Object.keys(state.expanded).forEach(function (key) {
    const parent = key.slice(0, key.indexOf('::'));
    parents[state.expanded[key]] = parent;
  });
  const found = [];
  let current = docKey;
  const seen = {};
  while (parents[current] && !seen[current]) {
    seen[current] = true;
    current = parents[current];
    found.push(current);
  }
  return found;
}

function flowEditorExpand(docKey, stepId) {
  const state = FLOW_EDITOR;
  if (!state || state.busy) return;
  const owner = state;
  const step = flowEditorStep(docKey, stepId);
  if (!step) return;
  if (flowEditorExpandedChild(docKey, stepId)) {
    flowEditorCollapse(docKey, stepId);
    return;
  }
  const row = flowEditorRow(step.target);
  if (!row || row.kind !== 'flow') {
    toast('只有 flow 节点可以展开', 'err');
    return;
  }
  const childKey = String(step.target).split('.')[0];
  if (childKey === docKey || feDocAncestors(docKey).indexOf(childKey) >= 0) {
    toast('不能展开成环：' + childKey + ' 已经在当前子流链上', 'err');
    return;
  }
  if (feDocAncestors(docKey).length >= 8) {
    toast('子流深度最多 8 层', 'err');
    return;
  }
  const openElsewhere = Object.keys(state.expanded).some(function (key) {
    return key !== feExpansionKey(docKey, stepId) && state.expanded[key] === childKey;
  });
  if (openElsewhere) {
    toast('子流 ' + childKey + ' 已经在别处展开；先收起那一处再展开', 'err');
    return;
  }
  if (state.docs[childKey]) {
    state.expanded[feExpansionKey(docKey, stepId)] = childKey;
    feSelectNode(docKey, stepId);
    flowEditorRender();
    return;
  }
  state.busy = true;
  flowEditorRender();
  flowEditorFetch(childKey).then(function (record) {
    if (FLOW_EDITOR !== owner) return;
    owner.docs[childKey] = feDocEntry(record.definition, record.revision || '', false);
    owner.expanded[feExpansionKey(docKey, stepId)] = childKey;
    owner.busy = false;
    feSelectNode(docKey, stepId);
    flowEditorRender();
  }).catch(function (error) {
    if (FLOW_EDITOR !== owner) return;
    owner.busy = false;
    flowEditorRender();
    flowEditorFail('展开子流 ' + childKey + ' 失败：' + error.message);
  });
}

function flowEditorCollapse(docKey, stepId) {
  const state = FLOW_EDITOR;
  if (!state) return;
  const key = feExpansionKey(docKey, stepId);
  if (!state.expanded[key]) return;
  delete state.expanded[key];
  if (state.selection && state.selection.docKey !== docKey) feSelectNode(docKey, stepId);
  flowEditorRender();
}

function fePickInputSlot(step) {
  const inputs = flowEditorInputs(step);
  let named = null;
  for (let i = 0; i < inputs.length; i += 1) {
    if (inputs[i].whole) continue;
    if (named === null) named = inputs[i];
    if (flowEditorSlot(step, inputs[i].key, false).kind === 'empty') return inputs[i];
  }
  return named || inputs[0] || { key: 'input', whole: true };
}

function fePickRefPath(step, slot) {
  const whole = '/steps/' + step.id + '/output';
  const outputs = flowEditorOutputs(step);
  let named = null;
  for (let i = 0; i < outputs.length; i += 1) {
    if (outputs[i].whole) continue;
    if (named === null) named = outputs[i];
    if (slot && slot.schema && slot.schema.type && outputs[i].type === slot.schema.type) named = outputs[i];
  }
  if (!named) return whole;
  return whole + '/' + named.key;
}

// 连一条值边：目标槽写 $from，并把源及其祖先补进 needs。
function flowEditorConnect(docKey, fromId, toId) {
  const from = flowEditorStep(docKey, fromId);
  const to = flowEditorStep(docKey, toId);
  if (!from || !to) return '步骤不存在';
  if (fromId === toId) return '不能连自己';
  if (!to.target) return '值节点没有 input；请在它的 output 里引用来源';
  if (flowEditorAncestors(docKey, fromId)[toId]) return '会成环：' + toId + ' 已经是 ' + fromId + ' 的上游';
  const links = feEnsureLinks(docKey);
  // 有 step 连入/连出后，同一方向的 start/end 线就没有意义了；起止线只
  // 维护“真正的根/叶”，重开文档时按根/叶还原才一致。
  delete links.start[toId];
  delete links.end[fromId];
  const slot = fePickInputSlot(to);
  // 只记直接来源：needs 的祖先闭包由来源自己携带，重复展开只会把画布
  // 塞满虚线，也白白占 MAX_NEEDS 的额度。
  flowEditorEntry(docKey).model.connect(fromId, toId, slot, fePickRefPath(from, slot));
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
  return '已连 ' + fromId + ' → ' + toId + '.' + (slot.whole ? 'input' : slot.key);
}

function flowEditorDeleteEdge(docKey, kind, fromId, toId) {
  if (kind === 'start' || kind === 'end') {
    const links = feEnsureLinks(docKey);
    if (kind === 'start') {
      if (!links.start[toId]) return;
      delete links.start[toId];
    } else {
      if (!links.end[fromId]) return;
      delete links.end[fromId];
    }
    if (FLOW_EDITOR && FLOW_EDITOR.selection && FLOW_EDITOR.selection.kind === 'edge') feClearSelection();
    flowEditorTouched();
    return;
  }
  const step = flowEditorStep(docKey, toId);
  if (!step) return;
  if (kind === 'ref') {
    const drop = function (node) {
      if (!node || typeof node !== 'object') return node;
      if (typeof node.$from === 'string') return flowEditorRefStep(node.$from) === fromId ? undefined : node;
      Object.keys(node).forEach(function (key) {
        const next = drop(node[key]);
        if (next === undefined) delete node[key];
        else node[key] = next;
      });
      return node;
    };
    step.input = drop(step.input || {}) || {};
    if (step.output) {
      const next = drop(step.output);
      if (next === undefined) delete step.output;
      else step.output = next;
    }
    if (step.when !== undefined) {
      const next = drop(step.when);
      if (next === undefined) delete step.when;
      else step.when = next;
    }
    if (step.loop) {
      const next = drop(step.loop);
      if (next === undefined || !next.over) delete step.loop;
      else step.loop = next;
    }
    if (step.repeat) {
      const next = drop(step.repeat);
      if (next === undefined || !next.until) delete step.repeat;
      else step.repeat = next;
    }
    step.needs = (step.needs || []).filter(function (need) { return need !== fromId; });
    flowEditorRefs(step).forEach(function (ref) {
      const id = flowEditorRefStep(ref.path);
      if (id && step.needs.indexOf(id) < 0) step.needs.push(id);
    });
  } else if (kind === 'needs') {
    step.needs = (step.needs || []).filter(function (need) { return need !== fromId; });
  } else {
    return;
  }
  flowEditorMarkDirty(docKey);
  if (FLOW_EDITOR && FLOW_EDITOR.selection && FLOW_EDITOR.selection.kind === 'edge') feClearSelection();
  flowEditorTouched();
}

function flowEditorSetRefPath(docKey, toId, at, path) {
  const step = flowEditorStep(docKey, toId);
  if (!step || !path) return;
  if (!at.length) {
    step.input = { $from: path };
  } else {
    let target = step.input;
    for (let i = 0; i < at.length - 1; i += 1) {
      if (!target || typeof target !== 'object') return;
      target = target[at[i]];
    }
    if (!target || typeof target !== 'object') return;
    target[at[at.length - 1]] = { $from: path };
  }
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorRemoveRefAt(docKey, toId, at) {
  const step = flowEditorStep(docKey, toId);
  if (!step || !at.length) return;
  let target = step.input;
  for (let i = 0; i < at.length - 1; i += 1) {
    if (!target || typeof target !== 'object') return;
    target = target[at[i]];
  }
  if (!target || typeof target !== 'object') return;
  delete target[at[at.length - 1]];
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorDisconnectSlot(docKey, toId, key, whole) {
  const step = flowEditorStep(docKey, toId);
  if (!step) return;
  if (whole) step.input = {};
  else if (step.input) delete step.input[key];
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorRelayout() {
  const state = FLOW_EDITOR;
  if (!state) return;
  Object.keys(state.docs).forEach(function (docKey) {
    const prefix = docKey + '\u0000';
    Object.keys(state.positions).forEach(function (key) {
      if (key.indexOf(prefix) === 0) delete state.positions[key];
    });
    delete state.endPos[docKey];
    const entry = state.docs[docKey];
    if (entry && entry.model) entry.model.relayout();
  });
  state.checked = false;
  flowEditorTouched();
}

function feEdgeLabel(edge) {
  if (edge.kind === 'start') return '';
  if (edge.kind === 'end') return edge.reply ? 'reply' : '';
  if (edge.kind === 'needs') return 'needs';
  const names = [];
  (edge.refs || []).forEach(function (ref) {
    let field = ref.at && ref.at.length ? ref.at[0] : 'output';
    if (ref.path.indexOf('/output/') >= 0) field = ref.path.split('/output/')[1];
    if (names.indexOf(field) < 0) names.push(field);
  });
  return names.join(', ');
}

// 画布上的边：step 之间由 buildView 从所有引用生成；start/end 只是编辑器的
// 视觉装饰，不再参与保存校验。
function flowEditorEdges(docKey) {
  const state = FLOW_EDITOR;
  const steps = flowEditorSteps(docKey);
  const byId = {};
  steps.forEach(function (step) { byId[step.id] = step; });
  const view = FlowModel.buildView(flowEditorDoc(docKey), state.targets);
  const edges = view.edges.map(function (edge) {
    return { kind: edge.kind, from: edge.from, to: edge.to, refs: edge.refs || [] };
  });
  const links = feEnsureLinks(docKey);
  // 起点仍是编辑器手工连的装饰；终点按 buildView 的 sinks 显示，manual end
  // 只作为没有任何 sinks 时的兜底。entry/sinks 都不参与保存校验。
  const sinks = view.sinks.length ? view.sinks : Object.keys(links.end);
  Object.keys(links.start).forEach(function (stepId) {
    if (byId[stepId]) edges.push({ kind: 'start', from: FE_START_ID, to: stepId, refs: [] });
  });
  sinks.forEach(function (stepId) {
    if (byId[stepId]) edges.push({ kind: 'end', from: stepId, to: FE_END_ID, refs: [], reply: view.entry === stepId });
  });
  return edges;
}

function flowEditorLint(doc, docKey) {
  const found = [];
  const steps = (doc && doc.flow && Array.isArray(doc.flow.steps)) ? doc.flow.steps : [];
  const byId = {};
  steps.forEach(function (step) { byId[step.id] = step; });
  const lookup = function (id) { return byId[id] || null; };
  const ancestors = function (id) {
    const seen = {};
    const pending = [id];
    while (pending.length) {
      const step = lookup(pending.pop());
      if (!step) continue;
      (step.needs || []).forEach(function (need) {
        if (!seen[need] && need !== id) {
          seen[need] = true;
          pending.push(need);
        }
      });
    }
    return seen;
  };
  steps.forEach(function (step, index) {
    const row = flowEditorRow(step.target);
    const schema = row && row.inputSchema;
    if (schema) {
      const props = schema.properties || {};
      // MCP 步骤的 server / tool / arguments 由 MCP 目录检查（mcp.*）；这里
      // 不再重复报 lint.required，避免同一处出两条提示。
      if (!flowEditorIsMcpStep(step)) {
        (schema.required || []).forEach(function (key) {
          if (flowEditorSlot(step, key, false).kind === 'empty') {
            found.push({ step: step.id, path: '/flow/steps/' + index + '/input/' + key, code: 'lint.required', detail: 'step "' + step.id + '": 必填参数 ' + key + ' 没有填' });
          }
        });
      }
      Object.keys(step.input || {}).forEach(function (key) {
        if (key.charAt(0) === '$') return;
        const prop = props[key];
        if (!prop) {
          found.push({ step: step.id, path: '/flow/steps/' + index + '/input/' + key, code: 'lint.unknown', detail: 'step "' + step.id + '": ' + step.target + ' 没有参数 ' + key });
          return;
        }
        const value = step.input[key];
        if (value && typeof value === 'object' && typeof value.$from === 'string') return;
        if (!flowEditorSchemaTypeOk(value, prop)) {
          found.push({ step: step.id, path: '/flow/steps/' + index + '/input/' + key, code: 'lint.type', detail: 'step "' + step.id + '": 参数 ' + key + ' 应该是 ' + prop.type });
        } else if (prop.enum && prop.enum.indexOf(value) < 0) {
          found.push({ step: step.id, path: '/flow/steps/' + index + '/input/' + key, code: 'lint.enum', detail: 'step "' + step.id + '": 参数 ' + key + ' 只能是 ' + JSON.stringify(prop.enum) });
        }
      });
    }
    flowEditorRefs(step).forEach(function (ref) {
      const id = flowEditorRefStep(ref.path);
      if (!id) return;
      if (!byId[id]) {
        // buildView 已经为同一处悬空引用产出 issue；这里只补 needs 祖先检查，
        // 免得同一个问题报两遍。
      } else if (!ancestors(step.id)[id]) {
        found.push({ step: step.id, path: '/flow/steps/' + index + '/input', code: 'lint.ref', detail: 'step "' + step.id + '": 引用了 ' + id + '，但它不在 needs 上' });
      }
    });
  });
  if (FLOW_EDITOR) {
    FlowModel.buildView(doc, FLOW_EDITOR.targets).issues.forEach(function (issue) {
      const index = steps.findIndex(function (step) { return step.id === issue.step; });
      found.push({
        step: issue.step,
        path: '/flow/steps/' + (index < 0 ? 0 : index) + '/input',
        code: 'lint.ref',
        detail: issue.detail
      });
    });
  }
  return found;
}

function flowEditorLintAll() {
  const state = FLOW_EDITOR;
  const all = [];
  if (!state) return all;
  Object.keys(state.docs).forEach(function (docKey) {
    flowEditorLint(state.docs[docKey].doc, docKey).forEach(function (issue) {
      issue.docKey = docKey;
      all.push(issue);
    });
  });
  return all;
}

function flowEditorSchemaTypeOk(value, schema) {
  const type = schema && schema.type;
  if (!type) return true;
  if (type === 'string') return typeof value === 'string';
  if (type === 'integer') return typeof value === 'number' && Math.floor(value) === value;
  if (type === 'number') return typeof value === 'number';
  if (type === 'boolean') return typeof value === 'boolean';
  if (type === 'array') return Array.isArray(value);
  if (type === 'object') return !!value && typeof value === 'object' && !Array.isArray(value);
  return true;
}

function flowEditorStepIssues(docKey, id) {
  const state = FLOW_EDITOR;
  if (!state) return [];
  const server = state.issues.filter(function (issue) {
    return issue.docKey === docKey && flowEditorAttribute(issue).step === id;
  });
  const local = state.lint.filter(function (issue) { return issue.docKey === docKey && issue.step === id; });
  const mcp = (state.mcpIssues || []).filter(function (issue) { return issue.docKey === docKey && issue.step === id; });
  return server.concat(local, mcp);
}

function flowEditorAttribute(issue) {
  if (issue && issue.step) return { step: issue.step, how: '按服务端定位' };
  const match = /step "([^"]+)"/.exec((issue && issue.detail) || '');
  return match ? { step: match[1], how: '从详情定位' } : { step: null, how: '整条流' };
}

function feEl(tag, className, text) {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (text !== undefined && text !== null) el.textContent = text;
  return el;
}

function feTag(text, kind) {
  return feEl('span', 'fe-tag' + (kind ? ' fe-tag-' + kind : ''), text);
}

function flowEditorRender() {
  const state = FLOW_EDITOR;
  if (!state) return;
  feApplyMobileTab();
  const rootDoc = flowEditorDoc(state.rootKey);
  if (!rootDoc) {
    $('feTitle').textContent = '工作流编辑器';
    $('feMeta').textContent = '';
    $('feStatus').textContent = '加载中…';
    flowEditorRenderCatalog();
    flowEditorRenderCanvas();
    flowEditorRenderInspector();
    return;
  }
  $('feTitle').textContent = rootDoc.id || '新工作流';
  const dirty = Object.keys(state.docs).filter(function (key) { return state.docs[key].dirty; }).length;
  const expanded = Object.keys(state.expanded).length;
  $('feMeta').textContent = (rootDoc.version || '') + ' · ' + flowEditorSteps(state.rootKey).length + ' 步' +
    (expanded ? ' · 展开 ' + expanded + ' 个子流' : '') +
    (dirty ? ' · ' + dirty + ' 份未保存' : '');
  const total = state.issues.length + state.lint.length + (state.mcpIssues || []).length;
  const validating = state.validation && (state.validation.status === 'pending' || state.validation.status === 'checking');
  $('feStatus').textContent = state.busy
    ? '加载中…'
    : (validating
      ? '校验中…'
      : (total
        ? total + ' 个问题'
        : (state.validation && state.validation.status === 'error'
          ? '服务端校验失败'
          : (state.checked ? '校验通过' : (dirty ? '有未保存改动' : '未校验')))));
  $('feStatus').title = state.validation && state.validation.detail ? state.validation.detail : '';
  const focus = document.activeElement && document.activeElement.getAttribute ? document.activeElement.getAttribute('data-fe-key') : null;
  flowEditorRenderCatalog();
  flowEditorRenderCanvas();
  flowEditorRenderInspector();
  if (focus) {
    let restored = null;
    Array.prototype.forEach.call(document.querySelectorAll('[data-fe-key]'), function (el) {
      if (!restored && el.getAttribute('data-fe-key') === focus) restored = el;
    });
    if (restored && restored.focus) restored.focus();
  }
}

function flowEditorRenderNodeGroup(list, query, activeKind) {
  const state = FLOW_EDITOR;
  if (!state) return 0;
  if (activeKind !== 'all' && activeKind !== 'node') return 0;
  const entries = flowEditorNodeMatches(query);
  if (!entries.length) return 0;
  const open = state.nodeOpen || !!query;
  const head = feEl('button', 'fe-cat-head' + (open ? ' on' : ''));
  head.type = 'button';
  head.setAttribute('aria-expanded', open ? 'true' : 'false');
  head.appendChild(feEl('span', 'fe-cat-chev', '▸'));
  head.appendChild(feEl('span', 'fe-cat-name', '节点'));
  head.appendChild(feTag('新建', 'builtin'));
  head.appendChild(feEl('span', 'fe-cat-count', String(entries.length)));
  head.onclick = function () {
    state.nodeOpen = !open;
    flowEditorRenderCatalog();
  };
  list.appendChild(head);
  if (!open) return entries.length;
  entries.forEach(function (entry) {
    const item = feEl('div', 'fe-cap fe-node-entry');
    item.setAttribute('role', 'button');
    item.tabIndex = 0;
    item.title = entry.label + ' · ' + entry.desc;
    const main = feEl('div', 'fe-cap-main');
    main.appendChild(feEl('div', 'fe-cap-name', entry.label));
    main.appendChild(feEl('div', 'fe-cap-desc', entry.desc));
    item.appendChild(main);
    const add = feEl('button', 'fe-cap-add', '＋');
    add.type = 'button';
    add.title = '加入画布';
    add.setAttribute('aria-label', '加入画布 ' + entry.label);
    add.onclick = function (event) {
      event.stopPropagation();
      entry.add();
    };
    item.appendChild(add);
    item.onclick = function () { entry.add(); };
    item.onkeydown = function (event) {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      event.preventDefault();
      entry.add();
    };
    list.appendChild(item);
  });
  return entries.length;
}

function flowEditorRenderCatalog() {
  const state = FLOW_EDITOR;
  if (!state) return;
  const query = state.query.trim().toLowerCase();
  const searchMode = !!query;
  // A query searches every category; the chip selection is remembered for when
  // the query is cleared, but it must not hide another category's matches.
  const activeKind = searchMode ? 'all' : state.kind;
  const kinds = [['all', '全部'], ['node', '节点'], ['builtin', '内置'], ['plugin', '插件'], ['flow', '流'], ['mcp', 'MCP']];
  const bar = $('feKinds');
  bar.textContent = '';
  kinds.forEach(function (pair) {
    const button = feEl('button', state.kind === pair[0] && !searchMode ? 'on' : '', pair[1]);
    button.type = 'button';
    button.onclick = function () {
      state.kind = pair[0];
      state.group = null;
      if (pair[0] === 'node') state.nodeOpen = true;
      flowEditorRender();
    };
    bar.appendChild(button);
  });

  const list = $('feGroups');
  list.textContent = '';
  if (!searchMode && state.kind === 'mcp') {
    flowEditorRenderMcpCatalog(list, query);
    return;
  }

  const nodeCount = flowEditorRenderNodeGroup(list, query, activeKind);
  // #636: the builtin `svc` surface is not offered for new nodes; existing
  // `svc.*` steps still resolve through `flowEditorRow` below.
  const rows = state.targets.filter(function (row) {
    if (row.service === 'svc') return false;
    if (row.service === 'mcp') return false;
    if (activeKind !== 'all' && flowEditorKindOf(row) !== activeKind) return false;
    if (!query) return true;
    return (row.service + '.' + row.capability + ' ' + (row.desc || '')).toLowerCase().indexOf(query) >= 0;
  });
  const groups = {};
  rows.forEach(function (row) {
    (groups[row.service] = groups[row.service] || []).push(row);
  });
  const names = Object.keys(groups).sort();
  if (state.group && !groups[state.group]) state.group = null;
  if (query && names.length && !state.group) state.group = names[0];
  names.forEach(function (name) {
    const groupRows = groups[name];
    const kind = flowEditorKindOf(groupRows[0]);
    const open = state.group === name;
    const head = feEl('button', 'fe-cat-head' + (open ? ' on' : ''));
    head.type = 'button';
    head.setAttribute('aria-expanded', open ? 'true' : 'false');
    head.appendChild(feEl('span', 'fe-cat-chev', '▸'));
    head.appendChild(feEl('span', 'fe-cat-name', name));
    head.appendChild(feTag(flowEditorKindLabel(kind), kind));
    head.appendChild(feEl('span', 'fe-cat-count', String(groupRows.length)));
    head.onclick = function () {
      state.group = open ? null : name;
      flowEditorRenderCatalog();
    };
    list.appendChild(head);
    if (!open) return;
    groupRows.forEach(function (row) {
      const full = row.service + '.' + row.capability;
      const item = feEl('div', 'fe-cap');
      item.draggable = true;
      item.setAttribute('role', 'button');
      item.tabIndex = 0;
      item.title = full + (row.desc ? ' · ' + row.desc : '');
      item.ondragstart = function (event) {
        state.dragTarget = full;
        if (event.dataTransfer) {
          event.dataTransfer.setData('text/plain', full);
          event.dataTransfer.effectAllowed = 'copy';
        }
        item.classList.add('dragging');
      };
      item.ondragend = function () {
        item.classList.remove('dragging');
        state.dragTarget = null;
      };
      const main = feEl('div', 'fe-cap-main');
      main.appendChild(feEl('div', 'fe-cap-name', row.capability));
      main.appendChild(feEl('div', 'fe-cap-desc', row.desc || ''));
      item.appendChild(main);
      const add = feEl('button', 'fe-cap-add', '＋');
      add.type = 'button';
      add.title = '加入画布';
      add.setAttribute('aria-label', '加入画布 ' + full);
      add.onclick = function (event) {
        event.stopPropagation();
        flowEditorAdd(feCurrentDocKey(), full, null);
      };
      item.appendChild(add);
      item.ondblclick = function () { flowEditorAdd(feCurrentDocKey(), full, null); };
      item.onkeydown = function (event) {
        if (event.key !== 'Enter' && event.key !== ' ') return;
        event.preventDefault();
        flowEditorAdd(feCurrentDocKey(), full, null);
      };
      list.appendChild(item);
    });
  });

  const mcpCount = searchMode ? flowEditorRenderMcpSearch(list, query) : 0;
  if (!nodeCount && !names.length && !mcpCount) {
    if (searchMode && flowEditorMcpPending()) {
      list.appendChild(feEl('p', 'fe-empty', '读取 MCP 工具…'));
    } else {
      list.appendChild(feEl('p', 'fe-empty', searchMode ? '没有匹配的节点、能力或 MCP 工具' : (state.busy ? '加载能力目录…' : '没有匹配的能力')));
    }
  }
}

function flowEditorMcpPending() {
  const state = FLOW_EDITOR;
  const mcp = state && state.mcp;
  if (!mcp) return false;
  if (mcp.status === 'loading' || mcp.serversPending) return true;
  return Object.keys(mcp.tools).some(function (name) {
    const entry = mcp.tools[name];
    return !!entry && entry.status === 'loading';
  });
}

function flowEditorRenderMcpCatalog(list, query) {
  const head = feEl('div', 'fe-mcp-head');
  head.appendChild(feEl('p', 'fe-mcp-title', 'MCP 工具'));
  head.appendChild(feEl('p', 'fe-note', 'server 在设置里配置；点工具加入预配置节点。'));
  const actions = feEl('div', 'fe-mcp-actions');
  const refresh = feEl('button', 'ghost small', '刷新');
  refresh.type = 'button';
  refresh.onclick = function () { flowEditorMcpLoadServers(true); };
  actions.appendChild(refresh);
  actions.appendChild(flowEditorMcpSettingsButton());
  head.appendChild(actions);
  list.appendChild(head);
  flowEditorMcpLoadMissingTools();
  flowEditorRenderMcpServers(list, query, false, true);
}

/// The collapsed server rows should show a real tool count, not a permanent
/// ellipsis. Missing tool directories load once and stay cached; an error is
/// not retried from here.
function flowEditorMcpLoadMissingTools() {
  const state = FLOW_EDITOR;
  const mcp = state && state.mcp;
  if (!mcp || mcp.status !== 'ready') return;
  mcp.servers.forEach(function (server) {
    if (!mcp.tools[server.name]) flowEditorMcpLoadTools(server.name, false, true);
  });
}

function flowEditorRenderMcpSearch(list, query) {
  const state = FLOW_EDITOR;
  const mcp = state && state.mcp;
  if (!mcp || mcp.status !== 'ready' || !mcp.servers.length) return 0;
  const matches = flowEditorMcpMatchingServers(query);
  if (!matches.length) return 0;
  const head = feEl('div', 'fe-mcp-head');
  head.appendChild(feEl('p', 'fe-mcp-title', 'MCP 工具'));
  list.appendChild(head);
  flowEditorRenderMcpServerItems(list, query, matches, true);
  return matches.length;
}

function flowEditorMcpMatchingServers(query) {
  const state = FLOW_EDITOR;
  const mcp = state && state.mcp;
  const out = [];
  if (!mcp || mcp.status !== 'ready') return out;
  mcp.servers.forEach(function (server) {
    const toolsState = mcp.tools[server.name];
    // Search has to inspect every server's tools, not just the open one; the
    // cached load keeps this to one request per server (an error is not retried
    // on every keystroke).
    if (query && (!toolsState || toolsState.status === 'idle')) {
      flowEditorMcpLoadTools(server.name, false, true);
    }
    const tools = toolsState && toolsState.status === 'ready' && Array.isArray(toolsState.tools)
      ? toolsState.tools
      : [];
    const nameText = (server.name + ' ' + flowEditorMcpTransport(server)).toLowerCase();
    const nameMatch = !!query && nameText.indexOf(query) >= 0;
    const matched = query ? tools.filter(function (tool) {
      return (tool.name + ' ' + (tool.desc || '')).toLowerCase().indexOf(query) >= 0;
    }) : [];
    if (query && !nameMatch && !matched.length) return;
    out.push({ server: server, toolsState: toolsState, tools: tools, nameMatch: nameMatch, matched: matched });
  });
  return out;
}

function flowEditorRenderMcpServers(list, query, search, showStatus) {
  const state = FLOW_EDITOR;
  const mcp = state && state.mcp;
  if (!mcp || mcp.status === 'idle' || mcp.status === 'loading') {
    if (showStatus) list.appendChild(feEl('p', 'fe-empty', '读取 MCP server…'));
    return 0;
  }
  if (mcp.status === 'error') {
    if (showStatus) {
      list.appendChild(feEl('div', 'fe-warn', mcp.error));
      const retry = feEl('button', 'ghost small', '重试');
      retry.type = 'button';
      retry.onclick = function () { flowEditorMcpLoadServers(true); };
      list.appendChild(retry);
    }
    return 0;
  }
  if (!mcp.servers.length) {
    if (showStatus) list.appendChild(feEl('p', 'fe-empty', '还没有 MCP server。'));
    return 0;
  }
  const matches = flowEditorMcpMatchingServers(query);
  if (!matches.length) {
    if (showStatus) list.appendChild(feEl('p', 'fe-empty', '没有匹配的 MCP server 或工具'));
    return 0;
  }
  return flowEditorRenderMcpServerItems(list, query, matches, search);
}

function flowEditorRenderMcpServerItems(list, query, matches, search) {
  const state = FLOW_EDITOR;
  const mcp = state && state.mcp;
  if (!mcp) return 0;
  if (!search) {
    if (mcp.openServer && !mcp.servers.some(function (server) { return server.name === mcp.openServer; })) {
      mcp.openServer = null;
    }
    // A single server opens itself; several stay collapsed so the grouping is
    // visible before the operator picks one.
    if (mcp.servers.length === 1 && !mcp.openServer) {
      mcp.openServer = mcp.servers[0].name;
      flowEditorMcpLoadTools(mcp.openServer, false, true);
    }
  }

  matches.forEach(function (item) {
    const server = item.server;
    const toolsState = item.toolsState;
    // Search results are already narrowed, so every matching server is shown
    // open; the single-open accordion only applies to ordinary browsing.
    const open = search ? true : mcp.openServer === server.name;
    const head = feEl(search ? 'div' : 'button', 'fe-cat-head' + (open ? ' on' : '') + (search ? ' fe-cat-static' : ''));
    if (!search) head.type = 'button';
    head.setAttribute('aria-expanded', open ? 'true' : 'false');
    head.appendChild(feEl('span', 'fe-cat-chev', '▸'));
    head.appendChild(feEl('span', 'fe-cat-name', server.name));
    const transport = flowEditorMcpTransport(server);
    if (transport) head.appendChild(feTag(transport, 'mcp'));
    const count = toolsState && toolsState.status === 'ready'
      ? item.tools.length
      : (toolsState && toolsState.status === 'error' ? '!' : '…');
    head.appendChild(feEl('span', 'fe-cat-count', String(count)));
    if (!search) {
      head.onclick = function () {
        mcp.openServer = open ? null : server.name;
        flowEditorRenderCatalog();
        if (!open) flowEditorMcpLoadTools(server.name, false, true);
      };
    }
    list.appendChild(head);
    if (!open) return;

    if (!toolsState || toolsState.status === 'loading') {
      list.appendChild(feEl('p', 'fe-empty', '读取工具清单…'));
      return;
    }
    if (toolsState.status === 'error') {
      list.appendChild(feEl('div', 'fe-warn', toolsState.error));
      const retry = feEl('button', 'ghost small', '重新取工具');
      retry.type = 'button';
      retry.onclick = function () { flowEditorMcpLoadTools(server.name, true, true); };
      list.appendChild(retry);
      return;
    }
    if (!item.tools.length) {
      list.appendChild(feEl('p', 'fe-empty', '这个 server 没有暴露工具（tools 为空）。'));
      return;
    }
    const limit = mcp.toolLimits[server.name] || FE_MCP_TOOL_PAGE;
    const visible = search ? (item.nameMatch ? item.tools : item.matched) : item.tools.slice(0, limit);
    if (!visible.length) {
      list.appendChild(feEl('p', 'fe-empty', '这个 server 没有匹配的工具'));
      return;
    }
    visible.forEach(function (tool) {
      flowEditorRenderMcpToolRow(list, server, tool);
    });
    if (!search && item.tools.length > visible.length) {
      const more = feEl('button', 'ghost small fe-mcp-more', '显示更多（剩余 ' + (item.tools.length - visible.length) + '）');
      more.type = 'button';
      more.onclick = function () {
        mcp.toolLimits[server.name] = limit + FE_MCP_TOOL_PAGE;
        flowEditorRenderCatalog();
      };
      list.appendChild(more);
    }
  });
  return matches.length;
}

function flowEditorRenderMcpToolRow(list, server, tool) {
  const state = FLOW_EDITOR;
  const item = feEl('div', 'fe-cap fe-cap-tool');
  item.draggable = true;
  item.tabIndex = 0;
  item.setAttribute('role', 'button');
  item.title = server.name + '.' + tool.name + (tool.desc ? ' · ' + tool.desc : '') + ' · 拖动或点击加入';
  item.ondragstart = function (event) {
    const payload = {
      target: 'mcp.call',
      input: { server: server.name, tool: tool.name, arguments: {} },
      label: 'MCP 客户端'
    };
    state.dragTarget = payload;
    if (event.dataTransfer) {
      event.dataTransfer.setData('text/plain', JSON.stringify(payload));
      event.dataTransfer.effectAllowed = 'copy';
    }
    item.classList.add('dragging');
  };
  item.ondragend = function () {
    item.classList.remove('dragging');
    state.dragTarget = null;
  };
  const main = feEl('div', 'fe-cap-main');
  main.appendChild(feEl('div', 'fe-cap-name', tool.name));
  main.appendChild(feEl('div', 'fe-cap-desc', tool.desc || ''));
  if (!flowEditorMcpToolSchema(tool)) {
    main.appendChild(feEl('div', 'fe-cap-desc', '没有 inputSchema：加入后用 JSON 文本域填 arguments'));
  }
  item.appendChild(main);
  const add = feEl('button', 'fe-cap-add', '＋');
  add.type = 'button';
  add.title = '加入画布';
  add.setAttribute('aria-label', '加入画布 ' + server.name + '.' + tool.name);
  add.onclick = function (event) {
    event.stopPropagation();
    flowEditorMcpAddTool(server, tool);
  };
  item.appendChild(add);
  item.onclick = function () { flowEditorMcpAddTool(server, tool); };
  item.onkeydown = function (event) {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    flowEditorMcpAddTool(server, tool);
  };
  list.appendChild(item);
}

function flowEditorSearch(value) {
  if (!FLOW_EDITOR) return;
  FLOW_EDITOR.query = value;
  flowEditorRenderCatalog();
}

function flowEditorDragOver(event) {
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
}

/// Drop always carries a target; an MCP tool also carries the server/tool it was
/// dragged from, so the same drop path can prefill the new step.
function feDragSpec(raw) {
  if (raw && typeof raw === 'object') return raw;
  if (typeof raw !== 'string' || !raw) return null;
  if (raw.charAt(0) === '{') {
    try {
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed.target === 'string') return parsed;
    } catch (error) {}
  }
  return { target: raw };
}

function flowEditorDrop(event) {
  const state = FLOW_EDITOR;
  if (!state) return;
  event.preventDefault();
  const raw = (event.dataTransfer && event.dataTransfer.getData('text/plain')) || state.dragTarget || '';
  state.dragTarget = null;
  const spec = feDragSpec(raw);
  if (!spec || !spec.target || !flowEditorRow(spec.target)) return;
  const hit = document.elementFromPoint(event.clientX, event.clientY) || event.target;
  const scope = hit && hit.closest ? hit.closest('[data-doc-scope]') : null;
  const docKey = scope ? scope.getAttribute('data-doc-scope') : state.rootKey;
  const rect = (scope || $('feCanvas')).getBoundingClientRect();
  flowEditorAdd(docKey, spec.target, { x: event.clientX - rect.left, y: event.clientY - rect.top }, spec.input, spec.label);
}

function flowEditorValidate() {
  const state = FLOW_EDITOR;
  if (!state || state.busy) return;
  const owner = state;
  const keys = Object.keys(state.docs);
  state.busy = true;
  if (state.validationTimer) {
    clearTimeout(state.validationTimer);
    state.validationTimer = null;
  }
  state.validationSeq += 1;
  state.validation = { status: 'checking' };
  $('feError').hidden = true;
  flowEditorRender();
  const issues = [];
  const run = function (index) {
    if (FLOW_EDITOR !== owner) return;
    if (index >= keys.length) {
      // 服务端校验只看契约，不联网；MCP 的工具目录要再走一次宿主只读路由，
      // 否则“校验通过”会漏掉未安装 / 未运行 / 未知 server / 未知工具。
      flowEditorMcpPreflight(true).then(function (mcpIssues) {
        if (FLOW_EDITOR !== owner) return;
        owner.issues = issues;
        owner.lint = flowEditorLintAll();
        owner.mcpIssues = mcpIssues;
        owner.checked = true;
        owner.busy = false;
        const total = owner.issues.length + owner.lint.length + owner.mcpIssues.length;
        owner.validation = { status: total ? 'invalid' : 'ok' };
        flowEditorRender();
        if (total) feShowInspectorIfNarrow();
        toast(
          total
            ? '校验：' + owner.issues.length + ' 条服务端 + ' + owner.lint.length + ' 条本地 + ' + owner.mcpIssues.length + ' 条 MCP'
            : '校验通过',
          total ? 'err' : 'ok'
        );
      }).catch(function (error) {
        if (FLOW_EDITOR !== owner) return;
        owner.busy = false;
        owner.validation = { status: 'error', detail: error.message };
        flowEditorRender();
        if (String(error.message) !== '需要登录') flowEditorFail('校验 MCP 目录失败：' + error.message);
      });
      return;
    }
    const docKey = keys[index];
    api('/api/v1/flows/validate', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(state.docs[docKey].doc)
    }).then(function (result) {
      (result.issues || []).forEach(function (issue) {
        issue.docKey = docKey;
        issues.push(issue);
      });
      run(index + 1);
    }).catch(function (error) {
      if (FLOW_EDITOR !== owner) return;
      owner.busy = false;
      flowEditorRender();
      if (String(error.message) !== '需要登录') flowEditorFail('校验失败：' + error.message);
    });
  };
  run(0);
}

function flowEditorSave() {
  const state = FLOW_EDITOR;
  if (!state || state.busy) return;
  if (!flowEditorHasMcpSteps()) {
    flowEditorSaveNow();
    return;
  }
  const owner = state;
  state.busy = true;
  if (state.validationTimer) {
    clearTimeout(state.validationTimer);
    state.validationTimer = null;
  }
  state.validationSeq += 1;
  state.validation = { status: 'checking' };
  $('feError').hidden = true;
  flowEditorRender();
  flowEditorMcpPreflight(true).then(function (issues) {
    if (FLOW_EDITOR !== owner) return;
    owner.mcpIssues = issues;
    owner.busy = false;
    if (issues.length) {
      owner.validation = { status: 'invalid' };
      flowEditorRender();
      flowEditorFail('保存被拦住：' + issues.length + ' 个 MCP 配置问题；先处理节点或检查器里的提示。');
      return;
    }
    flowEditorSaveNow();
  }).catch(function (error) {
    if (FLOW_EDITOR !== owner) return;
    owner.busy = false;
    owner.validation = { status: 'error', detail: error.message };
    flowEditorRender();
    if (String(error.message) !== '需要登录') flowEditorFail('保存前检查 MCP 目录失败：' + error.message);
  });
}

function flowEditorSaveNow() {
  const state = FLOW_EDITOR;
  if (!state || state.busy) return;
  const owner = state;
  const rootDoc = flowEditorDoc(state.rootKey);
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test((rootDoc && rootDoc.id) || '')) {
    flowEditorFail('流 id 只能是小写字母、数字、_ 或 -，1–64 位；先在 start 的属性里给它一个 id');
    return;
  }
  const keys = Object.keys(state.docs).filter(function (key) {
    return key === state.rootKey || state.docs[key].dirty;
  });
  keys.sort(function (left, right) {
    if (left === state.rootKey) return 1;
    if (right === state.rootKey) return -1;
    return 0;
  });
  state.busy = true;
  if (state.validationTimer) {
    clearTimeout(state.validationTimer);
    state.validationTimer = null;
  }
  state.validationSeq += 1;
  state.validation = { status: 'checking' };
  $('feError').hidden = true;
  flowEditorRender();
  const issues = [];
  const validateAt = function (index, next) {
    if (FLOW_EDITOR !== owner) return;
    if (index >= keys.length) { next(); return; }
    const docKey = keys[index];
    api('/api/v1/flows/validate', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(state.docs[docKey].doc)
    }).then(function (result) {
      if (FLOW_EDITOR !== owner) return;
      (result.issues || []).forEach(function (issue) {
        issue.docKey = docKey;
        issues.push(issue);
      });
      validateAt(index + 1, next);
    }).catch(function (error) {
      if (FLOW_EDITOR !== owner) return;
      owner.busy = false;
      owner.validation = { status: 'error', detail: error.message };
      flowEditorRender();
      if (String(error.message) !== '需要登录') flowEditorFail('保存前校验失败：' + error.message);
    });
  };
  validateAt(0, function () {
    if (FLOW_EDITOR !== owner) return;
    const lint = flowEditorLintAll();
    state.issues = issues;
    state.lint = lint;
    // 服务端是权威：本地 lint 只提示，不阻止服务端已经接受的文档。
    state.checked = issues.length === 0;
    state.validation = { status: issues.length ? 'invalid' : 'ok' };
    if (issues.length) {
      state.busy = false;
      flowEditorRender();
      feShowInspectorIfNarrow();
      toast('保存前先修掉 ' + issues.length + ' 个服务端问题', 'err');
      return;
    }
    const putAt = function (index) {
      if (FLOW_EDITOR !== owner) return;
      if (index >= keys.length) {
        owner.busy = false;
        owner.validation = { status: 'ok' };
        keys.forEach(function (key) {
          const entry = flowEditorEntry(key);
          if (entry) entry.dirty = false;
        });
        flowEditorRender();
        toast('已保存 ' + keys.length + ' 份流定义', 'ok');
        if (typeof refreshFlows === 'function') refreshFlows();
        return;
      }
      const docKey = keys[index];
      const doc = state.docs[docKey].doc;
      const entry = state.docs[docKey];
      putFlowDefinition(doc.id, doc, entry.revision).then(function () {
        return flowEditorFetch(doc.id).then(function (record) {
          if (FLOW_EDITOR !== owner) return;
          const entry = FLOW_EDITOR.docs[docKey];
          if (!entry) return;
          entry.revision = record.revision || '';
          if (entry.model) entry.model.revision = entry.revision;
          entry.dirty = false;
          // 新建的首存之后，这个文档就是“已有流”：把 rootKey / docs 从
          // `$new` 挪到真实 id，id 输入框随之只读，后续保存也带 If-Match。
          if (docKey === '$new' && doc.id) {
            delete FLOW_EDITOR.docs['$new'];
            FLOW_EDITOR.docs[doc.id] = entry;
            FLOW_EDITOR.rootKey = doc.id;
            if (FLOW_EDITOR.selection && FLOW_EDITOR.selection.docKey === '$new') {
              FLOW_EDITOR.selection.docKey = doc.id;
            }
          }
        }).catch(function () {});
      }).then(function () {
        putAt(index + 1);
      }).catch(function (error) {
        if (FLOW_EDITOR !== owner) return;
        owner.busy = false;
        flowEditorRender();
        if (String(error.message) === '需要登录') return;
        if (error.status === 409) {
          flowEditorFail('流定义已被另一个页面修改；关闭编辑器后重新打开再改，避免覆盖别人的改动');
          return;
        }
        flowEditorFail('保存 ' + doc.id + ' 失败：' + error.message);
      });
    };
    putAt(0);
  });
}
