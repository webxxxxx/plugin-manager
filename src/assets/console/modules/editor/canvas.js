// 工作流编辑器（#608/#623）：画布渲染与鼠标交互。
//
// 画布是一棵可滚动的文档树：根文档下面可以有展开的子流分组，分组里还是
// 同一套 start / step / end。每个文档自己带一个 SVG，边只连接本文档的节点。
//
// 交互边界：
//   - 拖节点（标题/卡片空白）改位置；拖右侧端口到另一个节点连线；
//   - 点选节点/连线，Delete 或线中间的 × 删除；
//   - 选中 step 后右上角出复制/展开/删除，flow 分组右上角始终可收起。

const FE_NS = 'http://www.w3.org/2000/svg';

function feSvg(tag, attrs) {
  const el = document.createElementNS(FE_NS, tag);
  Object.keys(attrs || {}).forEach(function (key) { el.setAttribute(key, attrs[key]); });
  return el;
}

function feFindScope(docKey) {
  const scopes = document.querySelectorAll('[data-doc-scope]');
  for (let i = 0; i < scopes.length; i += 1) {
    if (scopes[i].getAttribute('data-doc-scope') !== docKey) continue;
    let svg = null;
    Array.prototype.forEach.call(scopes[i].children, function (child) {
      if (!svg && child.tagName && child.tagName.toLowerCase() === 'svg') svg = child;
    });
    return { scope: scopes[i], svg: svg };
  }
  return null;
}

function feCreateScope(parent, docKey) {
  const scope = feEl('div', 'fe-doc');
  scope.setAttribute('data-doc-scope', docKey);
  const svg = feSvg('svg', { class: 'fe-edges', 'aria-hidden': 'true' });
  scope.appendChild(svg);
  parent.appendChild(scope);
  return { scope: scope, svg: svg };
}

function feDirectNodes(scope) {
  const found = [];
  Array.prototype.forEach.call(scope.children, function (child) {
    if (child.classList && (child.classList.contains('fe-node') || child.classList.contains('fe-group'))) found.push(child);
  });
  return found;
}

function feNodeIsSelected(docKey, id) {
  const sel = FLOW_EDITOR && FLOW_EDITOR.selection;
  return !!(sel && sel.kind === 'node' && sel.docKey === docKey && sel.id === id);
}

function feKindGlyph(kind) {
  if (kind === 'flow') return '◈';
  if (kind === 'plugin') return '⬡';
  if (kind === 'mcp') return '⌁';
  if (kind === 'builtin') return '▣';
  return '•';
}

function fePort(kind) {
  return feEl('span', 'fe-port fe-port-' + kind);
}

function feTool(symbol, title, action, danger) {
  const button = feEl('button', 'fe-tool' + (danger ? ' danger' : ''), symbol);
  button.type = 'button';
  button.title = title;
  button.setAttribute('aria-label', title);
  button.onpointerdown = function (event) { event.stopPropagation(); };
  button.onclick = function (event) {
    event.stopPropagation();
    action();
  };
  return button;
}

function feNodeTools(docKey, step, row) {
  const tools = feEl('div', 'fe-node-tools');
  tools.appendChild(feTool('⧉', '复制节点（id 加 copyN）', function () {
    flowEditorCopyStep(docKey, step.id);
  }, false));
  if (row && row.kind === 'flow') {
    tools.appendChild(feTool('▸', '展开子流', function () {
      flowEditorExpand(docKey, step.id);
    }, false));
  }
  tools.appendChild(feTool('✕', '删除节点', function () {
    flowEditorDeleteStep(docKey, step.id);
  }, true));
  return tools;
}

function feNodeEl(docKey, step) {
  const row = flowEditorRow(step.target);
  const kind = step.target ? flowEditorKindOf(row) : 'value';
  const issues = flowEditorStepIssues(docKey, step.id);
  const node = feEl('div', 'fe-node fe-kind-' + kind + (feNodeIsSelected(docKey, step.id) ? ' sel' : '') +
    (issues.length ? ' err' : ''));
  node.setAttribute('data-doc', docKey);
  node.setAttribute('data-node', step.id);
  node.title = step.id + ' · ' + (step.target || '值节点');
  node.tabIndex = 0;
  const pos = fePos(docKey, step.id) || { x: FE_STEP_X, y: FE_BODY_TOP };
  node.style.left = pos.x + 'px';
  node.style.top = pos.y + 'px';

  const head = feEl('div', 'fe-node-head');
  head.appendChild(feEl('span', 'fe-node-icon', feKindGlyph(kind)));
  const title = feEl('div', 'fe-node-title');
  title.appendChild(feEl('span', 'fe-node-id', step.id));
  title.appendChild(feEl('span', 'fe-node-target', step.target || '值节点'));
  head.appendChild(title);
  head.appendChild(feNodeTools(docKey, step, row));
  node.appendChild(head);

  const meta = feEl('div', 'fe-node-meta');
  meta.appendChild(feTag(flowEditorKindLabel(kind), kind));
  if (row && row.effect) meta.appendChild(feTag(row.effect, row.effect));
  if (row && row.stream) meta.appendChild(feTag('stream', 'stream'));
  if (step.when) meta.appendChild(feTag('when', 'pure'));
  if (step.loop) meta.appendChild(feTag('loop', 'pure'));
  if (step.repeat) meta.appendChild(feTag('repeat', 'pure'));
  if (step.cache) meta.appendChild(feTag('cache', 'pure'));
  if (step.gate) meta.appendChild(feTag('gate', 'warn'));
  if (!row) meta.appendChild(feTag('目标未知', 'warn'));
  const mcpIssue = issues.filter(function (issue) {
    return String(issue.code || '').indexOf('mcp.') === 0;
  })[0];
  let mcpDetail = null;
  if (mcpIssue) {
    meta.appendChild(feTag('MCP 配置', 'warn'));
    node.title += ' · ' + mcpIssue.detail;
    mcpDetail = feEl('div', 'fe-node-error', mcpIssue.detail);
    mcpDetail.title = mcpIssue.detail;
  }
  node.appendChild(meta);
  if (mcpDetail) node.appendChild(mcpDetail);

  node.appendChild(fePort('in'));
  const out = fePort('out');
  out.title = '按住拖到另一个节点：连线';
  out.addEventListener('pointerdown', function (event) {
    feConnStart(event, docKey, step.id);
  });
  node.appendChild(out);

  node.addEventListener('pointerdown', function (event) {
    feDragOrSelect(event, docKey, step.id, node);
  });
  node.addEventListener('keydown', function (event) {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    feSelectNode(docKey, step.id);
    flowEditorRender();
  });
  return node;
}

function feGroupEl(docKey, step, childKey) {
  const selected = feNodeIsSelected(docKey, step.id);
  const issues = flowEditorStepIssues(docKey, step.id);
  const group = feEl('div', 'fe-group' + (selected ? ' sel' : '') + (issues.length ? ' err' : ''));
  group.setAttribute('data-doc', docKey);
  group.setAttribute('data-node', step.id);
  group.setAttribute('data-expanded', childKey);
  group.title = step.id + ' · ' + step.target + '（子流已展开）';
  const pos = fePos(docKey, step.id) || { x: FE_STEP_X, y: FE_BODY_TOP };
  group.style.left = pos.x + 'px';
  group.style.top = pos.y + 'px';

  const head = feEl('div', 'fe-group-head');
  head.appendChild(feEl('span', 'fe-node-icon', '◈'));
  const title = feEl('div', 'fe-node-title');
  title.appendChild(feEl('span', 'fe-node-id', step.id));
  title.appendChild(feEl('span', 'fe-node-target', step.target));
  head.appendChild(title);
  head.appendChild(feTag('子流', 'flow'));
  const tools = feEl('div', 'fe-group-tools');
  tools.appendChild(feTool('⧉', '复制节点（id 加 copyN）', function () {
    flowEditorCopyStep(docKey, step.id);
  }, false));
  tools.appendChild(feTool('✕', '删除节点', function () {
    flowEditorDeleteStep(docKey, step.id);
  }, true));
  head.appendChild(tools);
  const collapse = feEl('button', 'fe-group-collapse', '折叠');
  collapse.type = 'button';
  collapse.title = '折叠子流，回到原来的位置';
  collapse.setAttribute('aria-label', '折叠子流 ' + childKey);
  collapse.onpointerdown = function (event) { event.stopPropagation(); };
  collapse.onclick = function (event) {
    event.stopPropagation();
    flowEditorCollapse(docKey, step.id);
  };
  head.appendChild(collapse);
  head.addEventListener('pointerdown', function (event) {
    feDragOrSelect(event, docKey, step.id, group);
  });
  group.appendChild(head);

  const body = feEl('div', 'fe-group-body');
  group.appendChild(body);
  group.appendChild(fePort('in'));
  const out = fePort('out');
  out.title = '按住拖到另一个节点：连线';
  out.addEventListener('pointerdown', function (event) {
    feConnStart(event, docKey, step.id);
  });
  group.appendChild(out);
  return group;
}

function feFillGroup(group, docKey, step, childKey, depth) {
  const body = group.querySelector('.fe-group-body');
  const head = group.querySelector('.fe-group-head');
  const child = feCreateScope(body, childKey);
  const size = flowEditorRenderDoc(childKey, child, depth + 1);
  body.style.left = FE_GROUP_PAD + 'px';
  body.style.top = (head.offsetHeight + FE_GROUP_PAD) + 'px';
  body.style.width = size.width + 'px';
  body.style.height = size.height + 'px';
  const minWidth = Math.max(320, (head.scrollWidth || 0) + FE_GROUP_PAD * 2 + 56);
  group.style.width = Math.max(size.width + FE_GROUP_PAD * 2, minWidth) + 'px';
  group.style.height = (head.offsetHeight + FE_GROUP_PAD * 2 + size.height) + 'px';
}

function feAppendStep(parent, docKey, step, depth) {
  const childKey = depth < 12 ? flowEditorExpandedChild(docKey, step.id) : null;
  if (childKey) {
    const group = feGroupEl(docKey, step, childKey);
    parent.appendChild(group);
    feFillGroup(group, docKey, step, childKey, depth);
    return;
  }
  parent.appendChild(feNodeEl(docKey, step));
}

function feStartNode(docKey) {
  const doc = flowEditorDoc(docKey);
  const node = feEl('div', 'fe-node fe-special fe-start' + (feNodeIsSelected(docKey, FE_START_ID) ? ' sel' : ''));
  node.setAttribute('data-doc', docKey);
  node.setAttribute('data-node', FE_START_ID);
  node.tabIndex = 0;
  const pos = feStartPos();
  node.style.left = pos.x + 'px';
  node.style.top = pos.y + 'px';
  const head = feEl('div', 'fe-node-head');
  head.appendChild(feEl('span', 'fe-node-icon', '▶'));
  const title = feEl('div', 'fe-node-title');
  title.appendChild(feEl('span', 'fe-node-id', 'start'));
  title.appendChild(feEl('span', 'fe-node-target', (doc && doc.id) || '新工作流'));
  head.appendChild(title);
  node.appendChild(head);
  const meta = feEl('div', 'fe-node-meta');
  meta.appendChild(feTag('流属性', 'flow'));
  const flow = (doc && doc.flow) || {};
  const triggers = Array.isArray(flow.triggers) ? flow.triggers : [];
  meta.appendChild(feTag('触发器 ' + triggers.length, ''));
  meta.appendChild(feTag('步骤 ' + flowEditorSteps(docKey).length, ''));
  node.appendChild(meta);
  const out = fePort('out');
  out.classList.add('fe-port-start');
  out.title = '按住拖到 step：从 start 开始';
  out.addEventListener('pointerdown', function (event) {
    feConnStart(event, docKey, FE_START_ID);
  });
  node.appendChild(out);
  node.addEventListener('pointerdown', function (event) {
    feSpecialPointerDown(event, docKey, FE_START_ID);
  });
  node.addEventListener('keydown', function (event) {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    feSelectNode(docKey, FE_START_ID);
    flowEditorRender();
  });
  return node;
}

function feEndNode(docKey) {
  const doc = flowEditorDoc(docKey);
  const cap = doc && doc.flow && doc.flow.capability;
  const node = feEl('div', 'fe-node fe-special fe-end' + (feNodeIsSelected(docKey, FE_END_ID) ? ' sel' : ''));
  node.setAttribute('data-doc', docKey);
  node.setAttribute('data-node', FE_END_ID);
  node.tabIndex = 0;
  const head = feEl('div', 'fe-node-head');
  head.appendChild(feEl('span', 'fe-node-icon', '■'));
  const title = feEl('div', 'fe-node-title');
  title.appendChild(feEl('span', 'fe-node-id', 'end'));
  title.appendChild(feEl('span', 'fe-node-target', cap && cap.output ? 'reply: ' + cap.output : '返回最后一步'));
  head.appendChild(title);
  node.appendChild(head);
  const meta = feEl('div', 'fe-node-meta');
  meta.appendChild(feTag('结束', ''));
  if (cap) meta.appendChild(feTag('入口 ' + (cap.name || 'capability'), 'flow'));
  else meta.appendChild(feTag('无入口 capability', 'pure'));
  node.appendChild(meta);
  const input = fePort('in');
  input.classList.add('fe-port-static', 'fe-port-end');
  input.title = '从 step 拖到这里：结束';
  node.appendChild(input);
  node.addEventListener('pointerdown', function (event) {
    feSpecialPointerDown(event, docKey, FE_END_ID);
  });
  node.addEventListener('keydown', function (event) {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    feSelectNode(docKey, FE_END_ID);
    flowEditorRender();
  });
  return node;
}

function flowEditorRenderDoc(docKey, ctx, depth) {
  feEnsureLayout(docKey);
  const steps = flowEditorSteps(docKey);
  steps.forEach(function (step) {
    feAppendStep(ctx.scope, docKey, step, depth);
  });
  const start = feStartNode(docKey);
  ctx.scope.appendChild(start);
  const direct = feDirectNodes(ctx.scope);
  let maxRight = 0;
  direct.forEach(function (node) {
    maxRight = Math.max(maxRight, node.offsetLeft + node.offsetWidth);
  });
  const endX = steps.length ? maxRight + 130 : 16 + 200 + 170;
  const entry = FLOW_EDITOR && FLOW_EDITOR.docs[docKey];
  const hasEnd = entry && entry.doc && FlowModel.layoutOf(entry.doc).end;
  if (!hasEnd) feSetEndPos(docKey, endX);
  const end = feEndNode(docKey);
  end.style.left = feEndPos(docKey).x + 'px';
  end.style.top = FE_BODY_TOP + 'px';
  ctx.scope.appendChild(end);

  let maxBottom = 0;
  direct.concat([end]).forEach(function (node) {
    maxBottom = Math.max(maxBottom, node.offsetTop + node.offsetHeight);
  });
  const width = Math.max(end.offsetLeft + end.offsetWidth + 70, 560);
  const height = Math.max(maxBottom + 70, 300);
  ctx.scope.style.width = width + 'px';
  ctx.scope.style.height = height + 'px';
  feRedrawEdges(docKey);
  return { width: width, height: height };
}

function flowEditorRenderCanvas() {
  const state = FLOW_EDITOR;
  const canvas = $('feCanvas');
  if (!state || !canvas) return;
  canvas.textContent = '';
  state.endPos = {};
  const root = feCreateScope(canvas, state.rootKey);
  const size = flowEditorRenderDoc(state.rootKey, root, 0);
  canvas.style.width = Math.max(960, Math.ceil(size.width)) + 'px';
  canvas.style.height = Math.max(640, Math.ceil(size.height)) + 'px';
  if (!flowEditorSteps(state.rootKey).length) {
    const empty = feEl('p', 'fe-empty fe-empty-canvas', '从左侧能力目录拖一个能力到这里开始；点 start 看流属性。');
    empty.style.left = '20px';
    empty.style.top = (FE_BODY_TOP + 130) + 'px';
    canvas.appendChild(empty);
  }
  const bar = $('feConnectBar');
  if (bar) {
    if (state.connect) {
      bar.hidden = false;
      bar.textContent = '正在从 ' + state.connect.fromId + ' 连线：拖到目标 step，或直接点目标节点（Esc 取消）';
    } else {
      bar.hidden = true;
    }
  }
}

// ---- 边 --------------------------------------------------------------

function fePortMetrics(node) {
  const head = node.classList.contains('fe-group') ? node.querySelector('.fe-group-head') : null;
  return {
    x: node.offsetLeft,
    y: node.offsetTop,
    w: node.offsetWidth,
    h: node.offsetHeight,
    portY: head ? head.offsetHeight / 2 : node.offsetHeight / 2
  };
}

function feEdgeControlX(x1, x2) {
  return x1 + Math.max(44, Math.abs(x2 - x1) * 0.48);
}

function feEdgePath(x1, y1, x2, y2) {
  const mid = feEdgeControlX(x1, x2);
  return 'M' + x1 + ' ' + y1 + ' C' + mid + ' ' + y1 + ' ' + mid + ' ' + y2 + ' ' + x2 + ' ' + y2;
}

// 三次贝塞尔上的点；控制点的 x 由 feEdgeControlX 统一给出。
function feEdgePoint(x1, y1, x2, y2, t) {
  const mid = feEdgeControlX(x1, x2);
  const u = 1 - t;
  return {
    x: u * u * u * x1 + 3 * u * u * t * mid + 3 * u * t * t * mid + t * t * t * x2,
    y: u * u * u * y1 + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t * t * t * y2
  };
}

// 边的两个控制点与端点 y 相同，但参数 t=0.5 不是视觉中点：控制点会把参数
// 速度拉偏，y 相同的边甚至会退化成直线，这时 t=0.5 明显偏离线段中点。
// 这里按折线近似三次贝塞尔的弧长，取总长一半处的点（#663）。
function feEdgeMidpoint(x1, y1, x2, y2) {
  const steps = 64;
  const points = [];
  let total = 0;
  for (let index = 0; index <= steps; index += 1) {
    const point = feEdgePoint(x1, y1, x2, y2, index / steps);
    if (index > 0) total += Math.hypot(point.x - points[index - 1].x, point.y - points[index - 1].y);
    points.push(point);
  }
  let walked = 0;
  for (let index = 1; index < points.length; index += 1) {
    const a = points[index - 1];
    const b = points[index];
    const segment = Math.hypot(b.x - a.x, b.y - a.y);
    if (walked + segment >= total / 2) {
      const ratio = segment === 0 ? 0 : (total / 2 - walked) / segment;
      return { x: a.x + (b.x - a.x) * ratio, y: a.y + (b.y - a.y) * ratio };
    }
    walked += segment;
  }
  return { x: x2, y: y2 };
}

function feRelatedEdgeKeys(docKey) {
  const state = FLOW_EDITOR;
  const sel = state && state.selection;
  const keys = {};
  if (!sel || sel.kind !== 'node' || sel.docKey !== docKey) return keys;
  flowEditorEdges(docKey).forEach(function (edge) {
    if (edge.from === sel.id || edge.to === sel.id) keys[edge.kind + '|' + edge.from + '|' + edge.to] = true;
  });
  return keys;
}

function feAddFlowDots(group, pathData) {
  const reduce = typeof window !== 'undefined' && window.matchMedia &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (reduce || !pathData) return;
  for (let index = 0; index < 2; index += 1) {
    const dot = feSvg('circle', { r: 2.6, class: 'fe-edge-dot' });
    const motion = feSvg('animateMotion', {
      dur: '1.8s',
      repeatCount: 'indefinite',
      begin: (-index * 0.9) + 's',
      path: pathData
    });
    dot.appendChild(motion);
    group.appendChild(dot);
  }
}

function feRedrawEdges(docKey) {
  const state = FLOW_EDITOR;
  const found = feFindScope(docKey);
  if (!state || !found || !found.svg) return;
  const svg = found.svg;
  svg.textContent = '';
  const related = feRelatedEdgeKeys(docKey);
  const metrics = {};
  feDirectNodes(found.scope).forEach(function (node) {
    metrics[node.getAttribute('data-node')] = fePortMetrics(node);
  });
  flowEditorEdges(docKey).forEach(function (edge) {
    const from = metrics[edge.from];
    const to = metrics[edge.to];
    if (!from || !to) return;
    const x1 = from.x + from.w;
    const y1 = from.y + from.portY;
    const x2 = to.x;
    const y2 = to.y + to.portY;
    const center = feEdgeMidpoint(x1, y1, x2, y2);
    const d = feEdgePath(x1, y1, x2, y2);
    const group = feSvg('g', { class: 'fe-edge fe-edge-' + edge.kind });
    group.setAttribute('data-edge-kind', edge.kind);
    group.setAttribute('data-edge-from', edge.from);
    group.setAttribute('data-edge-to', edge.to);
    const hit = feSvg('path', { d: d, class: 'fe-edge-hit' });
    hit.addEventListener('click', function (event) {
      event.stopPropagation();
      feSelectEdge(docKey, edge);
      flowEditorRender();
    });
    group.appendChild(hit);
    group.appendChild(feSvg('path', { d: d, class: 'fe-edge-line' }));
    const label = feEdgeLabel(edge);
    const edgeTitle = feSvg('title');
    edgeTitle.textContent = feNodeText(edge.from) + ' → ' + feNodeText(edge.to) + (label ? ' · ' + label : '');
    group.appendChild(edgeTitle);
    if (label) {
      const text = feSvg('text', { x: center.x, y: center.y - 7, class: 'fe-edge-label' });
      text.textContent = label.length > 24 ? label.slice(0, 23) + '…' : label;
      group.appendChild(text);
    }
    const selected = feSameSelection(state.selection, { kind: 'edge', docKey: docKey, edge: edge });
    if (selected) {
      const del = feSvg('g', { class: 'fe-edge-del', transform: 'translate(' + center.x + ',' + center.y + ')' });
      del.appendChild(feSvg('circle', { r: 8 }));
      del.appendChild(feSvg('path', { d: 'M-3 -3 L3 3 M3 -3 L-3 3' }));
      const title = feSvg('title');
      title.textContent = '删除这条连接';
      del.appendChild(title);
      del.addEventListener('click', function (event) {
        event.stopPropagation();
        flowEditorDeleteEdge(docKey, edge.kind, edge.from, edge.to);
      });
      group.appendChild(del);
      group.classList.add('sel');
    }
    if (related[edge.kind + '|' + edge.from + '|' + edge.to]) {
      group.classList.add('related');
      feAddFlowDots(group, d);
    }
    svg.appendChild(group);
  });
  const connect = state.connect;
  if (connect && connect.active && connect.docKey === docKey) {
    const from = metrics[connect.fromId];
    if (from) {
      const x1 = from.x + from.w;
      const y1 = from.y + from.portY;
      svg.appendChild(feSvg('path', { d: feEdgePath(x1, y1, connect.x, connect.y), class: 'fe-edge-preview' }));
    }
  }
}

// ---- 交互 ------------------------------------------------------------

function feSpecialPointerDown(event, docKey, id) {
  if (event.button !== 0) return;
  event.preventDefault();
  event.stopPropagation();
  if (FLOW_EDITOR && FLOW_EDITOR.connect) {
    feFinishConnectTo(docKey, id);
    return;
  }
  feSelectNode(docKey, id);
  flowEditorRender();
}

function feTargetAt(event) {
  const hit = document.elementFromPoint(event.clientX, event.clientY);
  if (!hit || !hit.closest) return null;
  const node = hit.closest('.fe-node,.fe-group');
  if (!node) return null;
  const scope = node.closest('[data-doc-scope]');
  if (!scope) return null;
  return { el: node, docKey: scope.getAttribute('data-doc-scope'), id: node.getAttribute('data-node') };
}

function feClearDropMarks() {
  const marked = document.querySelectorAll('.fe-drop');
  Array.prototype.forEach.call(marked, function (el) { el.classList.remove('fe-drop'); });
}

function feMarkDrop(event, docKey) {
  feClearDropMarks();
  const target = feTargetAt(event);
  const connect = FLOW_EDITOR && FLOW_EDITOR.connect;
  if (!target || target.docKey !== docKey || target.id === FE_START_ID) return;
  if (connect && target.id === connect.fromId) return;
  if (connect && connect.fromId === FE_START_ID && target.id === FE_END_ID) return;
  target.el.classList.add('fe-drop');
}

function feConnectionResult(message) {
  return { message: message, ok: message.indexOf('已') === 0 };
}

function feCompleteConnection(docKey, fromId, targetId) {
  if (!FLOW_EDITOR || fromId === targetId) return null;
  if (fromId === FE_START_ID) {
    if (targetId === FE_END_ID) return feConnectionResult('start 只能连到 step；先加一个 step');
    return feConnectionResult(flowEditorStartLink(docKey, targetId));
  }
  if (targetId === FE_START_ID) return feConnectionResult('step 不能连到 start；请从 start 拉线');
  if (targetId === FE_END_ID) return feConnectionResult(flowEditorEndLink(docKey, fromId));
  return feConnectionResult(flowEditorConnect(docKey, fromId, targetId));
}

function feFinishConnectTo(docKey, targetId) {
  const state = FLOW_EDITOR;
  if (!state || !state.connect) return;
  if (state.connect.docKey !== docKey) {
    toast('不能把线连到另一个流内部', 'err');
    state.connect = null;
    flowEditorRender();
    return;
  }
  const result = feCompleteConnection(docKey, state.connect.fromId, targetId);
  state.connect = null;
  feClearDropMarks();
  if (result) toast(result.message, result.ok ? 'ok' : 'err');
  flowEditorRender();
}

function feConnStart(event, docKey, stepId) {
  const state = FLOW_EDITOR;
  if (!state || event.button !== 0) return;
  event.preventDefault();
  event.stopPropagation();
  if (state.connect && state.connect.docKey === docKey && state.connect.fromId === stepId) {
    state.connect = null;
    flowEditorRender();
    return;
  }
  const found = feFindScope(docKey);
  if (!found) return;
  const rect = found.scope.getBoundingClientRect();
  state.connect = {
    docKey: docKey,
    fromId: stepId,
    active: false,
    screenX: event.clientX,
    screenY: event.clientY,
    x: event.clientX - rect.left,
    y: event.clientY - rect.top
  };
  document.addEventListener('pointermove', feConnMove);
  document.addEventListener('pointerup', feConnUp);
  flowEditorRender();
}

function feConnMove(event) {
  const state = FLOW_EDITOR;
  const connect = state && state.connect;
  if (!connect) {
    document.removeEventListener('pointermove', feConnMove);
    return;
  }
  if (!connect.active) {
    if (Math.abs(event.clientX - connect.screenX) + Math.abs(event.clientY - connect.screenY) < 4) return;
    connect.active = true;
  }
  const found = feFindScope(connect.docKey);
  if (!found) return;
  const rect = found.scope.getBoundingClientRect();
  connect.x = event.clientX - rect.left;
  connect.y = event.clientY - rect.top;
  feMarkDrop(event, connect.docKey);
  feRedrawEdges(connect.docKey);
}

function feConnUp(event) {
  document.removeEventListener('pointermove', feConnMove);
  document.removeEventListener('pointerup', feConnUp);
  const state = FLOW_EDITOR;
  const connect = state && state.connect;
  if (!connect) return;
  feClearDropMarks();
  if (!connect.active) return;
  state.connect = null;
  const target = feTargetAt(event);
  if (!target) {
    flowEditorRender();
    return;
  }
  if (target.docKey !== connect.docKey) {
    toast('不能把线连到另一个流内部', 'err');
    flowEditorRender();
    return;
  }
  const result = feCompleteConnection(connect.docKey, connect.fromId, target.id);
  if (result) toast(result.message, result.ok ? 'ok' : 'err');
  flowEditorRender();
}

function feDragOrSelect(event, docKey, stepId, el) {
  const state = FLOW_EDITOR;
  if (!state || event.button !== 0) return;
  if (event.target.closest && event.target.closest('.fe-port, .fe-node-tools, .fe-group-tools, .fe-group-collapse, button, input, textarea, select')) return;
  event.preventDefault();
  event.stopPropagation();
  if (state.connect) {
    const up = function () {
      document.removeEventListener('pointerup', up);
      feFinishConnectTo(docKey, stepId);
    };
    document.addEventListener('pointerup', up);
    return;
  }
  const origin = fePos(docKey, stepId) || { x: FE_STEP_X, y: FE_BODY_TOP };
  const startX = event.clientX;
  const startY = event.clientY;
  let moved = false;
  const onMove = function (moveEvent) {
    const dx = moveEvent.clientX - startX;
    const dy = moveEvent.clientY - startY;
    if (!moved && Math.abs(dx) + Math.abs(dy) < 4) return;
    moved = true;
    const nextX = Math.max(4, origin.x + dx);
    const nextY = Math.max(4, origin.y + dy);
    feMove(docKey, stepId, nextX, nextY);
    el.style.left = nextX + 'px';
    el.style.top = nextY + 'px';
    document.body.classList.add('fe-node-moving');
    feRedrawEdges(docKey);
  };
  const onUp = function () {
    document.removeEventListener('pointermove', onMove);
    document.removeEventListener('pointerup', onUp);
    document.body.classList.remove('fe-node-moving');
    feSelectNode(docKey, stepId);
    flowEditorRender();
  };
  document.addEventListener('pointermove', onMove);
  document.addEventListener('pointerup', onUp);
}

function flowEditorCanvasClick(event) {
  const state = FLOW_EDITOR;
  if (!state) return;
  if (event.target.closest && event.target.closest('.fe-node,.fe-group,.fe-edge')) return;
  state.connect = null;
  state.selection = null;
  feClearDropMarks();
  flowEditorRender();
}
