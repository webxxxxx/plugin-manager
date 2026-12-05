// 工作流编辑器（#608）：状态、接口、模型与目录。
//
// 目录与校验都来自服务端：GET /api/v1/flows/targets 给能力与两套 schema，
// POST /api/v1/flows/validate 给结构化的 issue，GET/PUT /flows/{id}/definition
// 读写定义。本地只补服务端不查的那一层：inputSchema 的必填/类型/枚举、目录里
// 不认识的参数键，以及引用是否落在 needs 上。
//
// 编辑器不认识任何具体能力：表单控件与输出端口全部由 schema 生成，所以新增内置
// 能力只要带齐两套 schema 就能在这里装配（#607 的门禁测试守着这条）。

let FLOW_EDITOR = null;

function flowEditorTemplate() {
  return { schema: 1, id: '', version: '0.1.0', desc: '', flow: { steps: [] } };
}

function openFlowEditor(flowId) {
  if (typeof BUSY !== 'undefined' && BUSY) return;
  const shell = $('flowEditor');
  if (!shell) return;
  shell.classList.remove('hidden');
  document.documentElement.classList.add('fe-open');
  const state = {
    doc: null,
    stack: [],
    drafts: {},
    targets: [],
    query: '',
    kind: 'all',
    selected: null,
    connect: null,
    issues: [],
    lint: [],
    checked: false,
    busy: true,
    keyHandler: null
  };
  FLOW_EDITOR = state;
  state.keyHandler = function (event) {
    if (event.key !== 'Escape') return;
    if (state.connect) {
      state.connect = null;
      flowEditorRender();
      return;
    }
    closeFlowEditor();
  };
  document.addEventListener('keydown', state.keyHandler);
  $('feError').hidden = true;
  $('feBack').hidden = true;
  if (flowId) flowEditorLoad(flowId);
  else {
    state.doc = flowEditorTemplate();
    flowEditorBoot();
  }
}

function closeFlowEditor() {
  const shell = $('flowEditor');
  if (FLOW_EDITOR && FLOW_EDITOR.keyHandler) {
    document.removeEventListener('keydown', FLOW_EDITOR.keyHandler);
  }
  FLOW_EDITOR = null;
  document.documentElement.classList.remove('fe-open');
  if (shell) shell.classList.add('hidden');
}

function flowEditorLoad(flowId) {
  flowEditorFetch(flowId).then(function (definition) {
    if (!FLOW_EDITOR) return;
    FLOW_EDITOR.doc = definition;
    flowEditorBoot();
  }).catch(function (error) {
    if (FLOW_EDITOR) flowEditorFail('读取流定义失败：' + error.message);
  });
}

function flowEditorFetch(flowId) {
  return api('/api/v1/flows/' + encodeURIComponent(flowId) + '/definition').then(function (record) {
    return record.definition;
  });
}

function flowEditorBoot() {
  const state = FLOW_EDITOR;
  if (!state) return;
  state.busy = true;
  flowEditorRender();
  api('/api/v1/flows/targets').then(function (body) {
    if (!FLOW_EDITOR) return;
    state.targets = body.targets || [];
    state.busy = false;
    state.selected = state.selected || (flowEditorSteps().length ? flowEditorSteps()[0].id : null);
    flowEditorRender();
  }).catch(function (error) {
    state.busy = false;
    flowEditorFail('能力目录加载失败：' + error.message);
    flowEditorRender();
  });
}

// 任何改动都让上一次校验失效：状态栏不能还写着“校验通过”。
function flowEditorTouched() {
  if (!FLOW_EDITOR) return;
  FLOW_EDITOR.issues = [];
  FLOW_EDITOR.checked = false;
  FLOW_EDITOR.lint = flowEditorLint(FLOW_EDITOR.doc);
  flowEditorRender();
}

function flowEditorFail(message) {
  const box = $('feError');
  if (!box) return;
  box.textContent = message;
  box.hidden = false;
}

function flowEditorDoc() {
  return FLOW_EDITOR && FLOW_EDITOR.doc;
}

function flowEditorSteps() {
  const doc = flowEditorDoc();
  return (doc && doc.flow && doc.flow.steps) || [];
}

function flowEditorStep(id) {
  const steps = flowEditorSteps();
  for (let i = 0; i < steps.length; i += 1) if (steps[i].id === id) return steps[i];
  return null;
}

function flowEditorRow(target) {
  const state = FLOW_EDITOR;
  if (!state || typeof target !== 'string') return null;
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

// 输出端口：有 outputSchema 就按字段；声明了 stream 或没有 schema 就整块一个。
function flowEditorOutputs(step) {
  const row = flowEditorRow(step.target);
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

function flowEditorAncestors(id) {
  const seen = {};
  const pending = [id];
  while (pending.length) {
    const step = flowEditorStep(pending.pop());
    if (!step) continue;
    (step.needs || []).forEach(function (need) {
      if (!seen[need]) {
        seen[need] = true;
        pending.push(need);
      }
    });
  }
  return seen;
}

// 连一条值边：目标槽写 $from，并把源及其祖先补进 needs。
function flowEditorConnect(fromId, fromPath, toId, slot) {
  const from = flowEditorStep(fromId);
  const to = flowEditorStep(toId);
  if (!from || !to) return '步骤不存在';
  if (fromId === toId) return '不能连自己';
  if (flowEditorAncestors(fromId)[toId]) return '会成环：' + toId + ' 已经是 ' + fromId + ' 的上游';
  const ref = { $from: fromPath };
  let target = slot;
  if (!target) {
    const inputs = flowEditorInputs(to);
    let empty = null;
    for (let i = 0; i < inputs.length; i += 1) {
      if (inputs[i].whole) break;
      if (flowEditorSlot(to, inputs[i].key, false).kind === 'empty') {
        empty = inputs[i];
        break;
      }
    }
    target = empty || inputs[0] || { key: 'input', whole: true };
  }
  to.input = to.input || {};
  if (target.whole) to.input = ref;
  else to.input[target.key] = ref;
  const needs = to.needs || [];
  [fromId].concat(Object.keys(flowEditorAncestors(fromId))).forEach(function (id) {
    if (id !== toId && needs.indexOf(id) < 0) needs.push(id);
  });
  to.needs = needs;
  return '已连 ' + fromId + ' → ' + toId + '.' + (target.whole ? 'input' : target.key);
}

// 断开一个槽的引用；needs 只留还被引用支撑的上级。
function flowEditorDisconnect(toId, key, whole) {
  const step = flowEditorStep(toId);
  if (!step) return;
  if (whole) step.input = {};
  else if (step.input) delete step.input[key];
  const keep = {};
  flowEditorRefs(step).forEach(function (ref) {
    const id = flowEditorRefStep(ref.path);
    if (!id) return;
    keep[id] = true;
    Object.keys(flowEditorAncestors(id)).forEach(function (up) { keep[up] = true; });
  });
  if (!Object.keys(keep).length) return;
  step.needs = (step.needs || []).filter(function (id) { return keep[id]; });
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

// 服务端不查 step 参数与 inputSchema，字段级错误只能在这里查。
function flowEditorLint(doc) {
  const found = [];
  const steps = (doc && doc.flow && doc.flow.steps) || [];
  steps.forEach(function (step, index) {
    const row = flowEditorRow(step.target);
    const schema = row && row.inputSchema;
    if (!schema) return;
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
    flowEditorRefs(step).forEach(function (ref) {
      const id = flowEditorRefStep(ref.path);
      if (!id) return;
      if (!flowEditorStep(id)) {
        found.push({ step: step.id, path: '/flow/steps/' + index + '/input', code: 'lint.ref', detail: 'step "' + step.id + '": 引用了不存在的步骤 ' + ref.path });
      } else if (!flowEditorAncestors(step.id)[id]) {
        found.push({ step: step.id, path: '/flow/steps/' + index + '/input', code: 'lint.ref', detail: 'step "' + step.id + '": 引用了 ' + id + '，但它不在 needs 上' });
      }
    });
  });
  return found;
}

function flowEditorStepIssues(id) {
  if (!FLOW_EDITOR) return [];
  const server = FLOW_EDITOR.issues.filter(function (issue) {
    return flowEditorAttribute(issue).step === id;
  });
  const local = FLOW_EDITOR.lint.filter(function (issue) { return issue.step === id; });
  return server.concat(local);
}

// issue 的位置：优先用服务端给的 step；没有才退回 detail 里的 step "id"。
function flowEditorAttribute(issue) {
  if (issue && issue.step) return { step: issue.step, how: '结构化 step' };
  const match = /step "([^"]+)"/.exec((issue && issue.detail) || '');
  return match ? { step: match[1], how: 'detail 里的 step' } : { step: null, how: '只能定位到文档' };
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
  if (!state.doc) {
    $('feTitle').textContent = '工作流编辑器';
    $('feMeta').textContent = '';
    $('feStatus').textContent = '加载中…';
    $('feTargets').textContent = '';
    $('feTargets').appendChild(feEl('p', 'fe-empty', '正在读取流定义…'));
    return;
  }
  $('feTitle').textContent = state.doc.id || '新工作流';
  $('feMeta').textContent = (state.doc.version || '') + ' · ' + flowEditorSteps().length + ' 步';
  $('feBack').hidden = !state.stack.length;
  const total = state.issues.length + state.lint.length;
  $('feStatus').textContent = state.busy ? '加载中…' : (total ? total + ' 个问题' : (state.checked ? '校验通过' : '未校验'));
  const focus = document.activeElement && document.activeElement.getAttribute ? document.activeElement.getAttribute('data-fe-key') : null;
  flowEditorRenderCatalog();
  flowEditorRenderCanvas();
  flowEditorRenderInspector();
  if (focus) {
    const restored = document.querySelector('[data-fe-key="' + focus + '"]');
    if (restored && restored.focus) restored.focus();
  }
}

function flowEditorRenderCatalog() {
  const state = FLOW_EDITOR;
  const kinds = [['all', '全部'], ['builtin', '内置'], ['plugin', '插件'], ['flow', '流'], ['mcp', 'MCP']];
  const bar = $('feKinds');
  bar.textContent = '';
  kinds.forEach(function (pair) {
    const button = feEl('button', state.kind === pair[0] ? 'on' : '', pair[1]);
    button.type = 'button';
    button.onclick = function () {
      state.kind = pair[0];
      flowEditorRender();
    };
    bar.appendChild(button);
  });
  const query = state.query.toLowerCase();
  const rows = state.targets.filter(function (row) {
    if (state.kind !== 'all' && flowEditorKindOf(row) !== state.kind) return false;
    if (!query) return true;
    return (row.service + '.' + row.capability + ' ' + (row.desc || '')).toLowerCase().indexOf(query) >= 0;
  });
  const list = $('feTargets');
  list.textContent = '';
  if (!rows.length) {
    list.appendChild(feEl('p', 'fe-empty', state.busy ? '加载能力目录…' : '没有匹配的能力'));
    return;
  }
  rows.forEach(function (row) {
    const item = feEl('div', 'fe-target');
    item.setAttribute('role', 'button');
    item.tabIndex = 0;
    item.appendChild(feEl('div', 'fe-target-name', row.service + '.' + row.capability));
    item.appendChild(feEl('div', 'fe-target-desc', row.desc || ''));
    const tags = feEl('div', 'fe-target-tags');
    tags.appendChild(feTag(flowEditorKindOf(row), flowEditorKindOf(row)));
    tags.appendChild(feTag(row.effect, row.effect));
    if (row.stream) tags.appendChild(feTag('stream', 'stream'));
    if (row.outputSchema) tags.appendChild(feTag('有输出 schema', 'pure'));
    item.appendChild(tags);
    item.onclick = function () { flowEditorAdd(row.service + '.' + row.capability); };
    item.onkeydown = function (event) {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      event.preventDefault();
      flowEditorAdd(row.service + '.' + row.capability);
    };
    list.appendChild(item);
  });
}

function flowEditorAdd(target) {
  const state = FLOW_EDITOR;
  if (!state) return;
  const steps = flowEditorSteps();
  let index = 1;
  let id = 's' + index;
  while (flowEditorStep(id)) {
    index += 1;
    id = 's' + index;
  }
  const step = { id: id, target: target, input: {} };
  const row = flowEditorRow(target);
  if (row && row.stream) step.stream = { mode: 'collect' };
  steps.push(step);
  state.selected = id;
  flowEditorRender();
}

// 定义自身的三个字段：新建的流没有 id 就存不了，所以它必须能在这里改。
function flowEditorDefinitionFields(host) {
  const doc = flowEditorDoc();
  const sec = feEl('div', 'fe-sec');
  sec.appendChild(feEl('h3', '', '定义'));
  const id = feEl('input');
  id.value = doc.id || '';
  id.placeholder = 'flow id';
  id.setAttribute('data-fe-key', 'doc:id');
  id.onchange = function () {
    doc.id = id.value.trim();
    flowEditorTouched();
  };
  sec.appendChild(feFieldRow('id', id, true));
  const version = feEl('input');
  version.value = doc.version || '';
  version.placeholder = '1.0.0';
  version.setAttribute('data-fe-key', 'doc:version');
  version.onchange = function () {
    doc.version = version.value.trim();
    flowEditorTouched();
  };
  sec.appendChild(feFieldRow('version', version));
  const desc = feEl('input');
  desc.value = doc.desc || '';
  desc.setAttribute('data-fe-key', 'doc:desc');
  desc.onchange = function () {
    doc.desc = desc.value;
    flowEditorTouched();
  };
  sec.appendChild(feFieldRow('desc', desc));
  host.appendChild(sec);
}

function flowEditorSearch(value) {
  if (!FLOW_EDITOR) return;
  FLOW_EDITOR.query = value;
  flowEditorRenderCatalog();
}
