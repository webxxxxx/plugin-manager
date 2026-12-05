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
    query: '',
    kind: 'all',
    group: null,
    selection: null,
    connect: null,
    mobileTab: 'canvas',
    issues: [],
    lint: [],
    checked: false,
    busy: true,
    dragTarget: null,
    keyHandler: null
  };
  FLOW_EDITOR = state;
  state.docs[rootKey] = { doc: flowEditorTemplate(), dirty: false, root: true };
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
    owner.docs[flowId] = {
      doc: record.definition,
      revision: record.revision || '',
      dirty: false,
      root: true
    };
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
  }).catch(function (error) {
    if (FLOW_EDITOR !== state) return;
    state.busy = false;
    flowEditorFail('能力目录加载失败：' + error.message);
    flowEditorRender();
  });
}

// 任何改动都让上一次校验失效：状态栏不能还写着“校验通过”。
function flowEditorTouched() {
  const state = FLOW_EDITOR;
  if (!state) return;
  state.issues = [];
  state.checked = false;
  state.lint = flowEditorLintAll();
  flowEditorRender();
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
  if (String(row.service).indexOf('mcp-') === 0) return 'mcp';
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
  const row = flowEditorRow(step.target);
  if (typeof FlowModel !== 'undefined') return FlowModel.outputPorts(step, row);
  if (step.stream) return [{ key: 'output', whole: true, note: step.stream.mode === 'fold' ? 'fold 累加值' : 'collect 数组' }];
  const schema = row && row.outputSchema;
  const props = schema && schema.properties;
  if (!props || !Object.keys(props).length) return [{ key: 'output', whole: true, note: '整块输出' }];
  return Object.keys(props).map(function (key) {
    return { key: key, whole: false, type: (props[key] && props[key].type) || 'value' };
  });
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
  if (typeof FlowModel !== 'undefined') return FlowModel.stepRefs(step);
  const found = [];
  const walk = function (node, path) {
    if (!node || typeof node !== 'object') return;
    if (typeof node.$from === 'string') {
      found.push({ at: path, path: node.$from });
      return;
    }
    Object.keys(node).forEach(function (key) { walk(node[key], path.concat([key])); });
  };
  walk(step.input || {}, []);
  return found;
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
    entry.doc.layout = entry.doc.layout || { schema: 1, positions: {} };
    entry.doc.layout.schema = 1;
    entry.doc.layout.positions = entry.doc.layout.positions || {};
    entry.doc.layout.positions[id] = point;
  }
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
    entry.doc.layout = entry.doc.layout || { schema: 1, positions: {} };
    entry.doc.layout.schema = 1;
    entry.doc.layout.positions = entry.doc.layout.positions || {};
    entry.doc.layout.end = point;
  }
}

function feEnsureLayout(docKey) {
  const steps = flowEditorSteps(docKey);
  const byId = {};
  steps.forEach(function (step) { byId[step.id] = step; });
  const memo = {};
  const visiting = {};
  const depth = function (id) {
    if (memo[id] !== undefined) return memo[id];
    if (visiting[id]) return 0;
    visiting[id] = true;
    let value = 0;
    const step = byId[id];
    (step && step.needs || []).forEach(function (need) {
      if (byId[need]) value = Math.max(value, depth(need) + 1);
    });
    delete visiting[id];
    memo[id] = value;
    return value;
  };
  steps.forEach(function (step) { depth(step.id); });
  const columns = {};
  steps.forEach(function (step) {
    const column = memo[step.id] || 0;
    (columns[column] = columns[column] || []).push(step);
  });
  Object.keys(columns).forEach(function (column) {
    columns[column].forEach(function (step, row) {
      if (fePos(docKey, step.id)) return;
      feSetPos(docKey, step.id, FE_STEP_X + Number(column) * FE_COL_W, FE_BODY_TOP + row * FE_ROW_H);
    });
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

function flowEditorAdd(docKey, target, point) {
  const state = FLOW_EDITOR;
  if (!state) return;
  // 先固定这份文档的起止连接，避免第一次渲染把刚加的节点按根/叶自动连上。
  feEnsureLinks(docKey);
  const row = flowEditorRow(target);
  if (!row) {
    toast('目录里找不到能力 ' + target, 'err');
    return;
  }
  const steps = flowEditorSteps(docKey);
  const step = { id: feNextId(docKey), target: target, input: {} };
  if (row.stream) step.stream = { mode: 'collect' };
  steps.push(step);
  const fromPoint = point && typeof point.x === 'number' && typeof point.y === 'number';
  if (fromPoint) feSetPos(docKey, step.id, Math.max(8, point.x - FE_NODE_W / 2), Math.max(8, point.y - 46));
  flowEditorMarkDirty(docKey);
  feSelectNode(docKey, step.id);
  flowEditorTouched();
  const doc = flowEditorDoc(docKey);
  toast('已加入 ' + target + (docKey === state.rootKey ? '' : '（子流 ' + ((doc && doc.id) || docKey) + '）'), 'ok');
  if (feIsNarrow() && state.mobileTab !== 'canvas') flowEditorMobileTab('canvas');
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
  entry.doc.flow.steps = flowEditorSteps(docKey).filter(function (item) { return item.id !== id; });
  const dropRefs = function (node) {
    if (!node || typeof node !== 'object') return node;
    if (typeof node.$from === 'string') return flowEditorRefStep(node.$from) === id ? undefined : node;
    Object.keys(node).forEach(function (key) {
      const next = dropRefs(node[key]);
      if (next === undefined) delete node[key];
      else node[key] = next;
    });
    return node;
  };
  flowEditorSteps(docKey).forEach(function (other) {
    if ((other.needs || []).indexOf(id) >= 0) {
      other.needs = other.needs.filter(function (need) { return need !== id; });
    }
    other.input = dropRefs(other.input || {}) || {};
    if (other.output) {
      const nextOutput = dropRefs(other.output);
      if (nextOutput === undefined) delete other.output;
      else other.output = nextOutput;
    }
    if (other.when !== undefined) {
      const next = dropRefs(other.when);
      if (next === undefined) delete other.when;
      else other.when = next;
    }
    if (other.loop) {
      const next = dropRefs(other.loop);
      if (next === undefined || !next.over) delete other.loop;
      else other.loop = next;
    }
    if (other.repeat) {
      const next = dropRefs(other.repeat);
      if (next === undefined || !next.until) delete other.repeat;
      else other.repeat = next;
    }
  });
  if (entry.doc.layout && entry.doc.layout.positions) delete entry.doc.layout.positions[id];
  const capability = entry.doc.flow && entry.doc.flow.capability;
  if (capability && capability.output === id) delete capability.output;
  ['on_complete', 'on_error'].forEach(function (name) {
    const notify = entry.doc.flow[name];
    if (notify && notify.input) notify.input = dropRefs(notify.input) || {};
  });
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
    owner.docs[childKey] = {
      doc: record.definition,
      revision: record.revision || '',
      dirty: false,
      root: false
    };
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
  const ref = { $from: fePickRefPath(from, slot) };
  to.input = (to.input && typeof to.input === 'object' && !Array.isArray(to.input)) ? to.input : {};
  if (slot.whole) to.input = ref;
  else to.input[slot.key] = ref;
  // 只记直接来源：needs 的祖先闭包由来源自己携带，重复展开只会把画布
  // 塞满虚线，也白白占 MAX_NEEDS 的额度。
  const needs = Array.isArray(to.needs) ? to.needs.slice() : [];
  if (needs.indexOf(fromId) < 0) needs.push(fromId);
  to.needs = needs;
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
    if (entry && entry.doc) {
      entry.doc.layout = { schema: 1, positions: {} };
      entry.dirty = true;
    }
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
  let edges = [];
  if (state && typeof FlowModel !== 'undefined') {
    edges = FlowModel.buildView(flowEditorDoc(docKey), state.targets).edges.map(function (edge) {
      return { kind: edge.kind, from: edge.from, to: edge.to, refs: edge.refs || [] };
    });
  } else {
    steps.forEach(function (step) {
      const refs = flowEditorRefs(step);
      const byFrom = {};
      refs.forEach(function (ref) {
        const fromId = flowEditorRefStep(ref.path);
        if (fromId && byId[fromId]) (byFrom[fromId] = byFrom[fromId] || []).push(ref);
      });
      Object.keys(byFrom).forEach(function (fromId) {
        edges.push({ kind: 'ref', from: fromId, to: step.id, refs: byFrom[fromId] });
      });
      (step.needs || []).forEach(function (need) {
        if (!byId[need]) return;
        if (byFrom[need]) return;
        edges.push({ kind: 'needs', from: need, to: step.id, refs: [] });
      });
    });
  }
  const links = feEnsureLinks(docKey);
  const cap = flowEditorDoc(docKey) && flowEditorDoc(docKey).flow && flowEditorDoc(docKey).flow.capability;
  Object.keys(links.start).forEach(function (stepId) {
    if (byId[stepId]) edges.push({ kind: 'start', from: FE_START_ID, to: stepId, refs: [] });
  });
  Object.keys(links.end).forEach(function (stepId) {
    if (byId[stepId]) edges.push({ kind: 'end', from: stepId, to: FE_END_ID, refs: [], reply: !!(cap && cap.output === stepId) });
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
      (schema.required || []).forEach(function (key) {
        if (flowEditorSlot(step, key, false).kind === 'empty') {
          found.push({ step: step.id, path: '/flow/steps/' + index + '/input/' + key, code: 'lint.required', detail: 'step "' + step.id + '": 必填参数 ' + key + ' 没有填' });
        }
      });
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
        found.push({ step: step.id, path: '/flow/steps/' + index + '/input', code: 'lint.ref', detail: 'step "' + step.id + '": 引用了不存在的步骤 ' + ref.path });
      } else if (!ancestors(step.id)[id]) {
        found.push({ step: step.id, path: '/flow/steps/' + index + '/input', code: 'lint.ref', detail: 'step "' + step.id + '": 引用了 ' + id + '，但它不在 needs 上' });
      }
    });
  });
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
  return server.concat(local);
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
  const total = state.issues.length + state.lint.length;
  $('feStatus').textContent = state.busy ? '加载中…' : (total ? total + ' 个问题' : (state.checked ? '校验通过' : (dirty ? '有未保存改动' : '未校验')));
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

function flowEditorRenderCatalog() {
  const state = FLOW_EDITOR;
  if (!state) return;
  const kinds = [['all', '全部'], ['builtin', '内置'], ['plugin', '插件'], ['flow', '流'], ['mcp', 'MCP']];
  const bar = $('feKinds');
  bar.textContent = '';
  kinds.forEach(function (pair) {
    const button = feEl('button', state.kind === pair[0] ? 'on' : '', pair[1]);
    button.type = 'button';
    button.onclick = function () {
      state.kind = pair[0];
      state.group = null;
      flowEditorRender();
    };
    bar.appendChild(button);
  });
  const query = state.query.trim().toLowerCase();
  const rows = state.targets.filter(function (row) {
    if (state.kind !== 'all' && flowEditorKindOf(row) !== state.kind) return false;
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
  const list = $('feGroups');
  list.textContent = '';
  if (!names.length) {
    list.appendChild(feEl('p', 'fe-empty', state.busy ? '加载能力目录…' : '没有匹配的能力'));
    return;
  }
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

function flowEditorDrop(event) {
  const state = FLOW_EDITOR;
  if (!state) return;
  event.preventDefault();
  const target = (event.dataTransfer && event.dataTransfer.getData('text/plain')) || state.dragTarget || '';
  state.dragTarget = null;
  if (!target || !flowEditorRow(target)) return;
  const hit = document.elementFromPoint(event.clientX, event.clientY) || event.target;
  const scope = hit && hit.closest ? hit.closest('[data-doc-scope]') : null;
  const docKey = scope ? scope.getAttribute('data-doc-scope') : state.rootKey;
  const rect = (scope || $('feCanvas')).getBoundingClientRect();
  flowEditorAdd(docKey, target, { x: event.clientX - rect.left, y: event.clientY - rect.top });
}

function flowEditorValidate() {
  const state = FLOW_EDITOR;
  if (!state || state.busy) return;
  const owner = state;
  const keys = Object.keys(state.docs);
  state.busy = true;
  $('feError').hidden = true;
  flowEditorRender();
  const issues = [];
  const run = function (index) {
    if (FLOW_EDITOR !== owner) return;
    if (index >= keys.length) {
      owner.issues = issues;
      owner.lint = flowEditorLintAll();
      owner.checked = true;
      owner.busy = false;
      flowEditorRender();
      const total = owner.issues.length + owner.lint.length;
      if (total) feShowInspectorIfNarrow();
      toast(total ? '校验：' + owner.issues.length + ' 条服务端 + ' + owner.lint.length + ' 条本地' : '校验通过', total ? 'err' : 'ok');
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
      flowEditorRender();
      if (String(error.message) !== '需要登录') flowEditorFail('保存前校验失败：' + error.message);
    });
  };
  validateAt(0, function () {
    if (FLOW_EDITOR !== owner) return;
    const lint = flowEditorLintAll();
    state.issues = issues;
    state.lint = lint;
    state.checked = true;
    if (issues.length || lint.length) {
      state.busy = false;
      flowEditorRender();
      feShowInspectorIfNarrow();
      toast('保存前先修掉 ' + (issues.length + lint.length) + ' 个问题', 'err');
      return;
    }
    const putAt = function (index) {
      if (FLOW_EDITOR !== owner) return;
      if (index >= keys.length) {
        owner.busy = false;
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
      const headers = { 'Content-Type': 'application/json' };
      if (entry.revision) headers['If-Match'] = entry.revision;
      api('/api/v1/flows/' + encodeURIComponent(doc.id) + '/definition', {
        method: 'PUT',
        headers: headers,
        body: JSON.stringify(doc)
      }).then(function () {
        return flowEditorFetch(doc.id).then(function (record) {
          if (FLOW_EDITOR === owner && FLOW_EDITOR.docs[docKey]) {
            FLOW_EDITOR.docs[docKey].revision = record.revision || '';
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
