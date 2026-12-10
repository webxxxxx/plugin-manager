// 只读运行图的 SVG 生成（纯函数，可被 Node guardrail 直接跑）。
//
// 与编辑器画布共享同一套几何常量（节点 190×64、列距 240、行距 120），但
// 不共享编辑器状态：运行图没有拖拽/连线/检查器，节点与连线只负责表达 run
// 的状态。所有用户数据先转义再拼进 HTML。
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

  /// 连线状态按**源节点**推导（#898）：源失败→红、源运行中→蓝虚线、源
  /// 成功→绿；只有下游没走进（未执行/跳过/取消）时把这条线画灰，表示
  /// 数据没有再往下走。下游自己失败不算这条线的错。
  function edgeState(run, edge) {
    var from = nodeState(run, edge.from);
    var to = nodeState(run, edge.to);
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

  function graphOf(definition) {
    return (definition && definition.graph) || {};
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

  function nodeBoxes(definition) {
    var graph = graphOf(definition);
    var boxes = {};
    (graph.nodes || []).forEach(function (node, index) {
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

  function nodeSvg(box, state, selected) {
    var node = box.node;
    var classes = ['frg-node', 'is-' + state];
    if (selected) classes.push('is-selected');
    var badgeX = NODE_W - 12;
    var badgeY = -8;
    return (
      '<g class="' + classes.join(' ') + '" data-frg-node="' + attr(node.id) + '" role="button" tabindex="0" aria-label="' +
      attr(node.id + ' · ' + (STATE_TEXT[state] || state)) +
      '" transform="translate(' + box.x + ',' + box.y + ')">' +
      '<title>' + esc(node.id + ' · ' + (STATE_TEXT[state] || state)) + '</title>' +
      '<rect class="frg-box" width="' + NODE_W + '" height="' + NODE_H + '" rx="12"></rect>' +
      '<text class="frg-kind" x="12" y="20">' + esc(kindLabel(node.kind) + ' · ' + node.kind) + '</text>' +
      '<text class="frg-id" x="12" y="39">' + esc(node.id) + '</text>' +
      '<text class="frg-sub" x="12" y="55">' + esc(subtitleOf(node)) + '</text>' +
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
  function render(definition, run, selection) {
    var graph = graphOf(definition);
    var boxes = nodeBoxes(definition);
    var edges = (graph.edges || [])
      .map(function (edge) {
        return edgeSvg(boxes, edge, edgeState(run, edge));
      })
      .join('');
    var nodes = (graph.nodes || [])
      .map(function (node) {
        var box = boxes[node.id];
        if (!box) return '';
        return nodeSvg(box, nodeState(run, node.id), selection === node.id);
      })
      .join('');
    return {
      html: edges + nodes,
      boxes: boxes,
      empty: !(graph.nodes || []).length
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

  global.FlowRunCanvas = {
    render: render,
    bounds: bounds,
    kindLabel: kindLabel,
    stateRank: function (state) {
      return STATE_RANK[state] || 0;
    }
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
