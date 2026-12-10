// 只读运行图的 SVG 生成（纯函数，可被 Node guardrail 直接跑）。
//
// 与编辑器画布共享同一套几何常量（节点 190×64、列距 240、行距 120），但
// 不共享编辑器状态：运行图没有拖拽/连线/检查器，节点与连线只负责表达 run
// 的状态。所有用户数据先转义再拼进 HTML。
//
// #902：画布可以下钻。`view = { path: [复合节点 id…], iteration: {递归节点 id:
// 帧号} }`，当前体是从根沿 `path` 逐层取 `node.body`。运行视图里体内节点的
// 实例是帧限定的（`loop#7/step`、`numbers#2/read`），所以取状态要按路径上的
// recursion 祖先拼前缀；取不到精确 key（或选了「全部」）时退回按逻辑 id 聚合。
(function (global) {
  'use strict';

  var NODE_W = 190;
  var NODE_H = 64;
  var COL_GAP = 240;
  var ROW_GAP = 120;

  var KIND_LABELS = {
    task: '任务',
    value: '值',
    human: '人工',
    wait: '等待',
    region: '区域',
    recursion: '递归',
    subflow: '子流',
    opaque: '不透明'
  };

  // 与 flows.js 的 NODE_STATE_TEXT 同口径；运行图只用到节点状态。
  var STATE_TEXT = {
    succeeded: '成功',
    failed: '失败',
    started: '运行中',
    pending: '待重试',
    skipped: '跳过',
    cancelled: '已取消',
    idle: '未执行'
  };

  var STATE_ICON = {
    succeeded: '✓',
    failed: '!',
    started: '●',
    pending: '◷',
    skipped: '–',
    cancelled: '×',
    idle: '·'
  };

  // 同一逻辑节点可能有多条帧限定事件（loop#1/step）。聚合时按失败 > 运行中 >
  // 待重试 > 取消 > 跳过 > 成功取值，和节点表的聚合优先级一致。
  var STATE_RANK = {
    failed: 6,
    started: 5,
    pending: 4,
    cancelled: 3,
    skipped: 2,
    succeeded: 1,
    idle: 0
  };

  function esc(value) {
    return String(value === undefined || value === null ? '' : value)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function attr(value) {
    return esc(value);
  }

  function logicalId(id) {
    var last = String(id == null ? '' : id).split('/').pop();
    return last.replace(/#\d+$/, '');
  }

  function mergeState(left, right) {
    return (STATE_RANK[right] || 0) > (STATE_RANK[left] || 0) ? right : left;
  }

  function graphOf(definition) {
    return (definition && definition.graph) || {};
  }

  function bodyOf(node) {
    var body = node && node.body;
    if (!body) return { nodes: [], edges: [] };
    return {
      nodes: Array.isArray(body.nodes) ? body.nodes : [],
      edges: Array.isArray(body.edges) ? body.edges : []
    };
  }

  /// `path` 指向的那一层的节点与连线。路径里任何一层不存在就当空体。
  function bodyAt(definition, path) {
    var body = { nodes: graphOf(definition).nodes || [], edges: graphOf(definition).edges || [] };
    (path || []).forEach(function (id) {
      var node = null;
      for (var index = 0; index < body.nodes.length; index += 1) {
        if (body.nodes[index] && body.nodes[index].id === id) {
          node = body.nodes[index];
          break;
        }
      }
      body = node ? bodyOf(node) : { nodes: [], edges: [] };
    });
    return body;
  }

  /// 路径上的递归节点，从外到内。
  function recursionPath(definition, path) {
    var out = [];
    var body = bodyAt(definition, []);
    var walked = [];
    (path || []).forEach(function (id) {
      var node = null;
      for (var index = 0; index < body.nodes.length; index += 1) {
        if (body.nodes[index] && body.nodes[index].id === id) {
          node = body.nodes[index];
          break;
        }
      }
      if (node && node.kind === 'recursion') out.push(node);
      walked.push(id);
      body = node ? bodyOf(node) : { nodes: [], edges: [] };
    });
    return out;
  }

  /// 帧限定的前缀（`numbers#2/`）；路径上任何一层没选帧号（或选了「全部」）时
  /// 返回 `null`，表示要按逻辑 id 聚合。
  function framePrefix(definition, path, iteration) {
    var ancestors = recursionPath(definition, path);
    if (!ancestors.length) return '';
    var parts = [];
    for (var index = 0; index < ancestors.length; index += 1) {
      var id = ancestors[index].id;
      var frame = iteration && iteration[id];
      if (frame === undefined || frame === null || frame === '' || frame === 'all') return null;
      parts.push(logicalId(id) + '#' + frame);
    }
    return parts.join('/') + '/';
  }

  /// 体内节点在运行视图里的精确 key；`null` 表示只能用逻辑 id 聚合。
  function stateKey(definition, path, iteration, id) {
    var prefix = framePrefix(definition, path, iteration);
    if (prefix === null) return null;
    return prefix + id;
  }

  /// 路径上每一层的定义节点：`[{ node, depth }]`。
  function walkPath(definition, path) {
    var trail = [];
    var body = bodyAt(definition, []);
    (path || []).forEach(function (id, depth) {
      var node = null;
      for (var index = 0; index < body.nodes.length; index += 1) {
        if (body.nodes[index] && body.nodes[index].id === id) {
          node = body.nodes[index];
          break;
        }
      }
      trail.push({ node: node, depth: depth });
      body = node ? bodyOf(node) : { nodes: [], edges: [] };
    });
    return trail;
  }

  /// 路径上每一层递归的帧号：选了就用选的，`all`/没选就取这一层最新的帧。
  function resolvedIteration(run, definition, path, iteration) {
    var out = {};
    walkPath(definition, path).forEach(function (entry) {
      if (!entry.node || entry.node.kind !== 'recursion') return;
      var chosen = iteration && iteration[entry.node.id];
      if (chosen === undefined || chosen === null || chosen === '' || chosen === 'all') {
        var frames = iterations(run, definition, (path || []).slice(0, entry.depth), iteration, entry.node.id);
        chosen = frames.length ? frames[frames.length - 1] : 1;
      }
      out[entry.node.id] = chosen;
    });
    return out;
  }

  /// 体内节点在运行视图里的具体 key：合并视图下按每个递归祖先的最新帧补全。
  /// 子 run id、单帧状态查询都用它。
  function eventKeyAt(run, definition, path, iteration, id) {
    var trail = walkPath(definition, path);
    var parts = [];
    var resolved = resolvedIteration(run, definition, path, iteration);
    trail.forEach(function (entry) {
      if (!entry.node || entry.node.kind !== 'recursion') return;
      var frame = resolved[entry.node.id];
      if (frame === undefined) return;
      parts.push(logicalId(entry.node.id) + '#' + frame);
    });
    if (!parts.length) return id;
    return parts.join('/') + '/' + id;
  }

  /// 帧段（`numbers#7`）属于哪个递归节点、第几帧；不是该节点的帧段返回 null。
  function frameOfSegment(segment, owner) {
    var match = /^(.+)#(\d+)$/.exec(String(segment == null ? '' : segment));
    if (!match || logicalId(match[1]) !== owner) return null;
    return Number(match[2]);
  }

  /// 某个递归节点在当前层已经跑过的帧号（升序）。
  ///
  /// `prefix` 非空时只数这一层的帧；祖先选了「全部」时（`prefix === null`）
  /// 在这条 key 的祖先段里找该节点的帧，合并所有祖先帧下的结果。
  function iterations(run, definition, path, iteration, recId) {
    var nodes = (run && run.nodes) || {};
    var prefix = framePrefix(definition, path, iteration);
    var owner = logicalId(recId);
    var seen = {};
    var out = [];
    Object.keys(nodes).forEach(function (key) {
      if (prefix !== null && key.indexOf(prefix) !== 0) return;
      var segments = String(key).split('/');
      // 最后一段是节点 id，前面的都是帧段。
      var from = prefix === null ? 0 : prefix.split('/').length - 1;
      for (var index = from; index < segments.length - 1; index += 1) {
        var frame = frameOfSegment(segments[index], owner);
        if (frame === null) continue;
        if (!seen[frame]) {
          seen[frame] = true;
          out.push(frame);
        }
        break;
      }
    });
    return out.sort(function (left, right) { return left - right; });
  }

  /// 递归节点的次数文案：`100 / 200`、`12 次`、`3 层`。
  function iterationText(run, definition, path, iteration, node) {
    if (!node || node.kind !== 'recursion') return '';
    var count = iterations(run, definition, path, iteration, node.id).length;
    var limit = node.mode === 'recurse'
      ? (typeof node.max_depth === 'number' ? node.max_depth : null)
      : (typeof node.max === 'number' ? node.max : null);
    if (node.mode === 'recurse') {
      return count + (limit === null ? ' 层' : ' / ' + limit + ' 层');
    }
    if (limit === null) return count + ' 次';
    return count + ' / ' + limit;
  }

  function nodeState(run, id) {
    var nodes = (run && run.nodes) || {};
    var own = nodes[id];
    if (own && own.state) return own.state;
    var merged = 'idle';
    Object.keys(nodes).forEach(function (key) {
      if (logicalId(key) === id) merged = mergeState(merged, nodes[key].state || 'idle');
    });
    return merged;
  }

  /// 当前路径 / 帧号下的状态：先精确 key，再退回按逻辑 id 聚合。
  function stateAt(run, definition, path, iteration, id) {
    var key = stateKey(definition, path, iteration, id);
    if (key !== null) {
      var nodes = (run && run.nodes) || {};
      if (nodes[key] && nodes[key].state) return nodes[key].state;
    }
    return nodeState(run, id);
  }

  /// 当前路径 / 帧号下的节点视图（抽屉要的是整个 NodeView，不只是状态）。
  function nodeAt(run, definition, path, iteration, id) {
    var nodes = (run && run.nodes) || {};
    var key = stateKey(definition, path, iteration, id);
    if (key !== null && nodes[key]) return nodes[key];
    return pickNode(run, id);
  }

  /// 同一逻辑 id 的多次执行里取状态优先级最高的一次，同优先级取 attempt 更大。
  function pickNode(run, id) {
    var nodes = (run && run.nodes) || {};
    if (nodes[id]) return nodes[id];
    var best = null;
    var bestRank = -1;
    var bestAttempt = -1;
    Object.keys(nodes).forEach(function (key) {
      if (logicalId(key) !== id) return;
      var node = nodes[key];
      var rank = STATE_RANK[node.state] || 0;
      var attempt = node.attempts || 0;
      if (rank > bestRank || (rank === bestRank && attempt >= bestAttempt)) {
        best = node;
        bestRank = rank;
        bestAttempt = attempt;
      }
    });
    return best;
  }

  /// 连线状态按**源节点**推导（#898）：源失败→红、源运行中→蓝虚线、源
  /// 成功→绿；只有下游没走进（未执行/跳过/取消）时把这条线画灰，表示
  /// 数据没有再往下走。下游自己失败不算这条线的错。
  function edgeState(run, definition, path, iteration, edge) {
    var from = stateAt(run, definition, path, iteration, edge.from);
    var to = stateAt(run, definition, path, iteration, edge.to);
    if (from === 'failed') return 'failed';
    if (from === 'started') return 'started';
    if (from === 'pending') return 'pending';
    if (from === 'succeeded') {
      if (to === 'idle' || to === 'skipped' || to === 'cancelled') return 'skipped';
      return 'succeeded';
    }
    if (from === 'skipped') return 'skipped';
    return 'idle';
  }

  function positionOf(definition, node, index) {
    var positions = (definition && definition.layout && definition.layout.positions) || {};
    var position = positions[node.id];
    if (position && typeof position.x === 'number' && typeof position.y === 'number') {
      return { x: position.x, y: position.y };
    }
    return {
      x: 40 + (index % 4) * COL_GAP,
      y: 40 + Math.floor(index / 4) * ROW_GAP
    };
  }

  function nodeBoxes(definition, body) {
    var boxes = {};
    (body.nodes || []).forEach(function (node, index) {
      var position = positionOf(definition, node, index);
      boxes[node.id] = {
        node: node,
        x: position.x,
        y: position.y,
        w: NODE_W,
        h: NODE_H
      };
    });
    return boxes;
  }

  function edgePath(from, to) {
    if (from === to) {
      var loopY = from.y - 70;
      return (
        'M' + (from.x + from.w - 10) + ',' + (from.y + from.h / 2) +
        ' C' + (from.x + from.w + 80) + ',' + loopY +
        ' ' + (from.x - 80) + ',' + loopY +
        ' ' + (from.x + 10) + ',' + (from.y + from.h / 2)
      );
    }
    var x1 = from.x + from.w;
    var y1 = from.y + from.h / 2;
    var x2 = to.x;
    var y2 = to.y + to.h / 2;
    var control = Math.max(40, Math.abs(x2 - x1) / 2);
    return (
      'M' + x1 + ',' + y1 +
      ' C' + (x1 + control) + ',' + y1 +
      ' ' + (x2 - control) + ',' + y2 +
      ' ' + x2 + ',' + y2
    );
  }

  function edgeMidpoint(from, to) {
    if (from === to) return { x: from.x + from.w / 2, y: from.y - 44 };
    return {
      x: (from.x + from.w + to.x) / 2,
      y: (from.y + from.h / 2 + to.y + to.h / 2) / 2
    };
  }

  function kindLabel(kind) {
    var schema = global.FlowV4Schema;
    if (schema && schema.KIND_LABELS && schema.KIND_LABELS[kind]) return schema.KIND_LABELS[kind];
    return KIND_LABELS[kind] || kind || '节点';
  }

  function subtitleOf(node) {
    if (!node) return '';
    if (node.kind === 'task') return node.uses || '(未选能力)';
    if (node.kind === 'subflow') return (node.flow || '(未选子流)') + (node.version ? '@' + node.version : '');
    if (node.kind === 'wait') {
      if (node.for && node.for.signal) return 'signal ' + node.for.signal;
      if (node.for && node.for.duration_ms !== undefined) return node.for.duration_ms + 'ms';
      return 'wait';
    }
    if (node.kind === 'region') return node.mode || 'sequence';
    if (node.kind === 'recursion') return node.mode || 'iterate';
    if (node.kind === 'human') return 'form';
    return '';
  }

  /// 这个节点点进去能不能继续走：region/recursion 有体内节点，subflow 有子 run。
  function drillable(node) {
    if (!node) return false;
    if (node.kind === 'subflow') return true;
    return !!(node.body && Array.isArray(node.body.nodes) && node.body.nodes.length);
  }

  function nodeSvg(box, state, selected, badge) {
    var node = box.node;
    var classes = ['frg-node', 'is-' + state];
    if (selected) classes.push('is-selected');
    if (drillable(node)) classes.push('is-drillable');
    var badgeX = NODE_W - 12;
    var badgeY = -8;
    var mark = drillable(node) ? ' ›' : '';
    return (
      '<g class="' + classes.join(' ') + '" data-frg-node="' + attr(node.id) + '"' +
      (drillable(node) ? ' data-frg-drill="' + (node.kind === 'subflow' ? 'child' : 'body') + '"' : '') +
      ' role="button" tabindex="0" aria-label="' +
      attr(node.id + ' · ' + (STATE_TEXT[state] || state)) +
      '" transform="translate(' + box.x + ',' + box.y + ')">' +
      '<title>' + esc(node.id + ' · ' + (STATE_TEXT[state] || state) + (mark ? ' · 可进入' : '')) + '</title>' +
      '<rect class="frg-box" width="' + NODE_W + '" height="' + NODE_H + '" rx="12"></rect>' +
      '<text class="frg-kind" x="12" y="20">' + esc(kindLabel(node.kind) + ' · ' + node.kind) + '</text>' +
      (badge ? '<text class="frg-count" x="' + (NODE_W - 12) + '" y="20" text-anchor="end">' + esc(badge) + '</text>' : '') +
      '<text class="frg-id" x="12" y="39">' + esc(node.id) + '</text>' +
      '<text class="frg-sub" x="12" y="55">' + esc(subtitleOf(node) + mark) + '</text>' +
      '<g class="frg-badge" transform="translate(' + badgeX + ',' + badgeY + ')">' +
      '<circle r="8"></circle>' +
      '<text y="3.4">' + esc(STATE_ICON[state] || '') + '</text>' +
      '</g>' +
      '</g>'
    );
  }

  function edgeSvg(boxes, edge, state) {
    var from = boxes[edge.from];
    var to = boxes[edge.to];
    if (!from || !to) return '';
    var label = edge.on && edge.on !== 'success' ? 'on: ' + edge.on : '';
    if (edge.when !== undefined && edge.when !== null) label = label ? label + ' · when' : 'when';
    var mid = edgeMidpoint(from, to);
    return (
      '<g class="frg-edge is-' + state + '">' +
      '<path class="frg-edge-line" d="' + edgePath(from, to) + '"></path>' +
      (label
        ? '<text class="frg-edge-label" x="' + mid.x + '" y="' + (mid.y - 6) + '">' + esc(label) + '</text>'
        : '') +
      '</g>'
    );
  }

  /// 生成整张画布的 SVG 内容：先连线后节点，节点在上层。
  function render(definition, run, selection, view) {
    var path = (view && view.path) || [];
    var iteration = (view && view.iteration) || {};
    var body = bodyAt(definition, path);
    var boxes = nodeBoxes(definition, body);
    var edges = (body.edges || [])
      .map(function (edge) {
        return edgeSvg(boxes, edge, edgeState(run, definition, path, iteration, edge));
      })
      .join('');
    var nodes = (body.nodes || [])
      .map(function (node) {
        var box = boxes[node.id];
        if (!box) return '';
        var state = stateAt(run, definition, path, iteration, node.id);
        var badge = iterationText(run, definition, path, iteration, node);
        return nodeSvg(box, state, selection === node.id, badge);
      })
      .join('');
    return {
      html: edges + nodes,
      boxes: boxes,
      empty: !(body.nodes || []).length
    };
  }

  /// 画布内容的包围盒（节点坐标），用于「定位」适配视口。
  function bounds(boxes) {
    var list = Object.keys(boxes || {}).map(function (id) {
      return boxes[id];
    });
    if (!list.length) return null;
    var minX = Infinity;
    var minY = Infinity;
    var maxX = -Infinity;
    var maxY = -Infinity;
    list.forEach(function (box) {
      minX = Math.min(minX, box.x);
      minY = Math.min(minY, box.y);
      maxX = Math.max(maxX, box.x + box.w);
      maxY = Math.max(maxY, box.y + box.h);
    });
    return { x: minX, y: minY, w: maxX - minX, h: maxY - minY };
  }

  /// 子 run id：与引擎的 `child_run_id` 同构——父 run + `.` + 帧限定节点 id 的
  /// 路径转义（`/`→`%2F`、`%`→`%25`）+ `.` + attempt + `.` + 子 flow。
  function childRunId(runId, eventId, attempts, childFlow) {
    if (!runId || !eventId || !childFlow) return '';
    var component = String(eventId).replace(/%/g, '%25').replace(/\//g, '%2F');
    var attempt = attempts === undefined || attempts === null ? 1 : attempts;
    return runId + '.' + component + '.' + attempt + '.' + childFlow;
  }

  global.FlowRunCanvas = {
    render: render,
    bounds: bounds,
    kindLabel: kindLabel,
    stateRank: function (state) {
      return STATE_RANK[state] || 0;
    },
    // #902：下钻用到的纯函数，交给 flows.js 与 guardrail 共用。
    bodyAt: bodyAt,
    recursionPath: recursionPath,
    framePrefix: framePrefix,
    stateKey: stateKey,
    stateAt: stateAt,
    nodeAt: nodeAt,
    walkPath: walkPath,
    resolvedIteration: resolvedIteration,
    eventKeyAt: eventKeyAt,
    iterations: iterations,
    iterationText: iterationText,
    drillable: drillable,
    childRunId: childRunId
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
