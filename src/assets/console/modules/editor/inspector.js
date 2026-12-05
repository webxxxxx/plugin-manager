// 工作流编辑器（#608）：检查器与交互。
//
// 检查器的每个控件都由 schema 决定：string 文本框、integer/number 数字、boolean
// 下拉、array/object JSON 文本域、enum 下拉；必填标 *。条件（when / loop.filter /
// repeat.until）用同一个 JSON 文本域，解析失败不写入并就地报错。

function feFieldRow(label, control, required) {
  const row = feEl('div', 'fe-field');
  if (control && control.setAttribute) {
    control.setAttribute('aria-label', label);
    control.title = label;
  }
  const name = feEl('label', '', label);
  if (required) {
    const star = feEl('span', 'fe-req', '*');
    name.appendChild(star);
  }
  row.appendChild(name);
  const ctl = feEl('div', 'ctl');
  ctl.appendChild(control);
  row.appendChild(ctl);
  return row;
}

function feNote(text) {
  return feEl('p', 'fe-note', text);
}

function flowEditorIssueList(issues, local) {
  const box = feEl('div');
  if (!issues.length) return box;
  issues.forEach(function (issue) {
    const at = flowEditorAttribute(issue);
    const line = feEl('div', 'fe-issue' + (local ? ' local' : ''));
    line.appendChild(feEl('code', '', issue.code));
    const text = feEl('span', '', issue.detail);
    const where = feEl('span', 'where', ' · ' + (at.step ? at.step + '（' + at.how + '）' : at.how) + (issue.path ? ' · ' + issue.path : ''));
    text.appendChild(where);
    line.appendChild(text);
    if (at.step && flowEditorStep(at.step)) {
      const jump = feEl('button', 'ghost small', '定位');
      jump.type = 'button';
      jump.onclick = function () {
        FLOW_EDITOR.selected = at.step;
        flowEditorRender();
      };
      line.appendChild(jump);
    }
    box.appendChild(line);
  });
  return box;
}

function flowEditorRefChip(path, onDrop) {
  const chip = feEl('div', 'fe-ref');
  chip.appendChild(feEl('span', '', path));
  const drop = feEl('button', 'ghost small', '断开');
  drop.type = 'button';
  drop.onclick = onDrop;
  chip.appendChild(drop);
  return chip;
}

// 一个槽的控件：引用显示成 chip，否则按 schema 类型出控件。
function flowEditorInputControl(step, port) {
  const slot = flowEditorSlot(step, port.key, port.whole);
  const key = port.whole ? '' : port.key;
  const wrap = feEl('div');
  const focusKey = 'input:' + step.id + ':' + key + ':' + (port.whole ? '1' : '0');
  if (slot.kind === 'ref') {
    wrap.appendChild(flowEditorRefChip(slot.path, function () {
      flowEditorDisconnect(step.id, key, port.whole);
      flowEditorRender();
    }));
    return wrap;
  }
  const schema = port.schema || {};
  const value = slot.kind === 'empty' ? undefined : slot.value;
  const change = function (raw, kind) { flowEditorSetInput(step.id, key, port.whole, raw, kind); };
  if (schema.enum) {
    const select = feEl('select');
    select.appendChild(feEl('option', '', '（未填）')).value = '';
    schema.enum.forEach(function (option) {
      const item = feEl('option', '', String(option));
      item.value = String(option);
      if (value === option) item.selected = true;
      select.appendChild(item);
    });
    select.onchange = function () { change(select.value, 'enum'); };
    select.setAttribute('data-fe-key', focusKey);
    wrap.appendChild(select);
    return wrap;
  }
  if (schema.type === 'boolean') {
    const select = feEl('select');
    [['', '（未填）'], ['true', 'true'], ['false', 'false']].forEach(function (pair) {
      const item = feEl('option', '', pair[1]);
      item.value = pair[0];
      if (String(value) === pair[0]) item.selected = true;
      select.appendChild(item);
    });
    select.setAttribute('data-fe-key', focusKey);
    select.onchange = function () { change(select.value, 'bool'); };
    wrap.appendChild(select);
    return wrap;
  }
  if (schema.type === 'integer' || schema.type === 'number') {
    const input = feEl('input');
    input.type = 'number';
    input.value = value === undefined ? '' : String(value);
    input.setAttribute('data-fe-key', focusKey);
    input.onchange = function () { change(input.value, 'number'); };
    wrap.appendChild(input);
    return wrap;
  }
  if (schema.type === 'array' || schema.type === 'object') {
    const area = feEl('textarea');
    area.placeholder = schema.type === 'array' ? '[]' : '{}';
    area.value = value === undefined ? '' : JSON.stringify(value, null, 2);
    area.setAttribute('data-fe-key', focusKey);
    area.onchange = function () { change(area.value, 'json'); };
    wrap.appendChild(area);
    return wrap;
  }
  const input = feEl('input');
  input.value = value === undefined ? '' : String(value);
  input.placeholder = schema.type || 'value';
  input.setAttribute('data-fe-key', focusKey);
  input.onchange = function () { change(input.value, 'string'); };
  wrap.appendChild(input);
  return wrap;
}

function flowEditorSetInput(id, key, whole, raw, kind) {
  const step = flowEditorStep(id);
  const state = FLOW_EDITOR;
  if (!step || !state) return;
  let value;
  if (kind === 'json') {
    if (String(raw).trim() === '') value = undefined;
    else {
      try {
        value = JSON.parse(raw);
      } catch (error) {
        toast('JSON 解析失败，没有写入：' + error.message, 'err');
        return;
      }
    }
  } else if (kind === 'number') {
    value = raw === '' ? undefined : Number(raw);
  } else if (kind === 'bool') {
    value = raw === '' ? undefined : raw === 'true';
  } else if (kind === 'enum') {
    value = raw === '' ? undefined : raw;
  } else {
    value = raw;
  }
  step.input = step.input || {};
  if (value === undefined) {
    if (whole) step.input = {};
    else delete step.input[key];
  } else if (whole) {
    step.input = value;
  } else {
    step.input[key] = value;
  }
  flowEditorTouched();
}

function flowEditorGetPath(target, path) {
  const parts = path.split('.');
  let current = target;
  for (let i = 0; i < parts.length; i += 1) {
    if (!current || typeof current !== 'object') return undefined;
    current = current[parts[i]];
  }
  return current;
}

function flowEditorSetPath(target, path, value) {
  const parts = path.split('.');
  let current = target;
  for (let i = 0; i < parts.length - 1; i += 1) {
    current[parts[i]] = current[parts[i]] || {};
    current = current[parts[i]];
  }
  if (value === undefined) delete current[parts[parts.length - 1]];
  else current[parts[parts.length - 1]] = value;
}

// 条件编辑器：when / loop.filter / repeat.until 共用一个 JSON 文本域。
function flowEditorExprRow(step, path) {
  const value = flowEditorGetPath(step, path);
  const area = feEl('textarea');
  area.value = value === undefined ? '' : JSON.stringify(value, null, 2);
  area.placeholder = '未设置';
  area.setAttribute('data-fe-key', 'expr:' + step.id + ':' + path);
  area.onchange = function () { flowEditorSetExpr(step.id, path, area.value); };
  const row = feFieldRow(path.split('.').pop(), area);
  const note = feEl('span', 'fe-note', path === 'when' ? '可用根：/input · /steps/<id> · /const · /run' : (path === 'loop.filter' ? '可用根：/item · /index' : '可用根：/reply · /steps/<id>'));
  row.querySelector('.ctl').appendChild(note);
  return row;
}

function flowEditorSetExpr(id, path, raw) {
  const step = flowEditorStep(id);
  if (!step) return;
  if (String(raw).trim() === '') {
    flowEditorSetPath(step, path, undefined);
    flowEditorRender();
    return;
  }
  if (path.indexOf('loop.') === 0 && !step.loop) {
    toast('先打开 loop 再写 filter', 'err');
    return;
  }
  if (path.indexOf('repeat.') === 0 && !step.repeat) {
    toast('先打开 repeat 再写 until', 'err');
    return;
  }
  try {
    flowEditorSetPath(step, path, JSON.parse(raw));
  } catch (error) {
    toast('表达式没写入：' + error.message, 'err');
    return;
  }
  flowEditorTouched();
}

function flowEditorSetField(id, field, raw) {
  const step = flowEditorStep(id);
  if (!step) return;
  if (field === 'timeout') {
    if (raw === '') delete step.timeout;
    else step.timeout = Number(raw) || 1;
  } else if (field === 'on_error') {
    if (raw === '') delete step.on_error;
    else step.on_error = raw;
  } else if (raw === '' || raw === '0') {
    delete step[field];
  } else {
    step[field] = true;
  }
  flowEditorTouched();
}

function flowEditorSetStream(id, mode) {
  const step = flowEditorStep(id);
  if (!step) return;
  if (!mode) delete step.stream;
  else if (mode === 'collect') step.stream = step.stream && step.stream.mode !== 'fold' ? step.stream : { mode: 'collect', max_events: 4096, max_bytes: 1048576 };
  else step.stream = { mode: 'fold', fold: { acc: { $from: '/acc' }, chunk: { $from: '/chunk' } } };
  flowEditorTouched();
}

function flowEditorSetLoop(id, on) {
  const step = flowEditorStep(id);
  if (!step) return;
  if (!on) delete step.loop;
  else step.loop = { over: { $from: '/input/items' }, max: 100, parallel: 1, max_failures: 0 };
  flowEditorTouched();
}

function flowEditorSetRepeat(id, on) {
  const step = flowEditorStep(id);
  if (!step) return;
  if (!on) delete step.repeat;
  else step.repeat = { max: 3, until: { $from: '/reply/done' } };
  flowEditorTouched();
}

function flowEditorDelete(id) {
  const state = FLOW_EDITOR;
  if (!state) return;
  state.doc.flow.steps = flowEditorSteps().filter(function (step) { return step.id !== id; });
  // 删掉的节点不能再留在别人的 needs 或引用里：悬空边服务端会拒，本地也画不出来。
  flowEditorSteps().forEach(function (step) {
    if ((step.needs || []).indexOf(id) >= 0) {
      step.needs = step.needs.filter(function (need) { return need !== id; });
    }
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
    step.input = dropRefs(step.input || {}) || {};
  });
  state.selected = null;
  flowEditorTouched();
}

function flowEditorRenderInspector() {
  const state = FLOW_EDITOR;
  const host = $('feInspector');
  host.textContent = '';
  const step = state.selected ? flowEditorStep(state.selected) : null;
  if (!step) {
    flowEditorDefinitionFields(host);
    host.appendChild(feEl('p', 'fe-note', '点节点看它的目标事实、参数表单与条件；左侧目录点一行即加节点。flow 节点右上角的「▸ 展开」会切到它自己的连线图。'));
    if (state.checked || state.issues.length || state.lint.length) {
      const sec = feEl('div', 'fe-sec');
      sec.appendChild(feEl('h3', '', '校验结果'));
      sec.appendChild(flowEditorIssueList(state.issues, false));
      sec.appendChild(flowEditorIssueList(state.lint, true));
      host.appendChild(sec);
    }
    return;
  }
  flowEditorDefinitionFields(host);
  const row = flowEditorRow(step.target);
  const facts = feEl('div', 'fe-sec');
  const kv = feEl('dl', 'fe-kv');
  [['目标', step.target], ['类型', flowEditorKindOf(row)], ['effect', (row && row.effect) || '—'], ['stream', row && row.stream ? 'true' : 'false'], ['输出', flowEditorOutputs(step).length + ' 个端口']].forEach(function (pair) {
    kv.appendChild(feEl('dt', '', pair[0]));
    kv.appendChild(feEl('dd', '', pair[1]));
  });
  facts.appendChild(kv);
  if (row && row.kind === 'flow') {
    const open = feEl('button', 'ghost small', '▸ 展开它的连线图');
    open.type = 'button';
    open.onclick = function () { flowEditorExpand(step.id); };
    facts.appendChild(open);
  }
  host.appendChild(facts);

  const form = feEl('div', 'fe-sec');
  const title = feEl('h3', '', '参数');
  title.appendChild(feEl('span', 'fe-form-flag', '由 inputSchema 渲染'));
  form.appendChild(title);
  const ports = flowEditorInputs(step);
  if (!row || !row.inputSchema) {
    form.appendChild(feNote('这个目标没有声明 inputSchema：整个参数是一个整块 JSON，也没有字段级校验。'));
  }
  ports.forEach(function (port) {
    const label = port.whole ? 'input' : port.key;
    form.appendChild(feFieldRow(label, flowEditorInputControl(step, port), port.required));
  });
  flowEditorExtraKeys(step).forEach(function (key) {
    const input = feEl('input');
    input.value = typeof step.input[key] === 'string' ? step.input[key] : JSON.stringify(step.input[key]);
    input.onchange = function () {
      step.input[key] = input.value;
      flowEditorRender();
    };
    const line = feFieldRow(key, input);
    line.querySelector('.ctl').appendChild(feNote('目录里没有这个键（本地校验会标出来）'));
    form.appendChild(line);
  });
  host.appendChild(form);

  const conditions = feEl('div', 'fe-sec');
  conditions.appendChild(feEl('h3', '', '条件'));
  conditions.appendChild(flowEditorExprRow(step, 'when'));
  const gate = feEl('select');
  [['', '否'], ['1', '是（派发前等人审）']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.gate) item.selected = true;
    gate.appendChild(item);
  });
  gate.onchange = function () { flowEditorSetField(step.id, 'gate', gate.value); };
  conditions.appendChild(feFieldRow('gate', gate));
  host.appendChild(conditions);

  const flow = feEl('div', 'fe-sec');
  flow.appendChild(feEl('h3', '', '循环与事件'));
  const loop = feEl('select');
  [['', '无'], ['1', '有']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.loop) item.selected = true;
    loop.appendChild(item);
  });
  loop.onchange = function () { flowEditorSetLoop(step.id, loop.value === '1'); };
  flow.appendChild(feFieldRow('loop', loop));
  if (step.loop) flow.appendChild(flowEditorExprRow(step, 'loop.filter'));
  const repeat = feEl('select');
  [['', '无'], ['1', '有']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.repeat) item.selected = true;
    repeat.appendChild(item);
  });
  repeat.onchange = function () { flowEditorSetRepeat(step.id, repeat.value === '1'); };
  flow.appendChild(feFieldRow('repeat', repeat));
  if (step.repeat) flow.appendChild(flowEditorExprRow(step, 'repeat.until'));
  if (row && row.stream) {
    const stream = feEl('select');
    [['', '省略（只记录事件）'], ['collect', 'collect 成数组'], ['fold', 'fold 成累加值']].forEach(function (pair) {
      const item = feEl('option', '', pair[1]);
      item.value = pair[0];
      const current = step.stream ? (step.stream.mode === 'fold' ? 'fold' : 'collect') : '';
      if (current === pair[0]) item.selected = true;
      stream.appendChild(item);
    });
    stream.onchange = function () { flowEditorSetStream(step.id, stream.value); };
    flow.appendChild(feFieldRow('stream', stream));
  }
  if (step.loop && step.stream) flow.appendChild(feEl('p', 'fe-warn', 'stream 与 loop 不能同用，服务端会报 stream is not supported on a looped step。'));
  if (step.repeat && (step.loop || step.stream || step.cache)) flow.appendChild(feEl('p', 'fe-warn', 'repeat 不能与 loop / stream / cache 同用。'));
  host.appendChild(flow);

  const other = feEl('div', 'fe-sec');
  other.appendChild(feEl('h3', '', '其它'));
  const timeout = feEl('input');
  timeout.type = 'number';
  timeout.value = step.timeout || '';
  timeout.placeholder = '继承';
  timeout.onchange = function () { flowEditorSetField(step.id, 'timeout', timeout.value); };
  other.appendChild(feFieldRow('timeout', timeout));
  const onError = feEl('select');
  [['', 'fail（默认）'], ['continue', 'continue']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((step.on_error || '') === pair[0]) item.selected = true;
    onError.appendChild(item);
  });
  onError.onchange = function () { flowEditorSetField(step.id, 'on_error', onError.value); };
  other.appendChild(feFieldRow('on_error', onError));
  const cache = feEl('select');
  [['', '否'], ['1', '是']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.cache) item.selected = true;
    cache.appendChild(item);
  });
  cache.onchange = function () { flowEditorSetField(step.id, 'cache', cache.value); };
  other.appendChild(feFieldRow('cache', cache));
  if (row && row.effect !== 'read' && step.cache) other.appendChild(feEl('p', 'fe-warn', 'cache 只允许 effect: Read 的目标。'));
  host.appendChild(other);

  const issues = flowEditorStepIssues(step.id);
  if (issues.length) {
    const sec = feEl('div', 'fe-sec');
    sec.appendChild(feEl('h3', '', '这个节点的问题'));
    sec.appendChild(flowEditorIssueList(issues.filter(function (issue) { return issue.code.indexOf('lint.') !== 0; }), false));
    sec.appendChild(flowEditorIssueList(issues.filter(function (issue) { return issue.code.indexOf('lint.') === 0; }), true));
    host.appendChild(sec);
  }
  const needs = feEl('div', 'fe-sec');
  needs.appendChild(feEl('h3', '', 'needs'));
  needs.appendChild(feEl('p', 'fe-note', JSON.stringify(step.needs || [])));
  const remove = feEl('button', 'ghost small', '删除节点');
  remove.type = 'button';
  remove.onclick = function () { flowEditorDelete(step.id); };
  needs.appendChild(remove);
  host.appendChild(needs);
}

function flowEditorNodeClick(event, id) {
  event.stopPropagation();
  const state = FLOW_EDITOR;
  if (!state) return;
  if (state.connect) {
    const message = flowEditorConnect(state.connect.step, state.connect.path, id, null);
    state.connect = null;
    state.lint = flowEditorLint(state.doc);
    flowEditorRender();
    toast(message, 'ok');
    return;
  }
  state.selected = id;
  flowEditorRender();
}

function flowEditorStartConnect(stepId, path) {
  const state = FLOW_EDITOR;
  if (!state) return;
  if (state.connect && state.connect.step === stepId && state.connect.path === path) state.connect = null;
  else state.connect = { step: stepId, path: path };
  flowEditorRender();
}

function flowEditorCanvasClick(event) {
  const state = FLOW_EDITOR;
  if (!state) return;
  if (event.target.id !== 'feCanvas' && event.target.id !== 'feEdges') return;
  state.connect = null;
  state.selected = null;
  flowEditorRender();
}

function flowEditorEnterFlow(service, definition) {
  const state = FLOW_EDITOR;
  state.stack.push({ doc: state.doc, selected: state.selected });
  state.doc = definition;
  state.issues = [];
  state.lint = [];
  state.checked = false;
  state.connect = null;
  state.busy = false;
  state.selected = flowEditorSteps().length ? flowEditorSteps()[0].id : null;
  flowEditorRender();
  toast('进入 ' + service + ' 的内部图：保存是对它自己发一次 PUT', 'ok');
}

// 展开 flow 节点：草稿缓存里有就直接进去，否则读一次定义并缓存。
function flowEditorExpand(nodeId) {
  const state = FLOW_EDITOR;
  const step = flowEditorStep(nodeId);
  if (!state || !step || state.busy) return;
  const service = String(step.target).split('.')[0];
  if (state.drafts[service]) {
    flowEditorEnterFlow(service, state.drafts[service]);
    return;
  }
  state.busy = true;
  flowEditorRender();
  flowEditorFetch(service).then(function (definition) {
    if (!FLOW_EDITOR) return;
    state.drafts[service] = definition;
    flowEditorEnterFlow(service, definition);
  }).catch(function (error) {
    state.busy = false;
    flowEditorRender();
    flowEditorFail('展开失败：' + error.message);
  });
}

function flowEditorBack() {
  const state = FLOW_EDITOR;
  if (!state || !state.stack.length) return;
  // 返回前把子流草稿留在编辑器里：再展开同一条流还能看到刚才的改动。
  state.drafts[state.doc.id] = state.doc;
  const previous = state.stack.pop();
  state.doc = previous.doc;
  state.selected = previous.selected;
  state.issues = [];
  state.lint = [];
  state.checked = false;
  state.connect = null;
  flowEditorRender();
}

function flowEditorValidate() {
  const state = FLOW_EDITOR;
  if (!state || state.busy) return;
  state.busy = true;
  flowEditorRender();
  api('/api/v1/flows/validate', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(state.doc)
  }).then(function (result) {
    state.busy = false;
    state.issues = result.issues || [];
    state.lint = flowEditorLint(state.doc);
    state.checked = true;
    flowEditorRender();
    const total = state.issues.length + state.lint.length;
    toast(total ? '校验：' + state.issues.length + ' 条服务端 + ' + state.lint.length + ' 条本地' : '校验通过', total ? 'err' : 'ok');
  }).catch(function (error) {
    state.busy = false;
    flowEditorRender();
    if (String(error.message) !== '需要登录') flowEditorFail('校验失败：' + error.message);
  });
}

function flowEditorSave() {
  const state = FLOW_EDITOR;
  if (!state || state.busy) return;
  const doc = state.doc;
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(doc.id || '')) {
    flowEditorFail('流 id 只能是小写字母、数字、_ 或 -，1–64 位；先在定义里给它一个 id');
    return;
  }
  state.busy = true;
  $('feError').hidden = true;
  flowEditorRender();
  api('/api/v1/flows/validate', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(doc)
  }).then(function (result) {
    state.issues = result.issues || [];
    state.lint = flowEditorLint(doc);
    state.checked = true;
    if (!result.ok || state.lint.length) {
      state.busy = false;
      flowEditorRender();
      toast('保存前先修掉 ' + (state.issues.length + state.lint.length) + ' 个问题', 'err');
      return false;
    }
    return api('/api/v1/flows/' + encodeURIComponent(doc.id) + '/definition', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(doc)
    }).then(function () { return true; });
  }).then(function (saved) {
    if (saved !== true) return;
    state.busy = false;
    flowEditorRender();
    toast('已保存流定义 ' + doc.id, 'ok');
    if (typeof refreshFlows === 'function') refreshFlows();
  }).catch(function (error) {
    state.busy = false;
    flowEditorRender();
    if (String(error.message) !== '需要登录') flowEditorFail('保存失败：' + error.message);
  });
}
