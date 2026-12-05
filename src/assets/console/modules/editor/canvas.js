function flowEditorRenderCanvas() {
  const state = FLOW_EDITOR;
  const canvas = $('feCanvas');
  const svg = $('feEdges');
  const steps = flowEditorSteps();
  Array.prototype.slice.call(canvas.querySelectorAll('.fe-node')).forEach(function (node) { node.remove(); });
  const hint = canvas.querySelector('.fe-connecting');
  if (hint) hint.remove();
  const depth = {};
  const indegree = {};
  steps.forEach(function (step) { indegree[step.id] = 0; });
  steps.forEach(function (step) {
    (step.needs || []).forEach(function (need) {
      if (need in indegree) indegree[step.id] += 1;
    });
  });
  const queue = steps.filter(function (step) { return indegree[step.id] === 0; }).map(function (step) { return step.id; });
  while (queue.length) {
    const id = queue.shift();
    steps.forEach(function (other) {
      if ((other.needs || []).indexOf(id) < 0) return;
      depth[other.id] = Math.max(depth[other.id] || 0, (depth[id] || 0) + 1);
      indegree[other.id] -= 1;
      if (indegree[other.id] === 0) queue.push(other.id);
    });
  }
  const nodes = {};
  steps.forEach(function (step) {
    const node = flowEditorNode(step);
    node.style.left = '18px';
    node.style.top = '18px';
    canvas.appendChild(node);
    nodes[step.id] = node;
  });
  // 列间距按实测节点宽度算，不写死常量：换字号或改宽度都不用再改这里。
  let pitch = 248;
  if (steps.length && nodes[steps[0].id]) pitch = nodes[steps[0].id].offsetWidth + 26;
  steps.forEach(function (step) {
    nodes[step.id].style.left = (18 + (depth[step.id] || 0) * pitch) + 'px';
  });
  const columns = {};
  steps.forEach(function (step) {
    const node = nodes[step.id];
    const left = node.style.left;
    (columns[left] = columns[left] || []).push(node);
  });
  Object.keys(columns).forEach(function (left) {
    let top = 18;
    columns[left].forEach(function (node) {
      node.style.top = top + 'px';
      top += node.offsetHeight + 26;
    });
  });
  steps.forEach(function (step) {
    const node = nodes[step.id];
    if (!node) return;
    Array.prototype.slice.call(node.querySelectorAll('.fe-row[data-field]')).forEach(function (row) {
      const dot = node.querySelector('.fe-port-out[data-field="' + row.getAttribute('data-field') + '"]');
      if (!dot) return;
      dot.style.top = (row.offsetTop + row.offsetHeight / 2 - 5) + 'px';
    });
    const ev = node.querySelector('.fe-port-ev');
    if (ev) {
      const rows = node.querySelectorAll('.fe-row[data-field]');
      if (rows.length) {
        const last = rows[rows.length - 1];
        ev.style.top = (last.offsetTop + last.offsetHeight + 3) + 'px';
      }
    }
  });
  const point = function (node, dot) {
    return { x: node.offsetLeft + dot.offsetLeft + 5, y: node.offsetTop + dot.offsetTop + 5 };
  };
  const paths = [];
  steps.forEach(function (step) {
    const to = nodes[step.id];
    if (!to) return;
    const entry = to.querySelector('.fe-port-in');
    if (!entry) return;
    const target = point(to, entry);
    const linked = {};
    flowEditorRefs(step).forEach(function (ref) {
      const sourceId = flowEditorRefStep(ref.path);
      const from = nodes[sourceId];
      if (!from) return;
      const field = ref.path.split('/output/')[1] || 'output';
      const dot = from.querySelector('.fe-port-out[data-field="' + field + '"]') || from.querySelector('.fe-port-out');
      if (!dot) return;
      const key = sourceId + '|' + field;
      if (linked[key]) return;
      linked[key] = true;
      const start = point(from, dot);
      const mid = (start.x + target.x) / 2;
      paths.push('<path d="M' + start.x + ' ' + start.y + ' C' + mid + ' ' + start.y + ' ' + mid + ' ' + target.y + ' ' + target.x + ' ' + target.y + '" fill="none" stroke="#8fbf9f" stroke-width="1.6"/>');
      paths.push('<text x="' + mid + '" y="' + ((start.y + target.y) / 2 - 5) + '" text-anchor="middle" font-size="9" fill="#4c7a5c">' + ref.at.join('.') + '</text>');
    });
    (step.needs || []).forEach(function (need) {
      const from = nodes[need];
      if (!from) return;
      if (flowEditorRefs(step).some(function (ref) { return flowEditorRefStep(ref.path) === need; })) return;
      const dot = from.querySelector('.fe-port-out');
      if (!dot) return;
      const start = point(from, dot);
      const mid = (start.x + target.x) / 2;
      paths.push('<path d="M' + start.x + ' ' + start.y + ' C' + mid + ' ' + start.y + ' ' + mid + ' ' + target.y + ' ' + target.x + ' ' + target.y + '" fill="none" stroke="#c3ccd9" stroke-width="1.5" stroke-dasharray="4 4"/>');
    });
  });
  svg.innerHTML = paths.join('');
  let width = 340;
  let height = 340;
  steps.forEach(function (step) {
    const node = nodes[step.id];
    width = Math.max(width, node.offsetLeft + node.offsetWidth + 60);
    height = Math.max(height, node.offsetTop + node.offsetHeight + 60);
  });
  canvas.style.width = width + 'px';
  canvas.style.height = height + 'px';
  svg.setAttribute('width', width);
  svg.setAttribute('height', height);
  if (!steps.length) {
    const empty = feEl('p', 'fe-empty');
    empty.style.cssText = 'position:absolute;left:24px;top:24px';
    empty.textContent = '还没有节点：从左侧能力目录点一行加第一个节点。';
    canvas.appendChild(empty);
  }
  if (state.connect) {
    const banner = feEl('div', 'fe-connecting');
    banner.appendChild(feEl('b', '', state.connect.step));
    banner.appendChild(feEl('span', '', ' 的 ' + state.connect.path + ' → 点目标节点（Esc 取消）'));
    canvas.appendChild(banner);
  }
}

function flowEditorNode(step) {
  const state = FLOW_EDITOR;
  const row = flowEditorRow(step.target);
  const kind = flowEditorKindOf(row);
  const issues = flowEditorStepIssues(step.id);
  const node = feEl('div', 'fe-node' + (state.selected === step.id ? ' sel' : '') + (issues.length ? ' err' : '') + (kind === 'flow' ? ' flow' : ''));
  node.setAttribute('data-step', step.id);
  node.setAttribute('role', 'button');
  node.tabIndex = 0;
  node.onclick = function (event) { flowEditorNodeClick(event, step.id); };
  node.onkeydown = function (event) {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    flowEditorNodeClick({ stopPropagation: function () {} }, step.id);
  };
  const head = feEl('div', 'fe-node-head');
  head.appendChild(feEl('span', 'fe-node-id', step.id));
  head.appendChild(feEl('span', 'fe-node-target', step.target));
  if (row && row.kind === 'flow') {
    const expand = feEl('button', 'fe-expand', '▸ 展开');
    expand.type = 'button';
    expand.onclick = function (event) {
      event.stopPropagation();
      flowEditorExpand(step.id);
    };
    head.appendChild(expand);
  }
  node.appendChild(head);
  const tags = feEl('div', 'fe-node-tags');
  tags.appendChild(feTag(kind, kind));
  tags.appendChild(feTag((row && row.effect) || 'unknown', (row && row.effect) || ''));
  if (row && row.stream) tags.appendChild(feTag('stream', 'stream'));
  if (step.when) tags.appendChild(feTag('when', 'pure'));
  if (step.gate) tags.appendChild(feTag('gate', 'pure'));
  if (step.loop) tags.appendChild(feTag('loop', 'pure'));
  if (step.repeat) tags.appendChild(feTag('repeat', 'pure'));
  if (step.cache) tags.appendChild(feTag('cache', 'pure'));
  node.appendChild(tags);
  const inputs = feEl('div', 'fe-node-sec');
  inputs.appendChild(feEl('h4', '', '输入'));
  const ports = flowEditorInputs(step);
  if (!ports.length) inputs.appendChild(feEl('div', 'fe-row', '（无参数）'));
  ports.forEach(function (port) {
    const slot = flowEditorSlot(step, port.key, port.whole);
    const line = feEl('div', 'fe-row');
    const key = feEl('span', 'k', port.whole ? 'input' : port.key);
    if (port.required) {
      const star = feEl('span', 'fe-req', '*');
      key.appendChild(star);
    }
    line.appendChild(key);
    const value = feEl('span', 'v');
    if (slot.kind === 'ref') {
      value.className = 'v ref';
      value.textContent = slot.path.replace('/steps/', '← ');
    } else if (slot.kind === 'empty') {
      value.className = 'v empty';
      value.textContent = '未填';
      if (port.required) line.className = 'fe-row missing';
    } else {
      value.className = 'v lit';
      value.textContent = fePreview(port.whole ? step.input : slot.value);
    }
    line.appendChild(value);
    inputs.appendChild(line);
  });
  flowEditorExtraKeys(step).forEach(function (key) {
    const line = feEl('div', 'fe-row');
    line.appendChild(feEl('span', 'k', key));
    line.appendChild(feEl('span', 'v lit', fePreview(step.input[key])));
    line.appendChild(feTag('schema 外', 'flow'));
    inputs.appendChild(line);
  });
  node.appendChild(inputs);
  const outputs = feEl('div', 'fe-node-sec');
  outputs.appendChild(feEl('h4', '', '输出'));
  flowEditorOutputs(step).forEach(function (port) {
    const line = feEl('div', 'fe-row');
    line.setAttribute('data-field', port.key);
    line.appendChild(feEl('span', 'k', port.key));
    line.appendChild(feEl('span', 'v', port.type || port.note || 'value'));
    outputs.appendChild(line);
  });
  node.appendChild(outputs);
  const foot = feEl('div', 'fe-node-foot');
  foot.appendChild(feTag('needs ' + (step.needs || []).length, ''));
  if (row && row.stream) foot.appendChild(feTag('◌ events', 'stream'));
  node.appendChild(foot);
  const entry = feEl('div', 'fe-port fe-port-in');
  entry.style.top = '50%';
  node.appendChild(entry);
  flowEditorOutputs(step).forEach(function (port) {
    const path = port.whole ? '/steps/' + step.id + '/output' : '/steps/' + step.id + '/output/' + port.key;
    const dot = feEl('div', 'fe-port fe-port-out');
    dot.setAttribute('data-field', port.key);
    dot.title = '值端口：' + path;
    dot.onclick = function (event) {
      event.stopPropagation();
      flowEditorStartConnect(step.id, path);
    };
    node.appendChild(dot);
  });
  if (row && row.stream) {
    const ev = feEl('div', 'fe-port fe-port-ev');
    ev.title = '事件端口：不连下游，喂同一个 step 的 stream 策略';
    ev.onclick = function (event) {
      event.stopPropagation();
      state.selected = step.id;
      flowEditorRender();
      toast('事件端口不连下游：它在 step 内被 stream 策略收成一个值');
    };
    node.appendChild(ev);
  }
  return node;
}

function fePreview(value) {
  if (value === undefined) return '未填';
  const text = JSON.stringify(value);
  return text.length > 22 ? text.slice(0, 21) + '…' : text;
}

