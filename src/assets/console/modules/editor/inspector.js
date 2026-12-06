// 工作流编辑器（#608/#623）：右侧检查器。
//
// start 看 flow 自身属性，end 看回复配置，step 的每个控件由 inputSchema 决定：
// string 文本框、integer/number 数字、boolean 下拉、array/object JSON 文本域、
// enum 下拉；必填标 *。连线选中后看映射并逐条断开。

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

const FE_ISSUE_KIND = {
  'flow.schema': '字段结构',
  'flow.forbidden': '不允许的字段',
  'flow.steps': '步骤定义',
  'flow.edge': '依赖关系',
  'flow.target': '调用目标',
  'flow.map': '映射',
  'flow.join': '汇合配置',
  'flow.capability': '入口能力',
  'flow.limit': '静态上限',
  'flow.expr': '表达式',
  'flow.loop': '循环配置',
  'flow.trigger': '触发器',
  'flow.notify': '完成通知',
  'lint.required': '缺少必填',
  'lint.unknown': '未知参数',
  'lint.type': '参数类型',
  'lint.enum': '参数取值',
  'lint.ref': '引用',
  'mcp.component': 'MCP 组件',
  'mcp.server_missing': 'MCP server',
  'mcp.server_unknown': 'MCP server',
  'mcp.tools_failed': 'MCP 工具目录',
  'mcp.tool_missing': 'MCP 工具',
  'mcp.tool_unknown': 'MCP 工具',
  'mcp.arguments_missing': 'MCP 参数',
  'mcp.required': 'MCP 参数'
};

function feIssueLabel(issue) {
  const code = String((issue && issue.code) || '');
  if (FE_ISSUE_KIND[code]) return FE_ISSUE_KIND[code];
  if (code.indexOf('lint.') === 0) return '本地校验';
  if (code.indexOf('mcp.') === 0) return 'MCP 工具';
  if (code.indexOf('flow.') === 0) return '服务端校验';
  return '校验';
}

function feQuoted(value) {
  return '「' + value + '」';
}

// 服务端的 detail 是给 CLI / 日志用的英文；编辑器只展示中文摘要。原始英文
// detail 保留在问题的 data-issue-detail 上，排查时仍能拿到，但默认不露出。
function feServerIssueChinese(issue) {
  const detail = String((issue && issue.detail) || '');
  const code = String((issue && issue.code) || '');
  const label = FE_ISSUE_KIND[code] || '校验';
  let match;
  if ((match = /needs cycle: (.+)$/.exec(detail))) return '依赖（needs）形成环：' + match[1];
  if (/needs itself/.test(detail)) return '步骤不能依赖自己';
  if ((match = /step "([^"]+)" needs unknown step "([^"]+)"/.exec(detail))) {
    return '步骤' + feQuoted(match[1]) + '依赖了不存在的步骤' + feQuoted(match[2]);
  }
  if ((match = /step "([^"]+)" lists need "([^"]+)" twice/.exec(detail))) {
    return '步骤' + feQuoted(match[1]) + '的 needs 里重复列了' + feQuoted(match[2]);
  }
  if ((match = /needs "([^"]+)" which is not an ancestor of "([^"]+)"/.exec(detail))) {
    return '步骤' + feQuoted(match[2]) + '引用的' + feQuoted(match[1]) + '不在 needs 的祖先里';
  }
  if ((match = /duplicate step id "([^"]+)"/.exec(detail))) return '步骤 id' + feQuoted(match[1]) + '重复';
  if ((match = /step id "([^"]+)" is invalid/.exec(detail))) {
    return '步骤 id' + feQuoted(match[1]) + '格式不合法（只能小写字母、数字、_ 或 -）';
  }
  if (/flow has no steps/.test(detail)) return '流至少要有一个步骤';
  if ((match = /targets unknown service "([^"]+)"/.exec(detail))) return '调用的服务' + feQuoted(match[1]) + '不存在';
  if ((match = /targets unknown capability "([^"]+)"/.exec(detail))) return '能力' + feQuoted(match[1]) + '不存在';
  if (/targets its own flow/.test(detail)) return '流不能调用自己';
  if ((match = /still targets removed service "([^"]+)"/.exec(detail))) return '目标服务' + feQuoted(match[1]) + '已被移除';
  if ((match = /has (\d+) needs; the limit is (\d+)/.exec(detail))) return 'needs 数量 ' + match[1] + ' 超过上限 ' + match[2];
  if ((match = /capability\.output names unknown step "([^"]+)"/.exec(detail))) {
    return '入口能力的 output 指向不存在的步骤' + feQuoted(match[1]);
  }
  if (/capability\.name is required/.test(detail)) return '入口能力缺少 name';
  if (/capability\.output is required/.test(detail)) return '入口能力缺少 output';
  if (/capability\.effect is required/.test(detail)) return '入口能力缺少 effect（read 或 write）';
  if (/capability\.effect is "([^"]+)"/.test(detail)) return '入口能力的 effect 不合法（只能是 read 或 write）';
  if (/capability\.idempotent is required/.test(detail)) return '入口能力缺少 idempotent（布尔值）';
  if (/capability\.desc is required/.test(detail)) return '入口能力缺少 desc';
  if (/capability\.inputSchema must be an object/.test(detail)) return '入口能力的 inputSchema 必须是对象';
  if (/capability may not use the svc\. prefix/.test(detail)) return '入口能力不能使用 svc. 前缀';
  if (/checkpoint must be a boolean/.test(detail)) return 'flow.checkpoint 必须是布尔值';
  if (/flow\.const must be an object/.test(detail)) return 'flow.const 必须是对象';
  if (/flow\.limits must be an object/.test(detail)) return 'flow.limits 必须是对象';
  if ((match = /unknown flow\.limits field "([^"]+)"/.exec(detail))) return 'flow.limits 里有未知字段' + feQuoted(match[1]);
  if (/steps\[\]\.needs must be an array of step ids/.test(detail)) return 'steps[].needs 必须是步骤 id 数组';
  if (/every step needs a string "id"/.test(detail)) return '每个步骤都必须有字符串 id';
  if (/stream is not supported on a looped step/.test(detail)) return 'loop 与 stream 不能同时使用';
  if (/repeat cannot be combined/.test(detail)) return 'repeat 不能与 loop / stream / cache 同时使用';
  if (/cache cannot be combined with stream/.test(detail)) return 'cache 与 stream 不能同时使用';
  if (/cache is only allowed on read capabilities/.test(detail)) return 'cache 只允许用在 effect 为 read 的能力上';
  if (/cron expression can never fire/.test(detail)) return '触发器 cron 表达式永远不会触发';
  if (/join\.mode is required/.test(detail)) return 'join 缺少 mode';
  if (/join\.count is only valid/.test(detail)) return '当前 join.mode 不接受 count';
  if (/quorum needs an integer join\.count/.test(detail)) return 'quorum 汇合需要整数 join.count';
  if ((match = /quorum count (\d+) must be between 1 and the (\d+) incoming edge/.exec(detail))) {
    return 'quorum 数量 ' + match[1] + ' 必须落在 1 到入边数 ' + match[2] + ' 之间';
  }
  if (/loop must be an object/.test(detail)) return 'loop 必须是对象';
  if (/loop\.max is required/.test(detail)) return 'loop 缺少 max';
  if (/loop\.over is required/.test(detail)) return 'loop 缺少 over';
  if (/repeat must be an object/.test(detail)) return 'repeat 必须是对象';
  if (/repeat\.max is required/.test(detail)) return 'repeat 缺少 max';
  if (/repeat\.until is required/.test(detail)) return 'repeat 缺少 until';
  if (/retry must be an object/.test(detail)) return 'retry 必须是对象';
  if (/join must be an object/.test(detail)) return 'join 必须是对象';
  if (/stream must be an object/.test(detail)) return 'stream 必须是对象';
  if (/stream\.fold must be an object/.test(detail)) return 'stream.fold 必须是对象';
  if (/stream\.fold is only valid/.test(detail)) return '当前 stream.mode 不接受 stream.fold';
  if (/stream\.fold needs/.test(detail)) return 'stream.fold 缺少 acc 或 chunk';
  if (/stream is not supported/.test(detail)) return '当前 step 不支持 stream';
  if (/must be between|must be at most|must be at least/.test(detail)) return '字段取值超出允许范围';
  if (/must be a whole number|must be an integer|must be a number/.test(detail)) return '字段必须是整数';
  if (/must be a boolean/.test(detail)) return '字段必须是布尔值';
  if (/must be a string/.test(detail)) return '字段必须是字符串';
  if (/cannot be empty|must not be empty/.test(detail)) return '字段不能为空';
  if ((match = /unknown (join|loop|repeat|retry|stream|stream\.fold) field "([^"]+)"/.exec(detail))) {
    return '字段' + feQuoted(match[2]) + '不是该配置认识的字段';
  }
  if ((match = /\$([a-z]+) (takes|has|needs|would|inspects|searches)/.exec(detail))) {
    return '表达式' + feQuoted('$' + match[1]) + '的参数或类型不合法';
  }
  if (/is reserved for the lifecycle tool/.test(detail)) return '这个 id 被生命周期工具占用';
  if (/is not unique in this flow/.test(detail)) return '同一个 flow 里出现了重复定义';
  if (/is not readable here/.test(detail)) return '这里读不到这个步骤的输出';
  if (/a step reads its transitive needs/.test(detail)) return '步骤只能读取它 needs 祖先里的输出';
  if (/output must be an object mapping/.test(detail)) {
    return 'output 必须是对象映射；{"$from": ...} 是值/操作符，不能作为根映射';
  }
  if ((match = /has no target, so "([^"]+)" has no meaning/.exec(detail))) {
    return '值节点不能带调用字段' + feQuoted(match[1]) + '（只有 output 有意义）';
  }
  if (/has no target and no output/.test(detail)) return '值节点缺少 output';
  if (/has no target/.test(detail)) return '这个值节点没有 target';
  return '「' + label + '」校验未通过，请检查这个步骤或字段';
}

function feIssueChinese(issue) {
  const code = String((issue && issue.code) || '');
  if (code.indexOf('lint.') === 0) return String((issue && issue.detail) || '');
  // MCP 目录问题的 detail 已经是编辑器写的中文，不再过服务端英文正则。
  if (code.indexOf('mcp.') === 0) return String((issue && issue.detail) || 'MCP 配置不可用');
  return feServerIssueChinese(issue);
}

function feIssueWhere(issue) {
  const at = flowEditorAttribute(issue);
  const parts = [];
  if (at.step) parts.push('步骤 ' + at.step);
  if (issue.flow) parts.push('流 ' + issue.flow);
  if (issue.path) parts.push('位置 ' + issue.path);
  if (!parts.length) parts.push(at.how);
  return ' · ' + parts.join(' · ');
}

function flowEditorIssueList(issues, local, docKey) {
  const box = feEl('div');
  if (!issues.length) return box;
  issues.forEach(function (issue) {
    const at = flowEditorAttribute(issue);
    const line = feEl('div', 'fe-issue' + (local ? ' local' : ''));
    const label = feEl('span', 'fe-issue-kind', feIssueLabel(issue));
    label.title = issue.code || '';
    line.appendChild(label);
    const text = feEl('span', '', feIssueChinese(issue));
    text.appendChild(feEl('span', 'where', feIssueWhere(issue)));
    line.appendChild(text);
    line.title = '错误码：' + (issue.code || '—');
    line.setAttribute('data-issue-detail', issue.detail || '');
    if (at.step && flowEditorStep(docKey, at.step)) {
      if (feDocVisible(docKey)) {
        const jump = feEl('button', 'ghost small', '定位');
        jump.type = 'button';
        jump.onclick = function () {
          FLOW_EDITOR.selection = { kind: 'node', docKey: docKey, id: at.step };
          flowEditorRender();
        };
        line.appendChild(jump);
      } else {
        line.appendChild(feEl('span', 'where', ' · 在收起的子流里'));
      }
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

// 按 schema 类型出一个控件。input 槽和 MCP 工具参数共用这一份，避免两套
// 表单对 string / integer / boolean / array / object / enum 的判断走样。
function feSchemaControl(schema, value, change, focusKey) {
  schema = schema || {};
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
    if (focusKey) select.setAttribute('data-fe-key', focusKey);
    return select;
  }
  if (schema.type === 'boolean') {
    const select = feEl('select');
    [['', '（未填）'], ['true', 'true'], ['false', 'false']].forEach(function (pair) {
      const item = feEl('option', '', pair[1]);
      item.value = pair[0];
      if (String(value) === pair[0]) item.selected = true;
      select.appendChild(item);
    });
    if (focusKey) select.setAttribute('data-fe-key', focusKey);
    select.onchange = function () { change(select.value, 'bool'); };
    return select;
  }
  if (schema.type === 'integer' || schema.type === 'number') {
    const input = feEl('input');
    input.type = 'number';
    input.value = value === undefined ? '' : String(value);
    if (focusKey) input.setAttribute('data-fe-key', focusKey);
    input.onchange = function () { change(input.value, 'number'); };
    return input;
  }
  if (schema.type === 'array' || schema.type === 'object' || schema.properties ||
    schema.oneOf || schema.anyOf || schema.allOf || schema.$ref) {
    const area = feEl('textarea');
    area.placeholder = schema.type === 'array' ? '[]' : '{}';
    area.value = value === undefined ? '' : JSON.stringify(value, null, 2);
    if (focusKey) area.setAttribute('data-fe-key', focusKey);
    area.onchange = function () { change(area.value, 'json'); };
    return area;
  }
  const input = feEl('input');
  input.value = value === undefined ? '' : String(value);
  input.placeholder = schema.type || 'value';
  if (focusKey) input.setAttribute('data-fe-key', focusKey);
  input.onchange = function () { change(input.value, 'string'); };
  return input;
}

// 一个槽的控件：引用显示成 chip，否则按 schema 类型出控件。
function flowEditorInputControl(docKey, step, port) {
  const slot = flowEditorSlot(step, port.key, port.whole);
  const key = port.whole ? '' : port.key;
  const wrap = feEl('div');
  const focusKey = 'input:' + docKey + ':' + step.id + ':' + key + ':' + (port.whole ? '1' : '0');
  if (slot.kind === 'ref') {
    wrap.appendChild(flowEditorRefChip(slot.path, function () {
      flowEditorDisconnectSlot(docKey, step.id, key, port.whole);
    }));
    return wrap;
  }
  const value = slot.kind === 'empty' ? undefined : slot.value;
  const change = function (raw, kind) {
    flowEditorSetInput(docKey, step.id, key, port.whole, raw, kind);
  };
  if (port.whole) {
    const area = feEl('textarea');
    area.placeholder = '{}';
    area.value = value === undefined ? '' : JSON.stringify(value, null, 2);
    area.setAttribute('data-fe-key', focusKey);
    area.onchange = function () { change(area.value, 'json'); };
    wrap.appendChild(area);
    return wrap;
  }
  wrap.appendChild(feSchemaControl(port.schema || {}, value, change, focusKey));
  return wrap;
}

function flowEditorSetInput(docKey, id, key, whole, raw, kind) {
  const step = flowEditorStep(docKey, id);
  if (!step) return;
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
  if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
  if (value === undefined) {
    if (whole) step.input = {};
    else delete step.input[key];
  } else if (whole) {
    step.input = value;
  } else {
    step.input[key] = value;
  }
  flowEditorMarkDirty(docKey);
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

function feNumberInput(value, placeholder) {
  const input = feEl('input');
  input.type = 'number';
  input.value = value === undefined || value === null ? '' : String(value);
  input.placeholder = placeholder || '';
  return input;
}

function flowEditorSetPolicyNumber(docKey, step, path, raw) {
  if (String(raw).trim() === '') flowEditorSetPath(step, path, undefined);
  else flowEditorSetPath(step, path, Number(raw));
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

// 条件编辑器：when / loop.over / loop.filter / repeat.until / stream.fold.* 共用一个 JSON 文本域。
function flowEditorExprRow(docKey, step, path) {
  const value = flowEditorGetPath(step, path);
  const area = feEl('textarea');
  area.value = value === undefined ? '' : JSON.stringify(value, null, 2);
  area.placeholder = '未设置';
  area.setAttribute('data-fe-key', 'expr:' + docKey + ':' + step.id + ':' + path);
  area.onchange = function () { flowEditorSetExpr(docKey, step.id, path, area.value); };
  const row = feFieldRow(path.split('.').pop(), area);
  const noteText = path === 'when'
    ? '可用根：/input · /steps/<id> · /const（/run 只在通知映射里）'
    : (path === 'loop.filter'
      ? '可用根：/item · /index'
      : (path === 'loop.over'
        ? '可用根：/input · /steps/<id> · /const'
        : (path.indexOf('stream.fold.') === 0
          ? '可用根：/acc · /chunk'
          : '可用根：/reply · /steps/<id>')));
  const note = feEl('span', 'fe-note', noteText);
  row.querySelector('.ctl').appendChild(note);
  return row;
}

function flowEditorSetExpr(docKey, id, path, raw) {
  const step = flowEditorStep(docKey, id);
  if (!step) return;
  if (String(raw).trim() === '') {
    flowEditorSetPath(step, path, undefined);
    flowEditorMarkDirty(docKey);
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
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorSetField(docKey, id, field, raw) {
  const step = flowEditorStep(docKey, id);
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
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorSetStream(docKey, id, mode) {
  const step = flowEditorStep(docKey, id);
  if (!step) return;
  if (!mode) delete step.stream;
  else if (mode === 'collect') step.stream = step.stream && step.stream.mode !== 'fold' ? step.stream : { mode: 'collect', max_events: 4096, max_bytes: 1048576 };
  else step.stream = { mode: 'fold', fold: { acc: { $from: '/acc' }, chunk: { $from: '/chunk' } } };
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorSetLoop(docKey, id, on) {
  const step = flowEditorStep(docKey, id);
  if (!step) return;
  if (!on) delete step.loop;
  else step.loop = { over: { $from: '/input/items' }, max: 100, parallel: 1, max_failures: 0 };
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorSetRepeat(docKey, id, on) {
  const step = flowEditorStep(docKey, id);
  if (!step) return;
  if (!on) delete step.repeat;
  else step.repeat = { max: 3, until: { $from: '/reply/done' } };
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorStartInspector(host, docKey) {
  const doc = flowEditorDoc(docKey);
  if (!doc) return;
  doc.flow = doc.flow || {};
  const flow = doc.flow;

  const sec = feEl('div', 'fe-sec');
  sec.appendChild(feEl('h3', '', '流属性'));
  const id = feEl('input');
  id.value = doc.id || '';
  id.placeholder = 'flow id';
  id.setAttribute('data-fe-key', 'doc:' + docKey + ':id');
  const isNewFlow = docKey === '$new';
  if (!isNewFlow) {
    id.disabled = true;
    id.title = '已有流不能在这里改名';
  }
  id.onchange = function () {
    doc.id = id.value.trim();
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  sec.appendChild(feFieldRow('id', id, true));
  if (!isNewFlow) sec.appendChild(feNote('已有流不能在这里改 id；改名需要显式迁移，不能靠保存另写一份。'));
  const version = feEl('input');
  version.value = doc.version || '';
  version.placeholder = '1.0.0';
  version.setAttribute('data-fe-key', 'doc:' + docKey + ':version');
  version.onchange = function () {
    doc.version = version.value.trim();
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  sec.appendChild(feFieldRow('version', version));
  const desc = feEl('input');
  desc.value = doc.desc || '';
  desc.setAttribute('data-fe-key', 'doc:' + docKey + ':desc');
  desc.onchange = function () {
    doc.desc = desc.value;
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  sec.appendChild(feFieldRow('desc', desc));
  host.appendChild(sec);

  const consts = feEl('div', 'fe-sec');
  const heading = feEl('h3', '', '常量');
  heading.appendChild(feEl('span', 'fe-form-flag', '/const'));
  consts.appendChild(heading);
  const area = feEl('textarea');
  area.className = 'fe-json';
  area.value = JSON.stringify(flow.const || {}, null, 2);
  area.setAttribute('data-fe-key', 'const:' + docKey);
  area.onchange = function () {
    let parsed;
    try {
      parsed = JSON.parse(area.value || '{}');
    } catch (error) {
      toast('常量 JSON 解析失败：' + error.message, 'err');
      return;
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      toast('常量必须是一个对象', 'err');
      return;
    }
    if (Object.keys(parsed).length) flow.const = parsed;
    else delete flow.const;
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  consts.appendChild(area);
  consts.appendChild(feNote('整个定义共享的只读值，step 里用 {"$from": "/const/键"} 引用。'));
  host.appendChild(consts);

  const meta = feEl('div', 'fe-sec');
  meta.appendChild(feEl('h3', '', '触发与限制'));
  const triggers = Array.isArray(flow.triggers) ? flow.triggers : [];
  const triggerBox = feEl('div', 'fe-chips');
  if (!triggers.length) {
    triggerBox.appendChild(feEl('span', 'fe-note', '没有声明触发器：只能手动运行。'));
  } else {
    triggers.forEach(function (trigger) {
      const chip = feEl('span', 'fe-chip', (trigger.id || 'trigger') + ' · ' + (trigger.kind || (trigger.expr ? 'cron' : 'interval')));
      chip.title = JSON.stringify(trigger);
      triggerBox.appendChild(chip);
    });
  }
  meta.appendChild(triggerBox);
  const facts = feEl('dl', 'fe-kv');
  [['checkpoint', flow.checkpoint === undefined ? '继承全局' : String(flow.checkpoint)],
    ['limits', flow.limits ? JSON.stringify(flow.limits) : '继承全局'],
    ['on_complete', flow.on_complete ? '已配置' : '—'],
    ['on_error', flow.on_error ? '已配置' : '—']].forEach(function (pair) {
    facts.appendChild(feEl('dt', '', pair[0]));
    facts.appendChild(feEl('dd', '', pair[1]));
  });
  meta.appendChild(facts);
  meta.appendChild(feNote('触发器在编排页编辑；这里显示的是当前定义里的声明。'));
  host.appendChild(meta);

  if (flow.capability) {
    const cap = feEl('div', 'fe-sec');
    cap.appendChild(feEl('h3', '', '入口 capability'));
    const capName = feEl('input');
    capName.value = flow.capability.name || '';
    capName.onchange = function () {
      flow.capability.name = capName.value.trim();
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    };
    cap.appendChild(feFlowFieldWithIssues('name', capName, docKey, 'name'));
    const capDesc = feEl('input');
    capDesc.value = flow.capability.desc || '';
    capDesc.onchange = function () {
      if (capDesc.value.trim() === '') delete flow.capability.desc;
      else flow.capability.desc = capDesc.value;
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    };
    cap.appendChild(feFlowFieldWithIssues('desc', capDesc, docKey, 'desc'));
    const capEffect = feEl('select');
    [['read', 'read'], ['write', 'write']].forEach(function (pair) {
      const item = feEl('option', '', pair[1]);
      item.value = pair[0];
      if ((flow.capability.effect || 'read') === pair[0]) item.selected = true;
      capEffect.appendChild(item);
    });
    capEffect.onchange = function () {
      flow.capability.effect = capEffect.value;
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    };
    cap.appendChild(feFlowFieldWithIssues('effect', capEffect, docKey, 'effect'));
    const capIdem = feEl('select');
    [['true', 'true'], ['false', 'false']].forEach(function (pair) {
      const item = feEl('option', '', pair[1]);
      item.value = pair[0];
      if (!!flow.capability.idempotent === (pair[0] === 'true')) item.selected = true;
      capIdem.appendChild(item);
    });
    capIdem.onchange = function () {
      flow.capability.idempotent = capIdem.value === 'true';
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    };
    cap.appendChild(feFlowFieldWithIssues('idempotent', capIdem, docKey, 'idempotent'));
    const capSteps = flowEditorSteps(docKey);
    const capOutput = feEl('select');
    const blankOutput = feEl('option', '', '（必须选择一个 step）');
    blankOutput.value = '';
    capOutput.appendChild(blankOutput);
    capSteps.forEach(function (item) {
      const option = feEl('option', '', item.id + (item.target ? ' · ' + item.target : ' · 值节点'));
      option.value = item.id;
      if (flow.capability.output === item.id) option.selected = true;
      capOutput.appendChild(option);
    });
    capOutput.onchange = function () {
      if (capOutput.value) flow.capability.output = capOutput.value;
      else delete flow.capability.output;
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    };
    cap.appendChild(feFlowFieldWithIssues('output', capOutput, docKey, 'output'));
    [['inputSchema', '输入 schema'], ['outputSchema', '输出 schema']].forEach(function (pair) {
      const area = feEl('textarea');
      area.className = 'fe-json';
      area.value = flow.capability[pair[0]] === undefined ? '' : JSON.stringify(flow.capability[pair[0]], null, 2);
      area.placeholder = '省略表示不声明';
      area.onchange = function () {
        if (String(area.value).trim() === '') {
          delete flow.capability[pair[0]];
        } else {
          try {
            flow.capability[pair[0]] = JSON.parse(area.value);
          } catch (error) {
            toast(pair[1] + '没写入：' + error.message, 'err');
            return;
          }
        }
        flowEditorMarkDirty(docKey);
        flowEditorTouched();
      };
      cap.appendChild(feFlowFieldWithIssues(pair[0], area, docKey, pair[0]));
    });
    cap.appendChild(feNote('output 必填；input/outputSchema 会进 flow.targets 的入口能力。'));
    const removeCap = feEl('button', 'ghost small danger', '删除入口能力');
    removeCap.type = 'button';
    removeCap.onclick = function () {
      confirmAction({
        title: '删除入口能力',
        message: '删除后这份流只能被触发器或手动启动，不能再被 tools/call 调用。',
        confirmLabel: '删除'
      }).then(function (ok) {
        if (!ok) return;
        delete flow.capability;
        flowEditorMarkDirty(docKey);
        flowEditorTouched();
      });
    };
    cap.appendChild(removeCap);
    host.appendChild(cap);
  } else {
    const cap = feEl('div', 'fe-sec');
    cap.appendChild(feEl('h3', '', '入口 capability'));
    const add = feEl('button', 'ghost small', '添加入口能力');
    add.type = 'button';
    add.onclick = function () {
      const steps = flowEditorSteps(docKey);
      const sinks = FlowModel.buildView(doc, FLOW_EDITOR.targets).sinks;
      const output = sinks[sinks.length - 1] || (steps[steps.length - 1] && steps[steps.length - 1].id) || '';
      if (!output) {
        toast('先加一个 step 再添加入口能力：output 必填', 'err');
        return;
      }
      flow.capability = {
        name: 'run',
        desc: '',
        output: output,
        effect: 'read',
        idempotent: true,
        inputSchema: { type: 'object', properties: {} }
      };
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    };
    cap.appendChild(add);
    cap.appendChild(feNote('没有入口能力时，这条流只能被触发器或手动启动。'));
    host.appendChild(cap);
  }

  const links = feEnsureLinks(docKey);
  const starts = Object.keys(links.start).filter(function (id) { return !!flowEditorStep(docKey, id); });
  const startSec = feEl('div', 'fe-sec');
  startSec.appendChild(feEl('h3', '', '起点连接'));
  const startBox = feEl('div', 'fe-chips');
  if (!starts.length) startBox.appendChild(feEl('span', 'fe-note', '还没有 step 连到 start；新节点默认不连线。'));
  else starts.forEach(function (id) { startBox.appendChild(feEl('span', 'fe-chip', id)); });
  startSec.appendChild(startBox);
  startSec.appendChild(feNote('从 start 右侧端口拖到 step 建立连接；step 已经有上游 step 时不能再连 start。'));
  host.appendChild(startSec);

  flowEditorDocIssues(host, docKey);
}

function flowEditorEndInspector(host, docKey) {
  const doc = flowEditorDoc(docKey);
  if (!doc) return;
  const flow = doc.flow || {};
  const steps = flowEditorSteps(docKey);
  const sec = feEl('div', 'fe-sec');
  sec.appendChild(feEl('h3', '', '结束'));
  sec.appendChild(feNote('end 只收束你手动连到它上面的 step。step 已经有下游 step 时不能再连 end。'));
  if (flow.capability) {
    const output = feEl('select');
    const blank = feEl('option', '', '（未指定）');
    blank.value = '';
    output.appendChild(blank);
    steps.forEach(function (step) {
      const item = feEl('option', '', step.id + ' · ' + step.target);
      item.value = step.id;
      if (flow.capability.output === step.id) item.selected = true;
      output.appendChild(item);
    });
    output.setAttribute('data-fe-key', 'capability-output:' + docKey);
    output.onchange = function () {
      if (output.value) flow.capability.output = output.value;
      else delete flow.capability.output;
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    };
    sec.appendChild(feFieldRow('reply step', output));
  } else {
    sec.appendChild(feNote('这条流没有声明 flow.capability：它只能作为普通 flow 被触发，回复取最后一个 step 的输出。'));
  }
  const links = feEnsureLinks(docKey);
  const ends = Object.keys(links.end).filter(function (id) { return !!flowEditorStep(docKey, id); });
  const box = feEl('div', 'fe-chips');
  if (!ends.length) box.appendChild(feEl('span', 'fe-note', '还没有 step 连到 end。'));
  else ends.forEach(function (id) { box.appendChild(feEl('span', 'fe-chip', id)); });
  sec.appendChild(box);
  sec.appendChild(feNote('从 step 右侧端口拖到 end 建立连接；没有下游 step 的节点必须连到 end 才能通过校验。'));
  host.appendChild(sec);

  if (flow.on_complete || flow.on_error) {
    const notify = feEl('div', 'fe-sec');
    notify.appendChild(feEl('h3', '', '完成通知'));
    ['on_complete', 'on_error'].forEach(function (name) {
      if (!flow[name]) return;
      const pre = feEl('pre', 'fe-json-view', JSON.stringify(flow[name], null, 2));
      const row = feEl('div', 'fe-kv-block');
      row.appendChild(feEl('strong', '', name));
      row.appendChild(pre);
      notify.appendChild(row);
    });
    host.appendChild(notify);
  }

  flowEditorDocIssues(host, docKey);
}

function flowEditorOutputSection(docKey, step) {
  const outputSec = feEl('div', 'fe-sec');
  outputSec.appendChild(feEl('h3', '', '输出映射（output）'));
  const outputArea = feEl('textarea');
  outputArea.className = 'fe-json';
  outputArea.value = step.output === undefined ? '' : JSON.stringify(step.output, null, 2);
  outputArea.placeholder = '省略表示原样返回 /reply；可写字段映射或表达式';
  outputArea.onchange = function () {
    if (String(outputArea.value).trim() === '') {
      delete step.output;
    } else {
      try {
        step.output = JSON.parse(outputArea.value);
      } catch (error) {
        toast('输出映射没写入：' + error.message, 'err');
        return;
      }
    }
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  outputSec.appendChild(feFieldWithIssues('output', outputArea, false, docKey, step, 'output'));
  outputSec.appendChild(feNote('output 必须是对象映射（如 {"value": {"$from": "/input"}}）；裸 {"$from": ...} 是值/操作符，不能作为根映射。有映射时下游字段按它推导。'));
  return outputSec;
}

function flowEditorNeedsSection(docKey, step) {
  const needs = feEl('div', 'fe-sec');
  needs.appendChild(feEl('h3', '', 'needs'));
  const chips = feEl('div', 'fe-chips');
  if (!(step.needs || []).length) chips.appendChild(feEl('span', 'fe-note', '没有上游依赖，start 直接连到它。'));
  (step.needs || []).forEach(function (need) {
    const chip = feEl('span', 'fe-chip');
    chip.appendChild(feEl('span', '', need));
    const drop = feEl('button', 'fe-chip-x', '×');
    drop.type = 'button';
    drop.title = '断开对 ' + need + ' 的依赖';
    drop.onclick = function () {
      const hasRef = flowEditorRefs(step).some(function (ref) { return flowEditorRefStep(ref.path) === need; });
      flowEditorDeleteEdge(docKey, hasRef ? 'ref' : 'needs', need, step.id);
    };
    chip.appendChild(drop);
    chips.appendChild(chip);
  });
  needs.appendChild(chips);
  return needs;
}

function flowEditorMcpArguments(step) {
  const input = step.input && typeof step.input === 'object' && !Array.isArray(step.input)
    ? step.input
    : {};
  return input.arguments && typeof input.arguments === 'object' && !Array.isArray(input.arguments)
    ? input.arguments
    : {};
}

function flowEditorMcpSetArg(docKey, step, key, raw, kind) {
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
  if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
  const args = flowEditorMcpArguments(step);
  if (value === undefined) delete args[key];
  else args[key] = value;
  step.input.arguments = args;
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorMcpSetArgumentsJson(docKey, step, raw) {
  if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
  if (String(raw).trim() === '') {
    step.input.arguments = {};
  } else {
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch (error) {
      toast('arguments JSON 解析失败，没有写入：' + error.message, 'err');
      return;
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      toast('arguments 必须是一个对象', 'err');
      return;
    }
    step.input.arguments = parsed;
  }
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorMcpSelectServer(docKey, step, name) {
  if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
  if (name) step.input.server = name;
  else delete step.input.server;
  delete step.input.tool;
  delete step.input.arguments;
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
  if (name) flowEditorMcpLoadTools(name, false, true);
}

function flowEditorMcpSelectTool(docKey, step, name) {
  if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
  if (name) step.input.tool = name;
  else delete step.input.tool;
  // 换工具后旧参数很可能不再匹配新 schema，保留会悄悄发出错误参数。
  step.input.arguments = {};
  flowEditorMarkDirty(docKey);
  flowEditorTouched();
}

function flowEditorMcpArgControl(docKey, step, key, schema) {
  const wrap = feEl('div');
  const args = flowEditorMcpArguments(step);
  const value = args[key];
  if (value && typeof value === 'object' && typeof value.$from === 'string') {
    wrap.appendChild(flowEditorRefChip(value.$from, function () {
      if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
      const next = flowEditorMcpArguments(step);
      delete next[key];
      step.input.arguments = next;
      flowEditorMarkDirty(docKey);
      flowEditorTouched();
    }));
    return wrap;
  }
  wrap.appendChild(feSchemaControl(schema || {}, value, function (raw, kind) {
    flowEditorMcpSetArg(docKey, step, key, raw, kind);
  }, 'mcp:' + docKey + ':' + step.id + ':' + key));
  return wrap;
}

function flowEditorMcpForm(docKey, step) {
  const sec = feEl('div', 'fe-sec');
  const title = feEl('h3', '', 'MCP 工具');
  title.appendChild(feEl('span', 'fe-form-flag', 'server + 工具 schema'));
  sec.appendChild(title);
  const mcp = flowEditorMcp();
  const input = step.input && typeof step.input === 'object' && !Array.isArray(step.input)
    ? step.input
    : {};
  if (!mcp || mcp.status === 'idle' || mcp.status === 'loading') {
    sec.appendChild(feNote('读取 MCP server 目录…'));
  } else if (mcp.status === 'error') {
    sec.appendChild(feEl('p', 'fe-field-error', mcp.error));
    const retry = feEl('button', 'ghost small', '重试');
    retry.type = 'button';
    retry.onclick = function () { flowEditorMcpLoadServers(true); };
    sec.appendChild(retry);
    const settings = feEl('button', 'ghost small', '去设置 → 系统组件配置');
    settings.type = 'button';
    settings.onclick = flowEditorOpenMcpSettings;
    sec.appendChild(settings);
  } else if (!mcp.servers.length) {
    sec.appendChild(feNote('还没有配置 MCP server；去设置 → 系统组件配置 添加一个。'));
    const settings = feEl('button', 'ghost small', '去设置 → 系统组件配置');
    settings.type = 'button';
    settings.onclick = flowEditorOpenMcpSettings;
    sec.appendChild(settings);
  }

  const servers = mcp && Array.isArray(mcp.servers) ? mcp.servers : [];
  const serverSelect = feEl('select');
  serverSelect.appendChild(feEl('option', '', '（选择 server）')).value = '';
  servers.forEach(function (server) {
    const item = feEl('option', '', server.name + (flowEditorMcpTransport(server) ? ' · ' + flowEditorMcpTransport(server) : ''));
    item.value = server.name;
    if (input.server === server.name) item.selected = true;
    serverSelect.appendChild(item);
  });
  if (typeof input.server === 'string' && input.server && !servers.some(function (server) { return server.name === input.server; })) {
    const item = feEl('option', '', input.server + '（不在当前目录）');
    item.value = input.server;
    item.selected = true;
    serverSelect.appendChild(item);
  }
  serverSelect.disabled = !mcp || mcp.status !== 'ready' || !servers.length;
  serverSelect.value = typeof input.server === 'string' ? input.server : '';
  serverSelect.onchange = function () { flowEditorMcpSelectServer(docKey, step, serverSelect.value); };
  sec.appendChild(feFieldWithIssues('server', serverSelect, true, docKey, step, 'input/server'));

  const toolsState = typeof input.server === 'string' && input.server ? flowEditorMcpToolState(input.server) : null;
  // 打开已有 flow 时 server 目录可能比节点先到；这里补一次工具清单请求，
  // 否则检查器会停在“读取工具清单…”而没有字段。
  if (mcp && mcp.status === 'ready' && FLOW_EDITOR && !FLOW_EDITOR.busy &&
    input.server && flowEditorMcpServer(input.server) && !toolsState) {
    flowEditorMcpLoadTools(input.server, false, true);
  }
  const toolSelect = feEl('select');
  toolSelect.appendChild(feEl('option', '', '（选择工具）')).value = '';
  if (!input.server) {
    const item = feEl('option', '', '先选择 server');
    item.value = '';
    toolSelect.appendChild(item);
  } else if (!toolsState || toolsState.status === 'loading') {
    const item = feEl('option', '', '读取工具清单…');
    item.value = '';
    toolSelect.appendChild(item);
  } else if (toolsState.status === 'error') {
    const item = feEl('option', '', '工具清单读取失败');
    item.value = '';
    toolSelect.appendChild(item);
  } else {
    toolsState.tools.forEach(function (tool) {
      const item = feEl('option', '', tool.name + (tool.desc ? ' · ' + tool.desc : ''));
      item.value = tool.name;
      if (input.tool === tool.name) item.selected = true;
      toolSelect.appendChild(item);
    });
    if (typeof input.tool === 'string' && input.tool && !flowEditorMcpTool(input.server, input.tool)) {
      const item = feEl('option', '', input.tool + '（不在当前清单）');
      item.value = input.tool;
      item.selected = true;
      toolSelect.appendChild(item);
    }
  }
  toolSelect.disabled = !mcp || mcp.status !== 'ready' || !input.server || !toolsState || toolsState.status !== 'ready';
  toolSelect.value = typeof input.tool === 'string' ? input.tool : '';
  toolSelect.onchange = function () { flowEditorMcpSelectTool(docKey, step, toolSelect.value); };
  const toolRow = feFieldWithIssues('tool', toolSelect, true, docKey, step, 'input/tool');
  if (input.server) {
    const refresh = feEl('button', 'ghost small', '刷新工具');
    refresh.type = 'button';
    refresh.onclick = function () { flowEditorMcpLoadTools(input.server, true, true); };
    toolRow.querySelector('.ctl').appendChild(refresh);
  }
  sec.appendChild(toolRow);

  if (!input.server) {
    sec.appendChild(feNote('选择 server 与工具后，arguments 按工具的 inputSchema 生成。'));
  } else if (!toolsState || toolsState.status === 'loading') {
    sec.appendChild(feNote('读取工具清单…'));
  } else if (toolsState.status === 'error') {
    sec.appendChild(feEl('p', 'fe-field-error', toolsState.error));
    const retry = feEl('button', 'ghost small', '重新取工具');
    retry.type = 'button';
    retry.onclick = function () { flowEditorMcpLoadTools(input.server, true, true); };
    sec.appendChild(retry);
    const settings = feEl('button', 'ghost small', '去设置 → 系统组件配置');
    settings.type = 'button';
    settings.onclick = flowEditorOpenMcpSettings;
    sec.appendChild(settings);
  } else if (!toolsState.tools.length) {
    sec.appendChild(feNote('这个 server 没有暴露工具（tools 为空）。'));
  } else if (!input.tool) {
    sec.appendChild(feNote('还没有选择工具。'));
  } else {
    const tool = flowEditorMcpTool(input.server, input.tool);
    if (!tool) {
      sec.appendChild(feEl('p', 'fe-field-error', '工具 "' + input.tool + '" 不在当前工具清单里。'));
    } else {
      const schema = flowEditorMcpToolSchema(tool);
      const wholeRef = input.arguments && typeof input.arguments === 'object' &&
        typeof input.arguments.$from === 'string';
      if (wholeRef) {
        // 画布可以把整个 arguments 接到一个上游输出；这时不要再渲染字段，
        // 否则空字段看起来像“没填”，写入时还会覆盖整块引用。
        const row = feFieldRow('arguments', flowEditorRefChip(input.arguments.$from, function () {
          if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
          step.input.arguments = {};
          flowEditorMarkDirty(docKey);
          flowEditorTouched();
        }));
        sec.appendChild(row);
        sec.appendChild(feNote('arguments 整块来自上游引用；断开后才会按工具 schema 生成字段。'));
      } else if (!schema) {
        const reason = tool.inputSchema
          ? '工具的 inputSchema 没有可渲染的 properties'
          : '工具没有声明 inputSchema';
        sec.appendChild(feNote(reason + '：arguments 退回原始 JSON 文本域。'));
        const area = feEl('textarea');
        area.value = JSON.stringify(flowEditorMcpArguments(step), null, 2);
        area.setAttribute('data-fe-key', 'mcp:' + docKey + ':' + step.id + ':arguments');
        area.onchange = function () { flowEditorMcpSetArgumentsJson(docKey, step, area.value); };
        const row = feFieldWithIssues('arguments', area, true, docKey, step, 'input/arguments');
        sec.appendChild(row);
      } else {
        const required = Array.isArray(schema.required) ? schema.required : [];
        Object.keys(schema.properties).forEach(function (key) {
          const prop = schema.properties[key] || {};
          const isRequired = required.indexOf(key) >= 0;
          const control = flowEditorMcpArgControl(docKey, step, key, prop);
          if (prop.description) control.appendChild(feNote(prop.description));
          const row = feFieldRow(key, control, isRequired);
          const ctl = row.querySelector('.ctl');
          flowEditorFieldIssues(docKey, step, 'input/arguments/' + key).forEach(function (issue) {
            ctl.appendChild(feEl('p', 'fe-field-error', feIssueChinese(issue)));
          });
          sec.appendChild(row);
        });
        sec.appendChild(feNote('参数按工具 inputSchema 生成；嵌套对象/数组仍用 JSON 文本域。'));
      }
    }
  }

  const timeout = feNumberInput(input.timeout_ms, '可选，毫秒');
  timeout.onchange = function () {
    if (!step.input || typeof step.input !== 'object' || Array.isArray(step.input)) step.input = {};
    if (timeout.value === '') delete step.input.timeout_ms;
    else step.input.timeout_ms = Number(timeout.value);
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  sec.appendChild(feFieldWithIssues('timeout_ms', timeout, false, docKey, step, 'input/timeout_ms'));
  return sec;
}

function flowEditorStepInspector(host, docKey, step) {
  const row = flowEditorRow(step.target);
  const facts = feEl('div', 'fe-sec');
  facts.appendChild(feEl('h3', '', '节点 ' + step.id));
  const kv = feEl('dl', 'fe-kv');
  [['目标', step.target || '值节点'], ['类型', step.target ? flowEditorKindOf(row) : '值节点'],
    ['effect', (row && row.effect) || '—'],
    ['stream', row && row.stream ? 'true' : 'false'], ['输出', flowEditorOutputs(step).length + ' 个字段']].forEach(function (pair) {
    kv.appendChild(feEl('dt', '', pair[0]));
    kv.appendChild(feEl('dd', '', pair[1]));
  });
  facts.appendChild(kv);
  const actions = feEl('div', 'fe-node-actions');
  const copy = feEl('button', 'ghost small', '复制节点');
  copy.type = 'button';
  copy.onclick = function () { flowEditorCopyStep(docKey, step.id); };
  actions.appendChild(copy);
  if (row && row.kind === 'flow') {
    const expanded = flowEditorExpandedChild(docKey, step.id);
    const open = feEl('button', 'ghost small', expanded ? '折叠子流' : '展开子流');
    open.type = 'button';
    open.onclick = function () {
      if (expanded) flowEditorCollapse(docKey, step.id);
      else flowEditorExpand(docKey, step.id);
    };
    actions.appendChild(open);
  }
  const remove = feEl('button', 'ghost small danger', '删除节点');
  remove.type = 'button';
  remove.onclick = function () { flowEditorDeleteStep(docKey, step.id); };
  actions.appendChild(remove);
  facts.appendChild(actions);
  if (row && row.desc) facts.appendChild(feNote(row.desc));
  host.appendChild(facts);

  if (!step.target) {
    host.appendChild(feNote('值节点：没有 target，只求值 output，不派发调用。'));
    const forbidden = ['input', 'timeout', 'stream', 'retry', 'gate', 'repeat', 'loop', 'cache']
      .filter(function (field) { return step[field] !== undefined; });
    if (forbidden.length) {
      const warn = feEl('div', 'fe-sec');
      warn.appendChild(feEl('h3', '', '值节点不能带调用字段'));
      warn.appendChild(feNote('这些字段只对调用步骤有意义：' + forbidden.join(' / ')));
      flowEditorFieldIssues(docKey, step, 'input').forEach(function (issue) {
        warn.appendChild(feEl('p', 'fe-field-error', feIssueChinese(issue)));
      });
      const clean = feEl('button', 'ghost small danger', '清理调用字段');
      clean.type = 'button';
      clean.onclick = function () {
        forbidden.forEach(function (field) { delete step[field]; });
        flowEditorMarkDirty(docKey);
        flowEditorTouched();
      };
      warn.appendChild(clean);
      host.appendChild(warn);
    }
    host.appendChild(flowEditorOutputSection(docKey, step));
    host.appendChild(flowEditorNeedsSection(docKey, step));
    return;
  }

  if (step.target === 'mcp.call') {
    host.appendChild(flowEditorMcpForm(docKey, step));
  } else {
    const form = feEl('div', 'fe-sec');
    const title = feEl('h3', '', '参数');
    title.appendChild(feEl('span', 'fe-form-flag', '由 inputSchema 渲染'));
    form.appendChild(title);
    if (!row || !row.inputSchema) form.appendChild(feNote('这个目标没有声明 inputSchema：整个参数是一个整块 JSON，也没有字段级校验。'));
    flowEditorInputs(step).forEach(function (port) {
      const label = port.whole ? 'input' : port.key;
      form.appendChild(feFieldRow(label, flowEditorInputControl(docKey, step, port), port.required));
    });
    flowEditorExtraKeys(step).forEach(function (key) {
      const input = feEl('input');
      input.value = typeof step.input[key] === 'string' ? step.input[key] : JSON.stringify(step.input[key]);
      input.onchange = function () {
        step.input[key] = input.value;
        flowEditorMarkDirty(docKey);
        flowEditorRender();
      };
      const line = feFieldRow(key, input);
      line.querySelector('.ctl').appendChild(feNote('目录里没有这个键（本地校验会标出来）'));
      form.appendChild(line);
    });
    host.appendChild(form);
  }

  const conditions = feEl('div', 'fe-sec');
  conditions.appendChild(feEl('h3', '', '条件'));
  conditions.appendChild(flowEditorExprRow(docKey, step, 'when'));
  const gate = feEl('select');
  [['', '否'], ['1', '是（派发前等人审）']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.gate) item.selected = true;
    gate.appendChild(item);
  });
  gate.onchange = function () { flowEditorSetField(docKey, step.id, 'gate', gate.value); };
  conditions.appendChild(feFieldRow('gate', gate));
  host.appendChild(conditions);

  const joinSec = feEl('div', 'fe-sec');
  joinSec.appendChild(feEl('h3', '', '汇合（join）'));
  const joinMode = feEl('select');
  [
    ['all_success', '全部成功（默认）'],
    ['any_success', '至少一个成功'],
    ['quorum', '达到数量（quorum）'],
    ['best_effort', '全部落定（含失败）'],
    ['no_failure', '全部成功或跳过（no_failure）']
  ].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if (((step.join && step.join.mode) || 'all_success') === pair[0]) item.selected = true;
    joinMode.appendChild(item);
  });
  joinMode.onchange = function () {
    if (joinMode.value === 'all_success') {
      delete step.join;
    } else {
      step.join = { mode: joinMode.value };
      if (joinMode.value === 'quorum') {
        step.join.count = Math.max(1, (step.needs || []).length);
      }
    }
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  joinSec.appendChild(feFieldWithIssues('mode', joinMode, false, docKey, step, 'join/mode'));
  if (step.join && step.join.mode === 'quorum') {
    const count = feNumberInput(step.join.count, '1..needs.length');
    count.min = '1';
    count.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'join.count', count.value); };
    joinSec.appendChild(feFieldWithIssues('count', count, true, docKey, step, 'join/count'));
  }
  joinSec.appendChild(feNote('屏障 join：等全部前驱 settle 后按 mode 决定准入；no_failure 只接受 succeeded / skipped。'));
  host.appendChild(joinSec);

  const retrySec = feEl('div', 'fe-sec');
  retrySec.appendChild(feEl('h3', '', '重试（retry）'));
  const retry = step.retry && typeof step.retry === 'object' ? step.retry : {};
  const retryAttempts = feNumberInput(retry.attempts, '1..10');
  retryAttempts.onchange = function () {
    const next = Object.assign({}, step.retry || {});
    if (retryAttempts.value === '') delete next.attempts;
    else next.attempts = Number(retryAttempts.value);
    if (next.attempts === undefined && next.backoff_ms === undefined) delete step.retry;
    else step.retry = next;
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  retrySec.appendChild(feFieldWithIssues('attempts', retryAttempts, false, docKey, step, 'retry/attempts'));
  const retryBackoff = feNumberInput(retry.backoff_ms, '0..30000 ms');
  retryBackoff.onchange = function () {
    const next = Object.assign({}, step.retry || {});
    if (retryBackoff.value === '') delete next.backoff_ms;
    else next.backoff_ms = Number(retryBackoff.value);
    if (next.attempts === undefined && next.backoff_ms === undefined) delete step.retry;
    else step.retry = next;
    flowEditorMarkDirty(docKey);
    flowEditorTouched();
  };
  retrySec.appendChild(feFieldWithIssues('backoff_ms', retryBackoff, false, docKey, step, 'retry/backoff_ms'));
  retrySec.appendChild(feNote('单步覆盖；失败类别仍决定是否可重试，全局 retry 键提供默认值。'));
  host.appendChild(retrySec);

  host.appendChild(flowEditorOutputSection(docKey, step));

  const flowSec = feEl('div', 'fe-sec');
  flowSec.appendChild(feEl('h3', '', '循环与事件'));
  const loop = feEl('select');
  [['', '无'], ['1', '有']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.loop) item.selected = true;
    loop.appendChild(item);
  });
  loop.onchange = function () { flowEditorSetLoop(docKey, step.id, loop.value === '1'); };
  flowSec.appendChild(feFieldWithIssues('loop', loop, false, docKey, step, 'loop'));
  if (step.loop) {
    flowSec.appendChild(flowEditorExprRow(docKey, step, 'loop.over'));
    const loopMax = feNumberInput(step.loop.max, '1..1000');
    loopMax.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'loop.max', loopMax.value); };
    flowSec.appendChild(feFieldWithIssues('loop.max', loopMax, true, docKey, step, 'loop/max'));
    const loopParallel = feNumberInput(step.loop.parallel, '1..64');
    loopParallel.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'loop.parallel', loopParallel.value); };
    flowSec.appendChild(feFieldWithIssues('loop.parallel', loopParallel, false, docKey, step, 'loop/parallel'));
    const loopFailures = feNumberInput(step.loop.max_failures, '0..max');
    loopFailures.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'loop.max_failures', loopFailures.value); };
    flowSec.appendChild(feFieldWithIssues('loop.max_failures', loopFailures, false, docKey, step, 'loop/max_failures'));
    flowSec.appendChild(flowEditorExprRow(docKey, step, 'loop.filter'));
  }
  const repeat = feEl('select');
  [['', '无'], ['1', '有']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.repeat) item.selected = true;
    repeat.appendChild(item);
  });
  repeat.onchange = function () { flowEditorSetRepeat(docKey, step.id, repeat.value === '1'); };
  flowSec.appendChild(feFieldWithIssues('repeat', repeat, false, docKey, step, 'repeat'));
  if (step.repeat) {
    const repeatMax = feNumberInput(step.repeat.max, '1..1000');
    repeatMax.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'repeat.max', repeatMax.value); };
    flowSec.appendChild(feFieldWithIssues('repeat.max', repeatMax, true, docKey, step, 'repeat/max'));
    const repeatInterval = feNumberInput(step.repeat.interval_ms, '0..60000 ms');
    repeatInterval.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'repeat.interval_ms', repeatInterval.value); };
    flowSec.appendChild(feFieldWithIssues('repeat.interval_ms', repeatInterval, false, docKey, step, 'repeat/interval_ms'));
    flowSec.appendChild(flowEditorExprRow(docKey, step, 'repeat.until'));
  }
  if (row && row.stream) {
    const stream = feEl('select');
    [['', '省略（只记录事件）'], ['collect', 'collect 成数组'], ['fold', 'fold 成累加值']].forEach(function (pair) {
      const item = feEl('option', '', pair[1]);
      item.value = pair[0];
      const current = step.stream ? (step.stream.mode === 'fold' ? 'fold' : 'collect') : '';
      if (current === pair[0]) item.selected = true;
      stream.appendChild(item);
    });
    stream.onchange = function () { flowEditorSetStream(docKey, step.id, stream.value); };
    flowSec.appendChild(feFieldWithIssues('stream', stream, false, docKey, step, 'stream'));
    if (step.stream && step.stream.mode !== 'fold') {
      const streamEvents = feNumberInput(step.stream.max_events, '默认 4096');
      streamEvents.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'stream.max_events', streamEvents.value); };
      flowSec.appendChild(feFieldWithIssues('stream.max_events', streamEvents, false, docKey, step, 'stream/max_events'));
      const streamBytes = feNumberInput(step.stream.max_bytes, '默认 1 MiB');
      streamBytes.onchange = function () { flowEditorSetPolicyNumber(docKey, step, 'stream.max_bytes', streamBytes.value); };
      flowSec.appendChild(feFieldWithIssues('stream.max_bytes', streamBytes, false, docKey, step, 'stream/max_bytes'));
    }
    if (step.stream && step.stream.mode === 'fold') {
      flowSec.appendChild(flowEditorExprRow(docKey, step, 'stream.fold.acc'));
      flowSec.appendChild(flowEditorExprRow(docKey, step, 'stream.fold.chunk'));
    }
  }
  if (step.loop && step.stream) flowSec.appendChild(feEl('p', 'fe-warn', 'stream 与 loop 不能同用，服务端会报 stream is not supported on a looped step。'));
  if (step.repeat && (step.loop || step.stream || step.cache)) flowSec.appendChild(feEl('p', 'fe-warn', 'repeat 不能与 loop / stream / cache 同用。'));
  host.appendChild(flowSec);

  const other = feEl('div', 'fe-sec');
  other.appendChild(feEl('h3', '', '其它'));
  const timeout = feEl('input');
  timeout.type = 'number';
  timeout.value = step.timeout || '';
  timeout.placeholder = '继承';
  timeout.onchange = function () { flowEditorSetField(docKey, step.id, 'timeout', timeout.value); };
  other.appendChild(feFieldRow('timeout', timeout));
  const onError = feEl('select');
  [['', 'fail（默认）'], ['continue', 'continue']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((step.on_error || '') === pair[0]) item.selected = true;
    onError.appendChild(item);
  });
  onError.onchange = function () { flowEditorSetField(docKey, step.id, 'on_error', onError.value); };
  other.appendChild(feFieldRow('on_error', onError));
  const cache = feEl('select');
  [['', '否'], ['1', '是']].forEach(function (pair) {
    const item = feEl('option', '', pair[1]);
    item.value = pair[0];
    if ((pair[0] === '1') === !!step.cache) item.selected = true;
    cache.appendChild(item);
  });
  cache.onchange = function () { flowEditorSetField(docKey, step.id, 'cache', cache.value); };
  other.appendChild(feFieldRow('cache', cache));
  if (row && row.effect !== 'read' && step.cache) other.appendChild(feEl('p', 'fe-warn', 'cache 只允许 effect: Read 的目标。'));
  host.appendChild(other);

  const issues = flowEditorStepIssues(docKey, step.id);
  if (issues.length) {
    const sec = feEl('div', 'fe-sec');
    sec.appendChild(feEl('h3', '', '这个节点的问题'));
    sec.appendChild(flowEditorIssueList(issues.filter(function (issue) { return issue.code.indexOf('lint.') !== 0; }), false, docKey));
    sec.appendChild(flowEditorIssueList(issues.filter(function (issue) { return issue.code.indexOf('lint.') === 0; }), true, docKey));
    host.appendChild(sec);
  }

  host.appendChild(flowEditorNeedsSection(docKey, step));
}

function flowEditorEdgeInspector(host, docKey, edge) {
  const sec = feEl('div', 'fe-sec');
  sec.appendChild(feEl('h3', '', '连线'));
  const kindLabel = edge.kind === 'ref' ? '值引用' : (edge.kind === 'needs' ? '依赖（needs）' : (edge.kind === 'start' ? '起点结构线' : '结束结构线'));
  const kv = feEl('dl', 'fe-kv');
  [['类型', kindLabel], ['从', feNodeText(edge.from)], ['到', feNodeText(edge.to)]].forEach(function (pair) {
    kv.appendChild(feEl('dt', '', pair[0]));
    kv.appendChild(feEl('dd', '', pair[1]));
  });
  sec.appendChild(kv);
  host.appendChild(sec);

  if (edge.kind === 'ref') {
    const step = flowEditorStep(docKey, edge.to);
    if (step) {
      const refs = flowEditorRefs(step).filter(function (ref) { return flowEditorRefStep(ref.path) === edge.from; });
      const mapping = feEl('div', 'fe-sec');
      mapping.appendChild(feEl('h3', '', '字段映射'));
      const source = flowEditorStep(docKey, edge.from);
      const paths = [{ value: '/steps/' + edge.from + '/output', label: '整块输出' }];
      flowEditorOutputs(source || { target: '' }).forEach(function (port) {
        if (port.whole) return;
        paths.push({ value: '/steps/' + edge.from + '/output/' + port.key, label: port.key + (port.type ? ' · ' + port.type : '') });
      });
      refs.forEach(function (ref) {
        if (ref.root && ref.root !== 'input') {
          const note = feEl('div', 'fe-ref-row');
          note.appendChild(feEl('code', '', ref.root));
          note.appendChild(feNote('这条引用来自 ' + ref.root + '，在节点属性里编辑'));
          mapping.appendChild(note);
          return;
        }
        const row = feEl('div', 'fe-ref-row');
        const at = ref.at.length ? ref.at.join('.') : 'input';
        row.appendChild(feEl('code', '', at));
        const choose = feEl('select');
        paths.forEach(function (entry) {
          const option = feEl('option', '', entry.label);
          option.value = entry.value;
          if (entry.value === ref.path) option.selected = true;
          choose.appendChild(option);
        });
        choose.title = '来源字段 · ' + ref.path;
        choose.setAttribute('data-fe-key', 'ref:' + docKey + ':' + edge.to + ':' + ref.at.join('.'));
        choose.setAttribute('aria-label', '来源字段 ' + at);
        choose.onchange = function () { flowEditorSetRefPath(docKey, edge.to, ref.at, choose.value); };
        row.appendChild(choose);
        const drop = feEl('button', 'ghost small', '断开');
        drop.type = 'button';
        drop.onclick = function () {
          if (ref.at.length) flowEditorRemoveRefAt(docKey, edge.to, ref.at);
          else flowEditorDisconnectSlot(docKey, edge.to, '', true);
        };
        row.appendChild(drop);
        mapping.appendChild(row);
      });
      if (!refs.length) mapping.appendChild(feNote('这条值连线已经没有字段引用了。'));
      host.appendChild(mapping);
    }
  }

  const actions = feEl('div', 'fe-sec');
  const remove = feEl('button', 'ghost small danger', '删除这条连线');
  remove.type = 'button';
  remove.onclick = function () { flowEditorDeleteEdge(docKey, edge.kind, edge.from, edge.to); };
  actions.appendChild(remove);
  if (edge.kind === 'ref') {
    actions.appendChild(feNote('会清掉这对节点之间的全部字段引用，并从 needs 里移除来源。'));
  } else if (edge.kind === 'needs') {
    actions.appendChild(feNote('只移除 needs 依赖；如果还有字段引用，先断开字段映射。'));
  } else if (edge.kind === 'start') {
    actions.appendChild(feNote('只断开 start 到该 step 的起止连接；step 会变成没有上游的孤立节点。'));
  } else {
    actions.appendChild(feNote('只断开该 step 到 end 的起止连接；step 会变成没有下游的孤立节点。'));
  }
  host.appendChild(actions);
}

function flowEditorDocIssues(host, docKey) {
  const state = FLOW_EDITOR;
  if (!state) return;
  const server = state.issues.filter(function (issue) { return issue.docKey === docKey; });
  const local = state.lint.filter(function (issue) { return issue.docKey === docKey; });
  const mcp = (state.mcpIssues || []).filter(function (issue) { return issue.docKey === docKey; });
  if (!server.length && !local.length && !mcp.length) return;
  const sec = feEl('div', 'fe-sec');
  sec.appendChild(feEl('h3', '', '这个流的问题'));
  sec.appendChild(flowEditorIssueList(server, false, docKey));
  sec.appendChild(flowEditorIssueList(mcp, false, docKey));
  sec.appendChild(flowEditorIssueList(local, true, docKey));
  host.appendChild(sec);
}

function flowEditorOverviewInspector(host) {
  const state = FLOW_EDITOR;
  const hint = feEl('div', 'fe-sec');
  hint.appendChild(feEl('h3', '', '怎么用'));
  hint.appendChild(feNote('点 start 看流属性；点 step 看参数与条件；点连线看字段映射。拖右侧端口到另一个节点就能连线。'));
  hint.appendChild(feNote('新节点默认不连线：必须手动从 start 或上一个 step 连入，再连到下一个 step 或 end，否则校验不通过。'));
  hint.appendChild(feNote('选中节点时，它的上游和下游连线会变成流动的橙色高亮；单独选中连线则是蓝色。Delete 删除选中的节点或连线，flow 节点展开后的红框右上角「折叠」可恢复原位置。'));
  host.appendChild(hint);
  const root = state.rootKey;
  flowEditorDocIssues(host, root);
  Object.keys(state.docs).forEach(function (docKey) {
    if (docKey !== root) flowEditorDocIssues(host, docKey);
  });
}

function flowEditorRenderInspector() {
  const state = FLOW_EDITOR;
  if (!state) return;
  const host = $('feInspector');
  if (!host) return;
  host.textContent = '';
  const sel = state.selection;
  if (!sel) {
    flowEditorOverviewInspector(host);
    return;
  }
  if (sel.kind === 'edge') {
    const exists = flowEditorEdges(sel.docKey).some(function (edge) {
      return edge.kind === sel.edge.kind && edge.from === sel.edge.from && edge.to === sel.edge.to;
    });
    if (!exists) {
      flowEditorOverviewInspector(host);
      return;
    }
    flowEditorEdgeInspector(host, sel.docKey, sel.edge);
    return;
  }
  if (!state.docs[sel.docKey]) {
    flowEditorOverviewInspector(host);
    return;
  }
  if (sel.id === FE_START_ID) {
    flowEditorStartInspector(host, sel.docKey);
    return;
  }
  if (sel.id === FE_END_ID) {
    flowEditorEndInspector(host, sel.docKey);
    return;
  }
  const step = flowEditorStep(sel.docKey, sel.id);
  if (step) flowEditorStepInspector(host, sel.docKey, step);
  else flowEditorOverviewInspector(host);
}
