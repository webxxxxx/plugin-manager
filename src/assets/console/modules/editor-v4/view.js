// P2-B：flow/2.0 编辑器的视图字符串生成（纯函数，可被 Node guardrail 直接跑）。
//
// 画布/检查器/问题/运行面板都返回 HTML 字符串；editor.js 只负责挂载与事件
// 委托，interaction.js 负责状态与文档修改。所有用户数据先转义再拼进 HTML。
(function (global) {
  'use strict';

  var NODE_W = 190;
  var NODE_H = 64;
  var COL_GAP = 240;
  var ROW_GAP = 120;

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

  function jsonAttr(value) {
    return attr(JSON.stringify(value));
  }

  function schemaOf() {
    return global.FlowV4Schema;
  }

  function mappingOf() {
    return global.FlowV4Mapping;
  }

  function isObject(value) {
    return global.FlowV4Util.isObject(value);
  }

  function isNestedKind(kind) {
    return global.FlowV4Util.isNestedKind(kind);
  }

  function kindLabel(kind) {
    return schemaOf().KIND_LABELS[kind] || kind;
  }

  function graphOf(state) {
    return state.graph();
  }

  function nodeById(graph, id) {
    return (graph.nodes || []).filter(function (node) {
      return node.id === id;
    })[0] || null;
  }

  function positionOf(state, node, index) {
    // 与拖动共用 state.nodePosition，保证没有 layout 的节点点击前后位置一致。
    if (state && typeof state.nodePosition === "function") return state.nodePosition(node.id);
    var position = state.doc.position(node.id);
    if (position) return position;
    return {
      x: 40 + (index % 4) * COL_GAP,
      y: 40 + Math.floor(index / 4) * ROW_GAP
    };
  }

  function nodeBoxes(state) {
    var boxes = {};
    visibleNodes(state).forEach(function (node, index) {
      var position = positionOf(state, node, index);
      boxes[node.id] = {
        node: node,
        index: index,
        x: position.x,
        y: position.y,
        w: NODE_W,
        h: NODE_H
      };
    });
    return boxes;
  }

  // ---- 容器（region / recursion）-----------------------------------------
  /// 折叠态存在文档的 `layout.folded` 里（随保存走）；view 只读，不改文档。
  function foldedIds(state) {
    var doc = state && state.doc;
    if (!doc || typeof doc.foldedIds !== 'function') return [];
    return doc.foldedIds();
  }

  function isFolded(state, id) {
    return foldedIds(state).indexOf(String(id)) >= 0;
  }

  function isFoldable(node) {
    return isNestedKind(node.kind) && isObject(node.body) && Array.isArray(node.body.nodes);
  }

  /// 画布要画的节点：当前图 + 已展开容器的 body，递归；折叠的容器整块跳过。
  /// 节点 id 全定义唯一、坐标也是全局的，一张 boxes 表就够多层共用。
  function visibleNodes(state) {
    var nodes = [];
    (function walk(graph) {
      if (!isObject(graph) || !Array.isArray(graph.nodes)) return;
      graph.nodes.forEach(function (node) {
        nodes.push(node);
        if (isFoldable(node) && !isFolded(state, node.id)) walk(node.body);
      });
    })(graphOf(state));
    return nodes;
  }

  /// 画布要画的边：当前图的边带 index（可选中/删除），容器 body 里的边只读 ——
  /// `selection.index` 指当前图的边序，嵌套边的序号不能混进来。
  function visibleEdges(state) {
    var edges = [];
    (function walk(graph, topLevel) {
      if (!isObject(graph) || !Array.isArray(graph.nodes)) return;
      (graph.edges || []).forEach(function (edge, index) {
        // 嵌套边只读：负数就不会被当成当前图的边序；-1 起还能让回边按序错开。
        edges.push({ edge: edge, index: topLevel ? index : -1 - index });
      });
      graph.nodes.forEach(function (node) {
        if (isFoldable(node) && !isFolded(state, node.id)) walk(node.body, false);
      });
    })(graphOf(state), true);
    return edges;
  }

  /// 已展开容器的框：包住它所有可见后代（含更深层展开的），标题条占顶部 30px。
  function containerFrames(state, boxes) {
    var frames = [];
    (function walk(graph) {
      if (!isObject(graph) || !Array.isArray(graph.nodes)) return;
      graph.nodes.forEach(function (node) {
        if (!isFoldable(node) || isFolded(state, node.id)) return;
        if (isFoldable(node) && !isFolded(state, node.id)) walk(node.body);
        var descendants = [];
        (function collect(child) {
          (child.nodes || []).forEach(function (inner) {
            if (boxes[inner.id]) descendants.push(boxes[inner.id]);
            if (isFoldable(inner) && !isFolded(state, inner.id)) collect(inner.body);
          });
        })(node.body);
        if (!descendants.length) return;
        var minX = Infinity;
        var minY = Infinity;
        var maxX = -Infinity;
        var maxY = -Infinity;
        descendants.forEach(function (box) {
          minX = Math.min(minX, box.x);
          minY = Math.min(minY, box.y);
          maxX = Math.max(maxX, box.x + box.w);
          maxY = Math.max(maxY, box.y + box.h);
        });
        frames.push({
          node: node,
          x: minX - 16,
          y: minY - 42,
          w: maxX - minX + 32,
          h: maxY - minY + 58,
          count: descendants.length
        });
      });
    })(graphOf(state));
    return frames;
  }

  /// 画布用的盒子表：展开的容器在画布上是「框」而不是卡片，盒子得换成框的矩形，
  /// 否则连线会接到隐藏卡片的边上（看着像线飞了），路由也会绕错东西。
  function canvasBoxes(state) {
    var boxes = nodeBoxes(state);
    var frames = containerFrames(state, boxes);
    frames.forEach(function (frame) {
      var box = boxes[frame.node.id];
      if (!box) return;
      box.x = frame.x;
      box.y = frame.y;
      box.w = frame.w;
      box.h = frame.h;
    });
    return { boxes: boxes, frames: frames };
  }

  /// 折叠/展开的小方块：展开的容器标题条上用 ▾，折叠的卡片上用 ▸ + 隐藏数量。
  function foldChip(state, node, x, y, folded) {
    var label = folded ? (node.body.nodes || []).length : 0;
    return (
      '<g class="fv4-fold" data-action="fold-node" data-node="' +
      attr(node.id) +
      '" role="button" tabindex="0" aria-label="' +
      (folded ? '展开' : '折叠') +
      '"><title>' +
      (folded ? '展开' : '折叠') +
      '</title><rect class="fv4-fold-box" x="' +
      x +
      '" y="' +
      y +
      '" width="' +
      (folded && label ? 40 : 18) +
      '" height="16" rx="5"></rect><text class="fv4-fold-glyph" x="' +
      (x + 9) +
      '" y="' +
      (y + 11) +
      '">' +
      (folded ? '▸' : '▾') +
      '</text>' +
      (folded && label
        ? '<text class="fv4-fold-count" x="' + (x + 18) + '" y="' + (y + 11) + '">' + label + '</text>'
        : '') +
      '</g>'
    );
  }

  function containerFrameSvg(state, frame) {
    var node = frame.node;
    var selectedClass = nodeSelected(state, node.id) ? ' fv4-selected' : '';
    return (
      '<g class="fv4-frame' +
      selectedClass +
      '" data-action="node" data-node="' +
      attr(node.id) +
      '"><title>' +
      esc(kindLabel(node.kind) + ' · ' + node.kind + ' · ' + node.id) +
      '</title>' +
      '<rect class="fv4-frame-box" x="' +
      frame.x +
      '" y="' +
      frame.y +
      '" width="' +
      frame.w +
      '" height="' +
      frame.h +
      '" rx="14"></rect>' +
      '<rect class="fv4-frame-head" x="' +
      frame.x +
      '" y="' +
      frame.y +
      '" width="' +
      frame.w +
      '" height="30" rx="14"></rect>' +
      foldChip(state, node, frame.x + 8, frame.y + 7, false) +
      '<g class="fv4-node-icon" transform="translate(' +
      (frame.x + 32) +
      ',' +
      (frame.y + 7) +
      ') scale(0.6667)" aria-hidden="true"><path d="' +
      iconPath(node.kind) +
      '"></path></g>' +
      '<text class="fv4-frame-title" x="' +
      (frame.x + 52) +
      '" y="' +
      (frame.y + 21) +
      '">' +
      esc(truncate(node.id, 24)) +
      '</text>' +
      '<text class="fv4-frame-meta" x="' +
      (frame.x + frame.w - 14) +
      '" y="' +
      (frame.y + 21) +
      '">' +
      esc((node.mode || (node.kind === 'recursion' ? 'iterate' : 'sequence')) + ' · ' + frame.count) +
      '</text>' +
      framePorts(node, frame) +
      '</g>'
    );
  }

  /// 展开的容器画成框，卡片那对端口得照搬一份：不然展开以后连不出线去（只能连入）。
  /// 端口贴在框的竖直中点上，比子节点包围盒宽 16px，不会压到卡片上。
  function framePorts(node, frame) {
    var middle = Math.round(frame.y + frame.h / 2);
    var out = frame.x + frame.w;
    var data = ' data-node="' + attr(node.id) + '"';
    return (
      '<circle class="fv4-port-hit" cx="' +
      frame.x +
      '" cy="' +
      middle +
      '" r="14" data-port="in"' +
      data +
      '></circle>' +
      '<circle class="fv4-port-hit" cx="' +
      out +
      '" cy="' +
      middle +
      '" r="14" data-port="out"' +
      data +
      '></circle>' +
      '<circle class="fv4-port fv4-port-in" cx="' +
      frame.x +
      '" cy="' +
      middle +
      '" r="6" data-port="in"' +
      data +
      '></circle>' +
      '<circle class="fv4-port fv4-port-out" cx="' +
      out +
      '" cy="' +
      middle +
      '" r="6" data-port="out"' +
      data +
      '></circle>'
    );
  }

  // 折线拐角半径：正交路由都是直角，收一点圆角看起来不扎眼。
  var CORNER_RADIUS = 8;
  // 出/入端口的水平引线：线先横着离开卡片再拐弯，别贴着边框垂直走。
  var PORT_STUB = 26;

  /// 正交路由：算一条边的折线点与标签位置（标签落在最长的水平段上）。
  /// 形态：同排直线、跨排折两次、回边绕下方、自环走方括号；前向边如果直连会切
  /// 开中间的节点，换一条空的走廊横穿（见下面的 corridorRoute）。
  /// `index` 只用来把并行回边错开：几条边都走「下方」时逐条加深，不然它们会叠成
  /// 同一条线，看上去像一根。
  /// `boxes` 是画布上所有可见盒子的表（含展开容器的框）；不给就只按起止两端算
  /// （没有画布上下文的调用走这条）。
  function edgeRoute(from, to, index, boxes) {
    // body 边的 index 是负数（-1 起），取绝对值再错开，几条回边才不会叠成一根。
    var stagger = Math.abs(Number(index) || 0) % 4;
    var ports = edgePorts(from, to);
    var sx = ports.sx;
    var sy = ports.sy;
    var tx = ports.tx;
    var ty = ports.ty;
    if (from === to) {
      var top = from.y - 46;
      var right = sx + PORT_STUB;
      var left = from.x - PORT_STUB;
      var loop = [
        { x: sx, y: sy },
        { x: right, y: sy },
        { x: right, y: top },
        { x: left, y: top },
        { x: left, y: sy },
        { x: from.x, y: sy }
      ];
      return { points: loop, label: labelOf(loop) };
    }
    if (tx - sx >= PORT_STUB * 2) return forwardRoute(from, to, boxes);
    var bottom = Math.max(from.y + from.h, to.y + to.h) + 46 + stagger * 24;
    var detour = [
      { x: sx, y: sy },
      { x: sx + PORT_STUB, y: sy },
      { x: sx + PORT_STUB, y: bottom },
      { x: tx - PORT_STUB, y: bottom },
      { x: tx - PORT_STUB, y: ty },
      { x: tx, y: ty }
    ];
    return { points: detour, label: labelOf(detour) };
  }

  // ---- 长边绕行：直连被中间节点挡住时，找一条空的走廊横穿过去 ----------------
  // dagre 给跨层长边插 dummy 节点，让它在中间每一列都占一条空行。我们不往
  // layout 里塞虚拟节点，改成路由时按盒子找走廊：拖动过以后照样成立，也不用把
  // 虚拟点的坐标写进 `layout`。
  var CORRIDOR_MARGIN = 12;

  /// 正交点对点的线段与盒子是否相交：横平竖直，AABB 判定就是精确的。
  function segmentHitsBox(box, start, end) {
    var left = Math.min(start.x, end.x);
    var right = Math.max(start.x, end.x);
    var top = Math.min(start.y, end.y);
    var bottom = Math.max(start.y, end.y);
    return left < box.x + box.w && right > box.x && top < box.y + box.h && bottom > box.y;
  }

  /// 折线里有几段撞上了障碍：候选路径之间靠它比大小。
  function blockedSegmentCount(points, obstacles) {
    var hits = 0;
    for (var index = 1; index < points.length; index += 1) {
      for (var other = 0; other < obstacles.length; other += 1) {
        if (segmentHitsBox(obstacles[other], points[index - 1], points[index])) {
          hits += 1;
          break;
        }
      }
    }
    return hits;
  }

  function encloses(outer, inner) {
    return (
      outer.x <= inner.x &&
      outer.y <= inner.y &&
      outer.x + outer.w >= inner.x + inner.w &&
      outer.y + outer.h >= inner.y + inner.h
    );
  }

  /// 绕开时认的障碍：除起止两端外的所有可见盒子。把起点或终点整个包住的框跳过
  /// —— 那是 body 边自己所在的容器框，绕它等于绕自己。
  function edgeObstacles(from, to, boxes) {
    var list = [];
    Object.keys(boxes || {}).forEach(function (id) {
      var box = boxes[id];
      if (!box || box === from || box === to) return;
      if (encloses(box, from) || encloses(box, to)) return;
      list.push(box);
    });
    return list;
  }

  /// 去掉重合的相邻点：正交路径里的 0 长段只会多出没必要的拐角。
  function dedupe(points) {
    var list = [];
    points.forEach(function (point) {
      var last = list[list.length - 1];
      if (last && Math.abs(last.x - point.x) < 0.5 && Math.abs(last.y - point.y) < 0.5) return;
      list.push(point);
    });
    return list;
  }

  /// 标签压在最长的一段水平线上（正中间）：走向变了也不会压到别的线。
  function labelOf(points) {
    var best = null;
    for (var index = 1; index < points.length; index += 1) {
      var start = points[index - 1];
      var end = points[index];
      if (Math.abs(start.y - end.y) > 0.5) continue;
      var length = Math.abs(end.x - start.x);
      if (!best || length > best.length) {
        best = { length: length, x: (start.x + end.x) / 2, y: start.y };
      }
    }
    return { x: Math.round(best.x), y: Math.round(best.y) - 7 };
  }

  /// 一条边的两端与出/入端口：五种走向都从这几个数起算，别各算一遍。
  function edgePorts(from, to) {
    var sx = from.x + from.w;
    return {
      sx: sx,
      sy: from.y + from.h / 2,
      tx: to.x,
      ty: to.y + to.h / 2,
      outX: sx + PORT_STUB,
      inX: to.x - PORT_STUB
    };
  }

  /// 前向边的两种候选：直连（出端口折两次）与走廊（横穿那一段换个高度）。
  /// 直连没被挡就用它；被挡就找走廊，走廊比直连撞得少才换。
  function forwardRoute(from, to, boxes) {
    var direct = directForward(from, to);
    var obstacles = edgeObstacles(from, to, boxes);
    if (!obstacles.length) return { points: direct, label: labelOf(direct) };
    var directHits = blockedSegmentCount(direct, obstacles);
    if (!directHits) return { points: direct, label: labelOf(direct) };
    var corridor = corridorRoute(from, to, obstacles);
    if (!corridor) return { points: direct, label: labelOf(direct) };
    if (blockedSegmentCount(corridor, obstacles) < directHits) {
      return { points: corridor, label: labelOf(corridor) };
    }
    return { points: direct, label: labelOf(direct) };
  }

  function directForward(from, to) {
    var ports = edgePorts(from, to);
    var sx = ports.sx;
    var sy = ports.sy;
    var tx = ports.tx;
    var ty = ports.ty;
    var outX = ports.outX;
    var inX = ports.inX;
    if (Math.abs(ty - sy) < 1) {
      return [
        { x: sx, y: sy },
        { x: tx, y: ty }
      ];
    }
    return [
      { x: sx, y: sy },
      { x: outX, y: sy },
      { x: outX, y: ty },
      { x: inX, y: ty },
      { x: tx, y: ty }
    ];
  }

  /// 走廊：找一条离目标中线最近的 y，让「出端口 → 横穿 → 入端口」整条线都不撞
  /// 盒子。候选只有各障碍的上下沿（各留 CORRIDOR_MARGIN）与目标中线 —— 能用的
  /// 走廊一定贴着某个盒子的边，不会落在空地正中间。竖着的那两段也要空着：源列
  /// 里可能有比起点卡片更宽的容器框。
  function corridorRoute(from, to, obstacles) {
    var ports = edgePorts(from, to);
    var sx = ports.sx;
    var sy = ports.sy;
    var tx = ports.tx;
    var ty = ports.ty;
    var outX = ports.outX;
    var inX = ports.inX;
    var candidates = [ty];
    obstacles.forEach(function (box) {
      candidates.push(box.y - CORRIDOR_MARGIN, box.y + box.h + CORRIDOR_MARGIN);
    });
    candidates.sort(function (left, right) {
      return Math.abs(left - ty) - Math.abs(right - ty) || left - right;
    });
    for (var index = 0; index < candidates.length; index += 1) {
      var lane = candidates[index];
      if (Math.abs(lane - ty) < 1) continue;
      if (verticalBlocked(outX, sy, lane, obstacles)) continue;
      if (verticalBlocked(inX, lane, ty, obstacles)) continue;
      var run = [
        { x: outX, y: lane },
        { x: inX, y: lane }
      ];
      if (blockedSegmentCount(run, obstacles)) continue;
      return dedupe([
        { x: sx, y: sy },
        { x: outX, y: sy },
        { x: outX, y: lane },
        { x: inX, y: lane },
        { x: inX, y: ty },
        { x: tx, y: ty }
      ]);
    }
    return null;
  }

  function verticalBlocked(x, fromY, toY, obstacles) {
    var run = [
      { x: x, y: fromY },
      { x: x, y: toY }
    ];
    return blockedSegmentCount(run, obstacles) > 0;
  }

  /// 折线 → path：直角处按半径倒圆角，段太短就缩半径（不足 1px 直接走直线）。
  function orthogonalPath(points) {
    if (points.length < 2) return '';
    var d = 'M' + points[0].x + ',' + points[0].y;
    for (var index = 1; index < points.length - 1; index += 1) {
      var previous = points[index - 1];
      var current = points[index];
      var next = points[index + 1];
      var inLength = Math.abs(current.x - previous.x) + Math.abs(current.y - previous.y);
      var outLength = Math.abs(next.x - current.x) + Math.abs(next.y - current.y);
      var radius = Math.min(CORNER_RADIUS, inLength / 2, outLength / 2);
      if (radius < 1) {
        d += 'L' + current.x + ',' + current.y;
        continue;
      }
      var entering = pointTowards(current, previous, radius);
      var leaving = pointTowards(current, next, radius);
      d +=
        'L' +
        entering.x +
        ',' +
        entering.y +
        'Q' +
        current.x +
        ',' +
        current.y +
        ' ' +
        leaving.x +
        ',' +
        leaving.y;
    }
    var last = points[points.length - 1];
    return d + 'L' + last.x + ',' + last.y;
  }

  /// 正交段只有一边非零，按符号从 `from` 往 `to` 退 `distance`。
  function pointTowards(from, to, distance) {
    var dx = to.x - from.x;
    var dy = to.y - from.y;
    return {
      x: from.x + (dx === 0 ? 0 : dx > 0 ? distance : -distance),
      y: from.y + (dy === 0 ? 0 : dy > 0 ? distance : -distance)
    };
  }

  function issueAt(state, nodeId) {
    return (state.issues || []).filter(function (issue) {
      return String(issue.path || '').indexOf('/nodes/' + nodeId) >= 0 && !/\/body\//.test(issue.path);
    });
  }

  function selected(state, kind, id) {
    return !!state.selection && state.selection.kind === kind && String(state.selection.id) === String(id);
  }

  function breadcrumb(state) {
    var parts = ['<button type="button" data-action="leave-all">根图</button>'];
    (state.subflowStack || []).forEach(function (frame, index) {
      parts.push('<span class="fv4-crumb-sep">/</span>');
      parts.push(
        '<button type="button" data-action="leave-subflow" data-depth="' +
          (index + 1) +
          '">子流 ' +
          esc(frame.flow) +
          '</button>'
      );
    });
    (state.graphPath || []).forEach(function (id, index) {
      if (index > 0) parts.push('<span class="fv4-crumb-sep">/</span>');
      parts.push(
        '<button type="button" data-action="leave-graph" data-depth="' +
          (index + 1) +
          '">' +
          esc(id) +
          '</button>'
      );
    });
    return '<div class="fv4-breadcrumb">' + parts.join('') + '</div>';
  }

  /// 节点操作条对所有节点都渲染：选中只切换 fv4-selected 类，由 CSS 控制显隐。
  /// 这样点选节点不必重绘画布，指针下面的 SVG 元素不会被替换，click 才能稳定触发。
  function nodeTools(state, node) {
    var buttons = [
      '<g class="fv4-tool" data-action="duplicate-node" role="button" tabindex="0" aria-label="复制节点"><title>复制节点</title><rect width="22" height="20" rx="6"></rect><text x="11" y="14">⧉</text></g>'
    ];
    if (isNestedKind(node.kind)) {
      buttons.push(
        '<g class="fv4-tool" data-action="enter-body" data-node="' +
          attr(node.id) +
          '" role="button" tabindex="0" aria-label="展开分组"><title>展开分组</title><rect width="22" height="20" rx="6"></rect><text x="11" y="14">▸</text></g>'
      );
    } else if (node.kind === 'subflow' && node.flow) {
      buttons.push(
        '<g class="fv4-tool" data-action="enter-subflow" data-node="' +
          attr(node.id) +
          '" data-flow="' +
          attr(node.flow) +
          '" role="button" tabindex="0" aria-label="展开子流"><title>展开子流</title><rect width="22" height="20" rx="6"></rect><text x="11" y="14">▸</text></g>'
      );
    }
    buttons.push(
      '<g class="fv4-tool fv4-tool-close" data-action="delete-selection" role="button" tabindex="0" aria-label="删除节点"><title>删除节点</title><rect width="22" height="20" rx="6"></rect><text x="11" y="14">✕</text></g>'
    );
    return (
      '<g class="fv4-node-tools" transform="translate(' +
      (NODE_W - buttons.length * 24) +
      ',-27)">' +
      buttons
        .map(function (html, index) {
          return '<g transform="translate(' + index * 24 + ',0)">' + html + '</g>';
        })
        .join('') +
      '</g>'
    );
  }

  /// 卡片上的类型图标：路径画在 24×24 网格里，整组缩到 16px 显示。图标只用一种
  /// 墨色，形状只表达类型不表达状态。
  var NODE_ICONS = {
    task: 'M13 3 5 14h5l-1 7 8-11h-5l1-7',
    activity: 'M3 12h4l2-5 4 10 2-5h6',
    value: 'M4 6h16v12H4zM8 12h8',
    region: 'M3 5h18v14H3zM8 9h8v6H8z',
    subflow: 'M4 4h9v16H4zM14 12h6M17 9l3 3-3 3',
    recursion: 'M18 12a6 6 0 1 1-2-4.5M18 6v5h-5',
    human: 'M12 4a3.2 3.2 0 1 1 0 6.4A3.2 3.2 0 0 1 12 4M5 20c0-3.5 3.1-6.4 7-6.4s7 2.9 7 6.4',
    wait: 'M12 4a8 8 0 1 1 0 16 8 8 0 0 1 0-16M12 8v4.5l3 1.8',
    opaque: 'M12 3 20 8l-8 5-8-5 8-5M4 12l8 5 8-5M4 16l8 5 8-5'
  };

  function iconPath(kind) {
    return NODE_ICONS[kind] || NODE_ICONS.task;
  }

  /// SVG 文本没有省略号：超字数直接截断并补一个 …（宽度按等宽字体估）。
  function truncate(text, limit) {
    var value = String(text === undefined || text === null ? '' : text);
    return value.length > limit ? value.slice(0, limit - 1) + '…' : value;
  }

  function nodeIcon(node) {
    return (
      '<g class="fv4-node-icon fv4-icon-' +
      attr(node.kind) +
      '" transform="translate(12,12) scale(0.6667)" aria-hidden="true"><path d="' +
      iconPath(node.kind) +
      '"></path></g>'
    );
  }

  /// 同一份图标路径的另一种画法：左侧目录不在画布那个大 SVG 里，要独立小 svg。
  /// 图标只用一种墨色（见 editor.css 的 `.fv4-node-icon` / `.fv4-cat-icon`），
  /// 形状只表达类型。
  function iconSvg(kind, size) {
    var px = Number(size) > 0 ? Number(size) : 18;
    return (
      '<svg class="fv4-cat-icon" viewBox="0 0 24 24" width="' +
      px +
      '" height="' +
      px +
      '" aria-hidden="true"><path d="' +
      iconPath(kind) +
      '"></path></svg>'
    );
  }

  /// 单个算子的紧凑写法：`$from /nodes/a/out`、`$join [$from /a, x]`。
  /// 只认一个 `$` 键的对象（多键或没有算子的对象交给调用方兜底）。
  function expressionText(value, depth) {
    if (!isObject(value)) return '';
    var ops = Object.keys(value).filter(function (key) {
      return key.charAt(0) === '$';
    });
    if (ops.length !== 1) return '';
    return ops[0] + ' ' + operandText(value[ops[0]], depth === undefined ? 1 : depth);
  }

  /// 操作数写法：字符串不套引号（卡片窄），数组展开成 `[…]`，嵌套算子递归，
  /// 深度到 3 就把对象折叠成 `{…}`，免得一行里塞下整棵表达式。
  function operandText(value, depth) {
    if (typeof value === 'string') return value;
    if (typeof value === 'number' || typeof value === 'boolean') return String(value);
    if (Array.isArray(value)) {
      return '[' + value.map(function (item) { return operandText(item, depth + 1); }).join(', ') + ']';
    }
    if (isObject(value)) {
      if (depth >= 3) return '{…}';
      var nested = expressionText(value, depth + 1);
      if (nested) return nested;
      return '{…}';
    }
    return String(value);
  }

  /// 卡片第二行：优先列输出字段（`out` 的对象键）；`out` 只有一个表达式时直接
  /// 显示这个表达式；都没有就退到最能说明这条节点的那个字段，别留一行空白。
  function outputFieldLine(node) {
    var out = node.out;
    if (isObject(out)) {
      var keys = Object.keys(out).filter(function (key) {
        return key.charAt(0) !== '$';
      });
      if (keys.length) {
        keys.sort();
        var shown = keys.slice(0, 3).join(', ');
        return 'out: ' + shown + (keys.length > 3 ? ' +' + (keys.length - 3) : '');
      }
      var expression = expressionText(out);
      if (expression) return 'out: ' + expression;
    }
    if (node.kind === 'task') return node.uses ? 'uses: ' + node.uses : '(未选能力)';
    if (node.kind === 'activity') return node.uses ? 'uses: ' + node.uses : '(未选能力)';
    if (node.kind === 'subflow') return node.flow ? 'flow: ' + node.flow : '(未选子流)';
    if (node.kind === 'region') return 'mode: ' + (node.mode || 'sequence');
    if (node.kind === 'recursion') return 'mode: ' + (node.mode || 'iterate');
    if (node.kind === 'human') return node.form ? 'form' : '';
    if (node.kind === 'wait') return node.for && node.for.signal ? 'signal' : 'duration';
    if (node.kind === 'opaque') return node.origin && node.origin.format ? node.origin.format : 'opaque';
    return '';
  }

  function nodeSvg(state, boxes, key, node) {
    var box = boxes[node.id];
    if (!box) return '';
    var issues = issueAt(state, node.id);
    var classes = ['fv4-node'];
    if (nodeSelected(state, node.id)) classes.push('fv4-selected');
    if (issues.length) classes.push('fv4-has-issue');
    var ports =
      '<circle class="fv4-port-hit" cx="0" cy="' +
      NODE_H / 2 +
      '" r="14" data-port="in" data-node="' +
      attr(node.id) +
      '"></circle>' +
      '<circle class="fv4-port-hit" cx="' +
      NODE_W +
      '" cy="' +
      NODE_H / 2 +
      '" r="14" data-port="out" data-node="' +
      attr(node.id) +
      '"></circle>' +
      '<circle class="fv4-port fv4-port-in" cx="0" cy="' +
      NODE_H / 2 +
      '" r="6" data-port="in" data-node="' +
      attr(node.id) +
      '"></circle>' +
      '<circle class="fv4-port fv4-port-out" cx="' +
      NODE_W +
      '" cy="' +
      NODE_H / 2 +
      '" r="6" data-port="out" data-node="' +
      attr(node.id) +
      '"></circle>';
    return (
      '<g class="' +
      classes.join(' ') +
      '" data-action="node" data-node="' +
      attr(node.id) +
      '" transform="translate(' +
      box.x +
      ',' +
      box.y +
      ')">' +
      '<rect class="fv4-box" width="' +
      NODE_W +
      '" height="' +
      NODE_H +
      '" rx="12"></rect>' +
      '<title>' +
      esc(kindLabel(node.kind) + ' · ' + node.kind + ' · ' + node.id) +
      '</title>' +
      nodeIcon(node) +
      '<text class="fv4-node-id" x="36" y="23">' +
      esc(truncate(node.id, 20)) +
      '</text>' +
      '<text class="fv4-node-out" x="12" y="47">' +
      esc(truncate(outputFieldLine(node), 30)) +
      '</text>' +
      (isFoldable(node) && isFolded(state, node.id)
        ? foldChip(state, node, NODE_W - 56, 8, true)
        : '') +
      (issues.length
        ? '<circle class="fv4-issue-dot" cx="' + (NODE_W - 12) + '" cy="12" r="5"></circle>'
        : '') +
      ports +
      nodeTools(state, node) +
      '</g>'
    );
  }

  function edgeSvg(state, boxes, edge, index) {
    var from = boxes[edge.from];
    var to = boxes[edge.to];
    if (!from || !to) return '';
    // `index < 0`：容器 body 里的边，只画不接事件（选中/删除按当前图的边序走）。
    var interactive = index >= 0;
    var classes = ['fv4-edge'];
    var selfLoop = from === to;
    if (selfLoop) classes.push('fv4-self');
    if (
      interactive &&
      state.selection &&
      state.selection.kind === 'edge' &&
      state.selection.index === index
    ) {
      classes.push('fv4-selected');
    }
    var label = edge.on && edge.on !== 'success' ? edge.on : '';
    // `when: null` 等于未设置（#876），别在画布上标一个空的 when。
    if (edge.when !== undefined && edge.when !== null) label = (label ? label + ' · ' : '') + 'when';
    var route = edgeRoute(from, to, index, boxes);
    var path = orthogonalPath(route.points);
    var mid = route.label;
    var selected =
      interactive &&
      state.selection &&
      state.selection.kind === 'edge' &&
      state.selection.index === index;
    return (
      '<g class="' +
      classes.join(' ') +
      '"' +
      (interactive ? ' data-action="edge" data-edge="' + index + '"' : '') +
      (selfLoop ? ' data-self="1"' : '') +
      '>' +
      // 加宽的透明命中区：细线本身不好点（旧版整条边可点）。
      '<path class="fv4-edge-hit" d="' +
      path +
      '"></path>' +
      '<path class="fv4-edge-line" d="' +
      path +
      '"></path>' +
      (label
        ? '<text class="fv4-edge-label" x="' +
          mid.x +
          '" y="' +
          (mid.y - 6) +
          '">' +
          esc(label) +
          '</text>'
        : '') +
      (selected
        ? '<g class="fv4-edge-delete" data-action="delete-edge" data-edge="' +
          index +
          '" role="button" tabindex="0" aria-label="删除连线" title="删除连线"><title>删除连线</title><circle cx="' +
          mid.x +
          '" cy="' +
          mid.y +
          '" r="10"></circle><text x="' +
          mid.x +
          '" y="' +
          (mid.y + 4) +
          '">✕</text></g>'
        : '') +
      '</g>'
    );
  }

  function catalogUses(row) {
    if (row && row.uses) return String(row.uses);
    var major = row && row.major !== undefined && row.major !== null ? row.major : 1;
    return String((row && row.service) || '') + '.' + String((row && row.capability) || '') + '@' + major;
  }

  function catalogGroupName(row) {
    return String((row && (row.service || row.capability)) || '能力');
  }

  function catalogMatches(state, row) {
    var query = String(state.query || '').trim().toLowerCase();
    if (!query) return true;
    return [catalogUses(row), row.desc || '', row.capability || '', row.service || '']
      .join(' ')
      .toLowerCase()
      .indexOf(query) >= 0;
  }

  function kindSection(state) {
    var query = String(state.query || '').trim().toLowerCase();
    return (
      '<div class="fv4-cat-section" data-role="kinds">' +
      schemaOf()
        .NODE_KINDS.filter(function (kind) {
          if (!query) return true;
          return (kindLabel(kind) + ' ' + kind).toLowerCase().indexOf(query) >= 0;
        })
        .map(function (kind) {
          var selectedRow =
            state.leftSelected && state.leftSelected.kind === 'node' && state.leftSelected.value === kind;
          return (
            '<div class="fv4-cat-row fv4-cat-kind' +
            (selectedRow ? ' fv4-row-selected' : '') +
            '" draggable="true" data-row="node" data-kind="' +
            attr(kind) +
            '" role="button" tabindex="0">' +
            iconSvg(kind, 18) +
            '<span class="fv4-cat-main"><span class="fv4-cat-name">' +
            esc(kindLabel(kind)) +
            '</span><span class="fv4-cat-desc">' +
            esc(kind) +
            '</span></span>' +
            '<button type="button" class="fv4-cat-add" data-action="add-row" data-add-kind="' +
            attr(kind) +
            '" aria-label="添加' +
            attr(kindLabel(kind)) +
            '">＋</button></div>'
          );
        })
        .join('') +
      '</div>'
    );
  }

  function flowSection(state) {
    var query = String(state.query || '').trim().toLowerCase();
    var flows = (state.flows || []).filter(function (flow) {
      if (!query) return true;
      return (String(flow.id) + ' ' + String(flow.desc || '')).toLowerCase().indexOf(query) >= 0;
    });
    if (!flows.length) {
      return (
        '<div class="fv4-cat-empty">' +
        (query ? '没有匹配的流' : '没有已定义的流') +
        '</div>'
      );
    }
    return (
      '<div class="fv4-cat-section" data-role="flows">' +
      flows
        .map(function (flow) {
          var selectedRow =
            state.leftSelected && state.leftSelected.kind === 'flow' && state.leftSelected.value === flow.id;
          return (
            '<div class="fv4-cat-row fv4-cat-flow' +
            (selectedRow ? ' fv4-row-selected' : '') +
            '" draggable="true" data-row="flow" data-flow="' +
            attr(flow.id) +
            '" role="button" tabindex="0" title="' +
            attr(flow.desc || flow.id) +
            '"><span class="fv4-cat-main"><span class="fv4-cat-name">' +
            esc(flow.id) +
            '</span><span class="fv4-cat-desc">' +
            esc(flow.desc || '') +
            '</span></span>' +
            '<button type="button" class="fv4-cat-add" data-action="add-row" data-add-subflow="' +
            attr(flow.id) +
            '" title="添加为子流" aria-label="添加 ' +
            attr(flow.id) +
            ' 为子流">＋</button></div>'
          );
        })
        .join('') +
      '</div>'
    );
  }

  function catalogSection(state) {
    var rows = (state.catalog || []).filter(function (row) {
      return row.service !== 'mcp' && row.service !== 'svc' && catalogMatches(state, row);
    });
    var groups = {};
    rows.forEach(function (row) {
      var name = catalogGroupName(row);
      (groups[name] = groups[name] || []).push(row);
    });
    var names = Object.keys(groups).sort();
    if (!names.length) {
      return (
        '<div class="fv4-cat-empty">' +
        (state.catalog && state.catalog.length ? '没有匹配的能力' : '能力目录为空或未加载') +
        '</div>'
      );
    }
    var open = state.leftGroups || {};
    return names
      .map(function (name) {
        var expanded = open[name] === true;
        var body = expanded
          ? groups[name]
              .map(function (row) {
                var uses = catalogUses(row);
                var effect = row.effect ? String(row.effect) : '';
                var selectedRow =
                  state.leftSelected &&
                  state.leftSelected.kind === 'capability' &&
                  state.leftSelected.value === uses;
                return (
                  '<div class="fv4-cat-row fv4-cat-cap' +
                  (selectedRow ? ' fv4-row-selected' : '') +
                  '" draggable="true" data-row="capability" data-uses="' +
                  attr(uses) +
                  '" role="button" tabindex="0" title="' +
                  attr(uses + (row.desc ? ' · ' + row.desc : '')) +
                  '"><span class="fv4-cat-main"><span class="fv4-cat-name">' +
                  esc(row.capability || uses) +
                  '</span><span class="fv4-cat-desc">' +
                  esc(row.desc || '') +
                  '</span></span>' +
                  (effect
                    ? '<span class="fv4-cat-tag fv4-effect-' + attr(effect) + '">' + esc(effect) + '</span>'
                    : '') +
                  '<button type="button" class="fv4-cat-add" data-action="add-row" data-add-uses="' +
                  attr(uses) +
                  '" aria-label="添加 ' +
                  attr(uses) +
                  '">＋</button></div>'
                );
              })
              .join('')
          : '';
        return (
          '<div class="fv4-cat-group' +
          (expanded ? ' fv4-open' : '') +
          '"><button type="button" class="fv4-cat-head" data-action="toggle-group" data-group="' +
          attr(name) +
          '" aria-expanded="' +
          (expanded ? 'true' : 'false') +
          '"><span class="fv4-cat-chev">' +
          (expanded ? '▾' : '▸') +
          '</span><span class="fv4-cat-name">' +
          esc(name) +
          '</span><span class="fv4-cat-count">' +
          groups[name].length +
          '</span></button>' +
          body +
          '</div>'
        );
      })
      .join('');
  }

  function mcpSection(state) {
    var servers = state.mcpServers || [];
    var query = String(state.query || '').trim().toLowerCase();
    if (!servers.length) return '<div class="fv4-cat-empty">没有 MCP server（在设置里配置）</div>';
    var filtered = servers.filter(function (server) {
      if (!query) return true;
      var name = server.name || String(server);
      var tools = state.mcpTools[name] || [];
      return (
        name.toLowerCase().indexOf(query) >= 0 ||
        tools.some(function (tool) {
          return String(tool.name || '').toLowerCase().indexOf(query) >= 0;
        })
      );
    });
    if (!filtered.length) return '<div class="fv4-cat-empty">没有匹配的 MCP 工具</div>';
    return (
      '<div class="fv4-cat-section" data-role="mcp">' +
      filtered
        .map(function (server) {
          var name = server.name || String(server);
          var tools = state.mcpTools[name] || [];
          var open = !!state.mcpOpen[name];
          var body = open
            ? tools.length
              ? tools
                  .map(function (tool) {
                    var selectedRow =
                      state.leftSelected &&
                      state.leftSelected.kind === 'mcp' &&
                      state.leftSelected.value === name + '/' + tool.name;
                    return (
                      '<div class="fv4-cat-row fv4-cat-cap' +
                      (selectedRow ? ' fv4-row-selected' : '') +
                      '" draggable="true" data-row="mcp" data-server="' +
                      attr(name) +
                      '" data-tool="' +
                      attr(tool.name) +
                      '" role="button" tabindex="0"><span class="fv4-cat-main"><span class="fv4-cat-name">' +
                      esc(tool.name) +
                      '</span><span class="fv4-cat-desc">' +
                      esc(tool.description || '') +
                      '</span></span>' +
                      '<button type="button" class="fv4-cat-add" data-action="add-row" data-add-mcp="1" data-add-server="' +
                      attr(name) +
                      '" data-add-tool="' +
                      attr(tool.name) +
                      '" aria-label="添加 ' +
                      attr(name + '/' + tool.name) +
                      '">＋</button></div>'
                    );
                  })
                  .join('')
              : '<div class="fv4-cat-empty">没有工具或还没加载</div>'
            : '';
          return (
            '<div class="fv4-cat-group' +
            (open ? ' fv4-open' : '') +
            '"><button type="button" class="fv4-cat-head" data-action="toggle-mcp" data-server="' +
            attr(name) +
            '" aria-expanded="' +
            (open ? 'true' : 'false') +
            '"><span class="fv4-cat-chev">' +
            (open ? '▾' : '▸') +
            '</span><span class="fv4-cat-name">' +
            esc(name) +
            '</span></button>' +
            body +
            '</div>'
          );
        })
        .join('') +
      '</div>'
    );
  }

  function catalogPane(state) {
    var kind = state.kind || 'node';
    var chips = [
      ['node', '节点'],
      ['flow', '流'],
      ['capability', '能力'],
      ['mcp', 'MCP']
    ];
    return (
      '<div class="fv4-cat-head-bar"><input id="fv4Search" type="search" class="fv4-cat-search" placeholder="搜索节点、流、能力或 MCP 工具…" value="' +
      attr(state.query || '') +
      '" autocomplete="off" aria-label="搜索节点、能力或 MCP 工具"><div class="fv4-cat-chips">' +
      chips
        .map(function (pair) {
          return (
            '<button type="button" class="fv4-chip' +
            (kind === pair[0] ? ' on' : '') +
            '" data-action="set-kind" data-kind="' +
            pair[0] +
            '">' +
            pair[1] +
            '</button>'
          );
        })
        .join('') +
      '</div></div><div class="fv4-cat-body">' +
      (kind === 'node' ? kindSection(state) : '') +
      (kind === 'flow' ? flowSection(state) : '') +
      (kind === 'capability' ? catalogSection(state) : '') +
      (kind === 'mcp' ? mcpSection(state) : '') +
      '</div>'
    );
  }

  function viewportTransform(viewport) {
    var value = viewport || { x: 0, y: 0, zoom: 1 };
    return (
      'translate(' + value.x + ',' + value.y + ') scale(' + value.zoom + ')'
    );
  }

  /// 连线预览的坐标与可见性：画布标记与就地更新共用这一份，避免两处各写一遍。
  function connectAttrs(state) {
    var connect = state.connect;
    return {
      on: !!connect,
      x1: connect ? connect.x1 : 0,
      y1: connect ? connect.y1 : 0,
      x2: connect ? connect.x2 : 0,
      y2: connect ? connect.y2 : 0
    };
  }

  function nodeSelected(state, id) {
    return selected(state, 'node', id);
  }

  /// 小地图的取景：节点包围盒 ∪ 当前视口（视口可能扫到节点外），加了留白。
  /// 画布尺寸由 editor.js 量完写进 `state.canvasSize`，测试里走缺省的 900×640。
  function minimapView(state, boxes) {
    var ids = Object.keys(boxes);
    if (!ids.length) return null;
    var minX = Infinity;
    var minY = Infinity;
    var maxX = -Infinity;
    var maxY = -Infinity;
    ids.forEach(function (id) {
      var box = boxes[id];
      minX = Math.min(minX, box.x);
      minY = Math.min(minY, box.y);
      maxX = Math.max(maxX, box.x + box.w);
      maxY = Math.max(maxY, box.y + box.h);
    });
    var size = state.canvasSize || {};
    var width = Number(size.width) > 0 ? Number(size.width) : 900;
    var height = Number(size.height) > 0 ? Number(size.height) : 640;
    var viewport = state.viewport || { x: 0, y: 0, zoom: 1 };
    var zoom = viewport.zoom > 0 ? viewport.zoom : 1;
    var rect = {
      x: Math.round((-viewport.x / zoom) * 10) / 10,
      y: Math.round((-viewport.y / zoom) * 10) / 10,
      w: Math.round((width / zoom) * 10) / 10,
      h: Math.round((height / zoom) * 10) / 10
    };
    var left = Math.min(minX, rect.x);
    var top = Math.min(minY, rect.y);
    var right = Math.max(maxX, rect.x + rect.w);
    var bottom = Math.max(maxY, rect.y + rect.h);
    var pad = 40;
    return {
      x: left - pad,
      y: top - pad,
      w: right - left + pad * 2,
      h: bottom - top + pad * 2,
      rect: rect,
      nodes: ids.map(function (id) {
        var box = boxes[id];
        return { x: box.x, y: box.y, w: box.w, h: box.h };
      })
    };
  }

  function minimapSvg(state, boxes) {
    var view = minimapView(state, boxes);
    if (!view) return '';
    return (
      '<div class="fv4-minimap" data-action="minimap" title="小地图：点一下把视口挪到那里">' +
      '<svg viewBox="' +
      view.x +
      ' ' +
      view.y +
      ' ' +
      view.w +
      ' ' +
      view.h +
      '" preserveAspectRatio="xMidYMid meet">' +
      view.nodes
        .map(function (rect) {
          return (
            '<rect class="fv4-mini-node" x="' +
            rect.x +
            '" y="' +
            rect.y +
            '" width="' +
            rect.w +
            '" height="' +
            rect.h +
            '" rx="10"></rect>'
          );
        })
        .join('') +
      '<rect class="fv4-mini-view" x="' +
      view.rect.x +
      '" y="' +
      view.rect.y +
      '" width="' +
      view.rect.w +
      '" height="' +
      view.rect.h +
      '"></rect>' +
      '</svg></div>'
    );
  }

  function canvas(state) {
    var graph = graphOf(state);
    var layout = canvasBoxes(state);
    var boxes = layout.boxes;
    var frames = layout.frames;
    var framed = {};
    frames.forEach(function (frame) {
      framed[frame.node.id] = true;
    });
    // 连线预览始终留在 DOM 里：拖线时只改 x1/y1/x2/y2 与 on 类，
    // 不重绘整块 SVG（重绘会把指针下面的元素换掉）。
    var connect = connectAttrs(state);
    var connectLine =
      '<line class="fv4-connect-line' +
      (connect.on ? ' on' : '') +
      '" x1="' +
      connect.x1 +
      '" y1="' +
      connect.y1 +
      '" x2="' +
      connect.x2 +
      '" y2="' +
      connect.y2 +
      '"></line>';
    return (
      '<div class="fv4-canvas-head">' +
      ((state.subflowStack || []).length || (state.graphPath || []).length
        ? '<button type="button" class="ghost fv4-mini fv4-back" data-action="back">← 返回</button>'
        : '') +
      breadcrumb(state) +
      '<span class="fv4-canvas-actions">' +
      '<button type="button" class="ghost fv4-mini" data-action="arrange-graph" title="按依赖分层整理节点（容器内部一起排），再装进视口">整理</button>' +
      '<button type="button" class="ghost fv4-mini" data-action="center-graph" title="把视口拉回节点包围盒中心">定位</button>' +
      '<button type="button" class="ghost fv4-mini" data-action="reload-flow" title="从控制面重新载入当前定义，丢弃本地改动">刷新</button>' +
      '</span>' +
      '</div>' +
      '<div class="fv4-canvas-wrap">' +
      '<svg class="fv4-canvas" data-action="canvas" width="100%" height="100%">' +
      '<g class="fv4-viewport" transform="' +
      viewportTransform(state.viewport) +
      '">' +
      frames
        .map(function (frame) {
          return containerFrameSvg(state, frame);
        })
        .join('') +
      visibleEdges(state)
        .map(function (item) {
          return edgeSvg(state, boxes, item.edge, item.index);
        })
        .join('') +
      visibleNodes(state)
        .filter(function (node) {
          return !framed[node.id];
        })
        .map(function (node) {
          return nodeSvg(state, boxes, null, node);
        })
        .join('') +
      connectLine +
      '</g>' +
      '</svg>' +
      '<div class="fv4-canvas-empty"' +
      ((graph.nodes || []).length ? ' hidden' : '') +
      '><strong>还没有节点</strong><span>从节点列表添加节点，再从右侧端口拖线到目标节点</span><button type="button" class="ghost fv4-mini" data-action="show-catalog">去添加节点</button></div>' +
      '</div>' +
      minimapSvg(state, boxes) +
      '<p class="fv4-hint">拖节点移动；从右侧端口拖到目标节点连线；滚轮缩放；Delete 删除选中；双击 region/recursion 进入 body，双击 subflow 进入子流定义。</p>'
    );
  }

  // ---- 检查器 ------------------------------------------------------------

  function fieldValue(state, node, path) {
    var target = node;
    for (var index = 0; index < path.length; index += 1) {
      if (!isObject(target)) return undefined;
      target = target[path[index]];
    }
    return target;
  }

  function jsonText(value) {
    if (value === undefined) return '';
    try {
      return JSON.stringify(value, null, 2);
    } catch (error) {
      return '';
    }
  }

  /// 单行控件用紧凑 JSON；多行展示仍用 jsonText。
  function jsonInline(value) {
    if (value === undefined || value === null) return '';
    try {
      return JSON.stringify(value);
    } catch (error) {
      return '';
    }
  }

  /// `<option>` 列表；`labels` 给显示文案与存盘值不同的枚举（例如映射类型）。
  function options(values, current, labels) {
    return values
      .map(function (value) {
        var selectedAttr = String(value) === String(current) ? ' selected' : '';
        var text = labels && labels[value] !== undefined ? labels[value] : value;
        return '<option value="' + attr(value) + '"' + selectedAttr + '>' + esc(text) + '</option>';
      })
      .join('');
  }

  function controlFor(state, node, field, path) {
    var value = fieldValue(state, node, path);
    var data =
      ' data-action="set-node" data-node="' +
      attr(node.id) +
      '" data-path="' +
      jsonAttr(path) +
      '"';
    if (node.kind === 'subflow' && field.key === 'flow' && state.flows && state.flows.length) {
      var ids = state.flows.map(function (flow) {
        return flow.id;
      });
      if (value && ids.indexOf(value) < 0) ids.push(value);
      return (
        '<select' +
        data +
        ' data-type="string"><option value="">（选择子流）</option>' +
        ids
          .map(function (id) {
            return (
              '<option value="' + attr(id) + '"' + (id === value ? ' selected' : '') + '>' + esc(id) + '</option>'
            );
          })
          .join('') +
        '</select>'
      );
    }
    if (field.type === 'mapping') return mappingEditor(state, node, field, path);
    if (field.type === 'graph') {
      return (
        '<button type="button" class="ghost fv4-body-button" data-action="enter-body" data-node="' +
        attr(node.id) +
        '">进入 body（' +
        (((node.body && node.body.nodes) || []).length) +
        ' 个节点）</button>'
      );
    }
    if (field.type === 'object') {
      var children = (field.fields || [])
        .map(function (child) {
          return (
            '<label class="fv4-field' +
            (needsOwnLine(child) ? ' fv4-field-complex' : '') +
            '"><span>' +
            esc(child.label || child.key) +
            '</span>' +
            controlFor(state, node, child, path.concat([child.key])) +
            '</label>'
          );
        })
        .join('');
      if (field.open) {
        return (
          '<textarea class="fv4-json" rows="3" data-type="json"' +
          data +
          '>' +
          esc(jsonText(value)) +
          '</textarea>'
        );
      }
      return '<div class="fv4-object">' + children + '</div>';
    }
    if (field.type === 'uses') {
      var known = [];
      (state.catalog || []).forEach(function (row) {
        var uses = catalogUses(row);
        if (uses && known.indexOf(uses) < 0) known.push(uses);
      });
      if (known.length) {
        var selectedUses = value === undefined || value === null ? '' : String(value);
        if (selectedUses && known.indexOf(selectedUses) < 0) known.unshift(selectedUses);
        return (
          '<select data-type="string"' +
          data +
          '><option value="">（选择能力）</option>' +
          options(known, selectedUses) +
          '</select>'
        );
      }
    }
    if (field.type === 'enum') {
      return '<select data-type="string"' + data + '>' + options(field.values || [], value) + '</select>';
    }
    if (field.type === 'join') {
      var mode = isObject(value) ? value.mode : value === undefined ? 'all' : value;
      return (
        '<select data-type="join"' +
        data +
        '>' +
        options(['all', 'any', 'quorum', 'best_effort', 'no_failure'], mode) +
        '</select>'
      );
    }
    if (field.type === 'wait_for') {
      var duration = !isObject(value) || value.duration_ms !== undefined;
      var waitPath = duration ? path.concat(['duration_ms']) : path.concat(['signal']);
      return (
        '<select data-action="set-wait-kind" data-node="' +
        attr(node.id) +
        '" data-path="' +
        jsonAttr(path) +
        '" data-type="wait-kind">' +
        options(['duration_ms', 'signal'], duration ? 'duration_ms' : 'signal') +
        '</select>' +
        '<input class="fv4-inline" data-action="set-node" data-node="' +
        attr(node.id) +
        '" data-path="' +
        jsonAttr(waitPath) +
        '" data-type="' +
        (duration ? 'integer' : 'string') +
        '" value="' +
        attr(duration ? (isObject(value) ? value.duration_ms : '') : isObject(value) ? value.signal : '') +
        '">'
      );
    }
    if (field.type === 'integer' || field.type === 'number') {
      return '<input type="number" data-type="' + field.type + '"' + data + ' value="' + attr(value === undefined ? '' : value) + '">';
    }
    if (field.type === 'boolean') {
      return (
        '<input type="checkbox" data-type="boolean"' +
        data +
        (value ? ' checked' : '') +
        '>'
      );
    }
    if (field.type === 'json') {
      return (
        '<textarea class="fv4-json" rows="4" data-type="json"' +
        data +
        '>' +
        esc(jsonText(value)) +
        '</textarea>'
      );
    }
    return (
      '<input class="fv4-inline" data-type="' +
      'string' +
      '"' +
      data +
      ' value="' +
      attr(value === undefined ? '' : value) +
      '">'
    );
  }

  /// 复杂/嵌套字段独占一行；简单字段保持 label 与控件同一行。
  function needsOwnLine(field) {
    return ['mapping', 'object', 'graph', 'json', 'list'].indexOf(field.type) >= 0;
  }

  // 人工节点的 form.schema 用结构化表单编辑；等价于一组 JSON Schema
  // properties + required + additionalProperties。
  var FORM_FIELD_TYPES = ['string', 'number', 'integer', 'boolean', 'object', 'array'];

  function humanFormField(state, node, flagged) {
    var form = isObject(node.form) ? node.form : {};
    var schema = isObject(form.schema) ? form.schema : { type: 'object', properties: {} };
    var props = isObject(schema.properties) ? schema.properties : {};
    var required = Array.isArray(schema.required) ? schema.required : [];
    var rows = Object.keys(props)
      .map(function (key) {
        var prop = isObject(props[key]) ? props[key] : {};
        var kind = Array.isArray(prop.type) ? prop.type[0] : prop.type || 'string';
        return (
          '<div class="fv4-schema-row">' +
          '<div class="fv4-schema-line">' +
          '<input class="fv4-inline" data-action="human-schema-key" data-node="' +
          attr(node.id) +
          '" data-old="' +
          attr(key) +
          '" value="' +
          attr(key) +
          '" placeholder="字段名" aria-label="字段名">' +
          '<select class="fv4-schema-type" data-action="human-schema-type" data-node="' +
          attr(node.id) +
          '" data-key="' +
          attr(key) +
          '" data-type="string">' +
          options(FORM_FIELD_TYPES, kind) +
          '</select>' +
          '<button type="button" class="fv4-icon-btn danger" data-action="human-schema-remove" data-node="' +
          attr(node.id) +
          '" data-key="' +
          attr(key) +
          '" title="删除字段" aria-label="删除字段">×</button>' +
          '</div>' +
          '<div class="fv4-schema-line">' +
          '<input class="fv4-inline" data-action="human-schema-title" data-node="' +
          attr(node.id) +
          '" data-key="' +
          attr(key) +
          '" value="' +
          attr(prop.title || '') +
          '" placeholder="标题（可选）" aria-label="标题">' +
          '<label class="fv4-schema-required"><input type="checkbox" data-action="human-schema-required" data-node="' +
          attr(node.id) +
          '" data-key="' +
          attr(key) +
          '"' +
          (required.indexOf(key) >= 0 ? ' checked' : '') +
          '> 必填</label>' +
          '</div></div>'
        );
      })
      .join('');
    return (
      '<div class="fv4-field fv4-field-complex' +
      (flagged ? ' fv4-flagged' : '') +
      '"><span class="fv4-field-label">表单 *</span><div class="fv4-schema-editor">' +
      (rows || '<p class="fv4-note">还没有字段；先在下面加一个。</p>') +
      '<div class="fv4-schema-add"><input class="fv4-inline" data-role="human-schema-key" placeholder="字段名" aria-label="新字段名">' +
      '<button type="button" class="fv4-icon-btn" data-action="human-schema-add" data-node="' +
      attr(node.id) +
      '" title="添加字段" aria-label="添加字段">＋</button></div>' +
      '<label class="fv4-schema-extra"><input type="checkbox" data-action="human-schema-additional" data-node="' +
      attr(node.id) +
      '"' +
      (schema.additionalProperties === true ? ' checked' : '') +
      '> 允许额外字段</label></div></div>'
    );
  }

  function inputChoiceOptions(choices, current) {
    var values = [];
    var labels = {};
    choices.forEach(function (item) {
      values.push(item.value);
      labels[item.value] = item.label;
    });
    return options(values, current, labels);
  }

  function inputTypeOptions(kind) {
    var types = schemaOf().INPUT_FIELD_TYPES.slice();
    if (kind === 'custom') types.push({ value: 'custom', label: '自定义' });
    return inputChoiceOptions(types, kind);
  }

  // flow 级输入参数（contract.input）用表单编辑常用字段类型；非对象 schema
  // 或子集外字段保留原样（自定义行/整段 JSON），不静默丢掉已有结构。
  function inputParametersField(state, flagged) {
    var contract = isObject(state.doc.doc.contract) ? state.doc.doc.contract : {};
    var raw = contract.input;
    if (raw !== undefined && raw !== null && (!isObject(raw) || (raw.type !== undefined && raw.type !== 'object'))) {
      return (
        '<label class="fv4-field fv4-field-complex' +
        (flagged ? ' fv4-flagged' : '') +
        '"><span class="fv4-field-label">输入参数 contract.input（JSON）</span>' +
        '<textarea class="fv4-json" rows="5" data-action="set-doc" data-path="[&quot;contract&quot;,&quot;input&quot;]" data-type="json">' +
        esc(jsonText(raw)) +
        '</textarea></label>'
      );
    }
    var schema = isObject(raw) ? raw : { type: 'object', properties: {} };
    var props = isObject(schema.properties) ? schema.properties : {};
    var required = Array.isArray(schema.required) ? schema.required : [];
    var spec = schemaOf();
    var rows = Object.keys(props)
      .map(function (key) {
        var prop = isObject(props[key]) ? props[key] : {};
        var kind = spec.inputFieldKind(prop);
        var extra = '';
        if (kind === 'file') {
          extra =
            '<div class="fv4-schema-line"><span class="fv4-schema-sub">文件来源</span>' +
            '<select class="fv4-schema-type" data-action="input-schema-file-source" data-key="' +
            attr(key) +
            '" data-type="string">' +
            inputChoiceOptions(spec.INPUT_FILE_SOURCES, spec.inputFieldFileSource(prop)) +
            '</select></div>';
        } else if (kind === 'select' || kind === 'multiselect') {
          extra =
            '<div class="fv4-schema-line"><span class="fv4-schema-sub">选项</span>' +
            '<input class="fv4-inline" data-action="input-schema-options" data-key="' +
            attr(key) +
            '" value="' +
            attr(spec.inputFieldOptions(prop).join(', ')) +
            '" placeholder="多个选项用逗号分隔，如 A, B" aria-label="选项" title="多个选项用逗号或换行分隔"></div>';
        } else if (kind === 'custom') {
          extra = '<p class="fv4-note">自定义 schema；用「查看代码」编辑</p>';
        }
        return (
          '<div class="fv4-schema-row" data-input-key="' +
          attr(key) +
          '">' +
          '<div class="fv4-schema-line">' +
          '<input class="fv4-inline" data-action="input-schema-key" data-old="' +
          attr(key) +
          '" value="' +
          attr(key) +
          '" placeholder="字段名" aria-label="字段名">' +
          '<select class="fv4-schema-type" data-action="input-schema-type" data-key="' +
          attr(key) +
          '" data-type="string">' +
          inputTypeOptions(kind) +
          '</select>' +
          '<button type="button" class="fv4-icon-btn danger" data-action="input-schema-remove" data-key="' +
          attr(key) +
          '" title="删除字段" aria-label="删除字段">×</button>' +
          '</div>' +
          '<div class="fv4-schema-line">' +
          '<input class="fv4-inline" data-action="input-schema-title" data-key="' +
          attr(key) +
          '" value="' +
          attr(prop.title || '') +
          '" placeholder="标题（可选）" aria-label="标题">' +
          '<label class="fv4-schema-required"><input type="checkbox" data-action="input-schema-required" data-key="' +
          attr(key) +
          '"' +
          (required.indexOf(key) >= 0 ? ' checked' : '') +
          '> 必填</label>' +
          '</div>' +
          extra +
          '</div>'
        );
      })
      .join('');
    return (
      '<div class="fv4-field fv4-field-complex' +
      (flagged ? ' fv4-flagged' : '') +
      '"><span class="fv4-field-label">输入参数</span><div class="fv4-schema-editor">' +
      (rows || '<p class="fv4-note">还没有输入参数；先在下面加一个。</p>') +
      '<div class="fv4-schema-add"><input class="fv4-inline" data-role="input-schema-key" placeholder="字段名" aria-label="新字段名">' +
      '<select class="fv4-schema-type" data-role="input-schema-new-type">' +
      inputChoiceOptions(spec.INPUT_FIELD_TYPES, 'text') +
      '</select>' +
      '<button type="button" class="fv4-icon-btn" data-action="input-schema-add" title="添加字段" aria-label="添加字段">＋</button></div>' +
      '<label class="fv4-schema-extra"><input type="checkbox" data-action="input-schema-additional"' +
      (schema.additionalProperties === true ? ' checked' : '') +
      '> 允许额外字段</label></div></div>'
    );
  }

  function nodeFields(state, node) {
    return schemaOf()
      .fieldsOf(node.kind)
      .map(function (field) {
        if (field.key === 'id') {
          // 可编辑的节点 id（#871）；名字冲突由 model.nodeIdProblem 拦（#874），
          // 被拒时整个字段标红（#875）。
          return (
            '<label class="fv4-field' +
            (state.highlightField === 'id' ? ' fv4-flagged' : '') +
            '"><span>节点 id</span><input class="fv4-inline" data-action="set-node-id" data-node="' +
            attr(node.id) +
            '" data-type="string" value="' +
            attr(node.id) +
            '"></label>'
          );
        }
        var flagged =
          state.highlightField === field.key || String(state.highlightField).indexOf(field.key + '/') === 0;
        if (node.kind === 'human' && field.key === 'form') {
          return humanFormField(state, node, flagged);
        }
        var control = controlFor(state, node, field, [field.key]);
        if (field.type === 'mapping') {
          return (
            '<div class="fv4-field fv4-field-complex' +
            (flagged ? ' fv4-flagged' : '') +
            '"><span class="fv4-field-label">' +
            esc(field.label || field.key) +
            (field.required ? ' *' : '') +
            '<button type="button" class="fv4-icon-btn fv4-label-icon" data-action="open-map-dialog" data-node="' +
            attr(node.id) +
            '" data-section="' +
            attr(field.key) +
            '" title="可视化映射" aria-label="可视化映射">⇄</button>' +
            '</span>' +
            control +
            '</div>'
          );
        }
        return (
          '<label class="fv4-field' +
          (needsOwnLine(field) ? ' fv4-field-complex' : '') +
          (flagged ? ' fv4-flagged' : '') +
          '"><span>' +
          esc(field.label || field.key) +
          (field.required ? ' *' : '') +
          '</span>' +
          control +
          '</label>'
        );
      })
      .join('');
  }

  // 可引用的路径：输入、参数、常量、节点输出、task 的 reply。
  /// 反向可达的祖先节点：只有连过线的上游才提供输出作为映射来源。
  function ancestorIds(state, nodeId) {
    var incoming = {};
    (graphOf(state).edges || []).forEach(function (edge) {
      (incoming[edge.to] = incoming[edge.to] || []).push(edge.from);
    });
    var seen = {};
    var queue = [nodeId];
    while (queue.length) {
      var id = queue.pop();
      (incoming[id] || []).forEach(function (parent) {
        if (parent === nodeId || seen[parent]) return;
        seen[parent] = true;
        queue.push(parent);
      });
    }
    return seen;
  }

  /// 当前 graph 所在的最内层 recursion；body 里的 /frame/input 由它提供。
  function enclosingRecursion(state) {
    var graph = state.doc.graph();
    var found = null;
    (state.graphPath || []).forEach(function (id) {
      var node = (graph.nodes || []).filter(function (item) {
        return item.id === id;
      })[0];
      if (!node) return;
      if (node.kind === 'recursion') found = node;
      if (isObject(node.body)) graph = node.body;
    });
    return found;
  }

  function availablePointers(state, node, section) {
    var doc = state.doc;
    var graph = graphOf(state);
    var pointers = [];
    function addPath(base, schema, depth) {
      pointers.push(base);
      if (!schema || depth >= 2) return;
      var props = schema.properties || {};
      Object.keys(props).forEach(function (key) {
        addPath(base + '/' + key, props[key], depth + 1);
      });
    }
    var ancestors = ancestorIds(state, node.id);
    var hasUpstream = Object.keys(ancestors).length > 0;
    // 已连线的节点/边只允许取上游输出；没有上游时才退回输入与全局参数。
    if (!hasUpstream) {
      addPath('/input', (doc.doc.contract && doc.doc.contract.input) || {}, 0);
      Object.keys(doc.doc.contract.params || {}).forEach(function (name) {
        addPath('/params/' + name, (doc.doc.contract.params[name] || {}).schema || {}, 0);
      });
      Object.keys(doc.doc.const || {}).forEach(function (name) {
        pointers.push('/const/' + name);
      });
    }
    function addOutputs(base, schema) {
      if (!schema || !isObject(schema.properties)) return;
      Object.keys(schema.properties).forEach(function (key) {
        pointers.push(base + '/' + key);
      });
    }
    var catalog = state.catalog || [];
    (graph.nodes || []).forEach(function (item) {
      if (item.id === node.id || !ancestors[item.id]) return;
      pointers.push('/nodes/' + item.id + '/out');
      if (item.kind === 'task' || item.kind === 'activity') {
        var row = catalog.filter(function (candidate) {
          return candidate.uses === item.uses;
        })[0];
        addOutputs('/nodes/' + item.id + '/out', row && row.outputSchema);
      } else if (isObject(item.out)) {
        Object.keys(item.out).forEach(function (key) {
          // out 是单个表达式时（{"$reduce": [...]}），键是算子而不是字段。
          if (key.charAt(0) === '$') return;
          pointers.push('/nodes/' + item.id + '/out/' + key);
        });
      }
    });
    // recursion body 的 frame 输入：初值与 next 的键都能引用。
    var recursion = enclosingRecursion(state);
    if (recursion) {
      pointers.push('/frame/input');
      var frameKeys = [];
      Object.keys(isObject(recursion.in) ? recursion.in : {}).forEach(function (key) {
        frameKeys.push(key);
      });
      Object.keys(isObject(recursion.next) ? recursion.next : {}).forEach(function (key) {
        if (frameKeys.indexOf(key) < 0) frameKeys.push(key);
      });
      frameKeys.forEach(function (key) {
        pointers.push('/frame/input/' + key);
      });
    }
    if (section === 'out' && (node.kind === 'task' || node.kind === 'activity' || node.kind === 'human')) {
      pointers.push('/reply');
      if (node.kind === 'task' || node.kind === 'activity') {
        var own = catalog.filter(function (candidate) {
          return candidate.uses === node.uses;
        })[0];
        addOutputs('/reply', own && own.outputSchema);
      } else {
        addOutputs('/reply', node.form && node.form.schema);
      }
    }
    return pointers;
  }

  // field 不再锁死成已知指针下拉：wait 等节点的输出字段运行时才知道，
  // 允许直接手填 /nodes/<id>/out/<field>。
  function fieldInput(node, section, key, current) {
    return (
      '<input class="fv4-inline" data-action="map-field" data-node="' +
      attr(node.id) +
      '" data-section="' +
      attr(section) +
      '" data-key="' +
      attr(key) +
      '" data-type="string" value="' +
      attr(current || '') +
      '" placeholder="/nodes/a/out 或 /input/x">'
    );
  }

  function mappingMode(value) {
    if (isObject(value) && value.$default) return 'default';
    var classified = mappingOf().classify(value);
    if (classified.kind === 'field') return 'field';
    if (classified.kind === 'expression' || classified.kind === 'exists') return 'expression';
    return 'constant';
  }

  /// 表达式输入旁的「插入算子」下拉；模板来自 schema.EXPRESSIONS。
  function expressionInsert() {
    return (
      '<select class="fv4-expr-insert" data-action="insert-expr" data-type="string">' +
      '<option value="">插入算子…</option>' +
      options(
        schemaOf().EXPRESSIONS.map(function (item) {
          return item.op;
        }),
        ''
      ) +
      '</select>'
    );
  }

  /// 映射行只有一个「编辑」图标：字段引用、表达式、常量都在同一个大文本框里
  /// 改全文（行内只留单行摘要），不再分「引用」和「查看」两个入口。
  function mappingEditButton(node, section, key) {
    return (
      '<button type="button" class="fv4-icon-btn" data-action="open-expr-dialog" data-node="' +
      attr(node.id) +
      '" data-section="' +
      attr(section) +
      '" data-key="' +
      attr(key) +
      '" title="编辑映射值" aria-label="编辑映射值">' +
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/></svg>' +
      '</button>'
    );
  }

  // 字段类型下拉的显示文案（#889）：类型框收窄到 74px 后英文 expression 放不下，
  // 中文三个字刚好；存盘值仍是 field/constant/expression/default。
  var MAPPING_MODE_LABELS = {
    field: '字段',
    constant: '常量',
    expression: '表达式',
    default: '默认'
  };

  function mappingRows(state, node, field, section, mapping) {
    // null/undefined 是「还没配映射」，不是非法结构；按空对象展示，避免
    // 文本框里出现字面量 null 和一句吓人的类型错误。
    if (mapping === null || mapping === undefined) mapping = {};
    if (!isObject(mapping)) {
      return (
        '<p class="fv4-note">映射不是对象；保存前校验会报错。</p>' +
        '<textarea class="fv4-json" rows="3" data-action="set-node" data-node="' +
        attr(node.id) +
        '" data-path="' +
        jsonAttr([section]) +
        '" data-type="json">' +
        esc(jsonText(mapping)) +
        '</textarea>'
      );
    }
    var mappingKeys = Object.keys(mapping);
    // out/in 整个就是一个算子对象（没有字段名）时，不能拆成字段行；显示成
    // 一行「表达式」，弹框读写整个 section。
    if (mappingKeys.length === 1 && mappingKeys[0].charAt(0) === '$') {
      return (
        '<div class="fv4-map-row fv4-map-row-whole fv4-map-target" data-map-target="1" data-node="' +
        attr(node.id) +
        '" data-section="' +
        attr(section) +
        '" data-key="">' +
        '<code class="fv4-map-key">表达式</code>' +
        '<div class="fv4-map-slot"><input class="fv4-inline" data-action="map-value" data-node="' +
        attr(node.id) +
        '" data-section="' +
        attr(section) +
        '" data-key="" data-type="json" data-mode="expression" value="' +
        attr(jsonInline(mapping)) +
        '" placeholder=\'{"$from": "/nodes/a/out"}\'></div>' +
        mappingEditButton(node, section, '') +
        '</div>'
      );
    }
    return mappingKeys
      .map(function (key) {
        var value = mapping[key];
        var mode = mappingMode(value);
        var control = '';
        if (mode === 'field') {
          control = fieldInput(node, section, key, value.$from);
        } else if (mode === 'default') {
          // `$default` 是整段映射值：行内只给一个输入框，主值和回退值都在
          // 这里编辑（完整 JSON 点行尾的编辑图标）。两个操作数各画一个框会
          // 让表单看起来有两个同名字段。
          control =
            '<input class="fv4-inline" data-action="map-value" data-node="' +
            attr(node.id) +
            '" data-section="' +
            attr(section) +
            '" data-key="' +
            attr(key) +
            '" data-type="json" data-mode="expression" value="' +
            attr(jsonInline(value)) +
            '" placeholder=\'{"$default": [{"$from": "/input/x"}, "fallback"]}\'>';
        } else if (mode === 'constant') {
          // 常量直接输入文本；看起来像 JSON 的由编辑器解析，不逼用户写引号。
          var literal = typeof value === 'string' ? value : jsonText(value);
          control =
            '<input class="fv4-inline" data-action="map-value" data-node="' +
            attr(node.id) +
            '" data-section="' +
            attr(section) +
            '" data-key="' +
            attr(key) +
            '" data-type="json" data-mode="constant" value="' +
            attr(literal) +
            '">';
        } else {
          // expression 在行内只占一行；完整内容点行尾的「查看」进弹框编辑。
          control =
            '<input class="fv4-inline" data-action="map-value" data-node="' +
            attr(node.id) +
            '" data-section="' +
            attr(section) +
            '" data-key="' +
            attr(key) +
            '" data-type="json" data-mode="expression" value="' +
            attr(jsonInline(value)) +
            '" placeholder=\'{"$from": "/input/x"} 或 {"$eq": [1, 1]}\'>';
        }
        var flagged =
          state.highlightField === section + '/' + key ||
          String(state.highlightField).indexOf(section + '/' + key + '/') === 0;
        // 所有模式共用同一个编辑图标：点开就是整段映射值的大文本框。
        var refControl = mappingEditButton(node, section, key);
        return (
          '<div class="fv4-map-row' +
          (flagged ? ' fv4-flagged' : '') +
          ' fv4-map-target" data-map-target="1" data-node="' +
          attr(node.id) +
          '" data-section="' +
          attr(section) +
          '" data-key="' +
          attr(key) +
          '">' +
          // 字段名常驻文本框（#889）：一行动作，回车或失焦提交；换名由
          // `renameMappingKey` 原位重排并搬 out 指针（#881）。
          '<input class="fv4-inline fv4-map-key-input" data-action="map-key-name" data-role="map-key-name" data-type="string" data-node="' +
          attr(node.id) +
          '" data-section="' +
          attr(section) +
          '" data-key="' +
          attr(key) +
          '" value="' +
          attr(key) +
          '" aria-label="字段名" title="改字段名后按回车或点别处提交">' +
          '<select class="fv4-map-mode" data-action="map-mode" data-node="' +
          attr(node.id) +
          '" data-section="' +
          attr(section) +
          '" data-key="' +
          attr(key) +
          '" data-type="string">' +
          options(Object.keys(MAPPING_MODE_LABELS), mode, MAPPING_MODE_LABELS) +
          '</select>' +
          '<div class="fv4-map-slot">' +
          control +
          '</div>' +
          refControl +
          '<button type="button" class="fv4-icon-btn danger" data-action="map-remove" data-node="' +
          attr(node.id) +
          '" data-section="' +
          attr(section) +
          '" data-key="' +
          attr(key) +
          '" title="删除字段" aria-label="删除字段">×</button>' +
          '</div>'
        );
      })
      .join('');
  }

  /// 可视化参数映射弹框：左上游、右下游，已有映射画线。
  function mapTargetKeys(state, node, section) {
    var keys = [];
    if (isObject(node[section])) {
      keys = Object.keys(node[section]).filter(function (key) {
        return key.charAt(0) !== '$';
      });
    }
    var row = (state.catalog || []).filter(function (item) {
      return item.uses === node.uses;
    })[0];
    var schema = row && (section === 'out' ? row.outputSchema : row.inputSchema);
    var props = schema && schema.properties;
    if (isObject(props)) {
      Object.keys(props).forEach(function (key) {
        if (keys.indexOf(key) < 0) keys.push(key);
      });
    }
    return keys;
  }

  /// expression 的完整编辑弹框：行内只显示单行摘要，这里看全文并写回。
  function exprDialogHtml(state) {
    var dialog = state.exprDialog;
    if (!dialog) return '';
    return (
      '<div class="fv4-modal" data-expr-dialog="1" role="dialog" aria-modal="true" aria-label="编辑表达式">' +
      '<div class="fv4-dialog fv4-dialog-wide"><header class="fv4-dialog-head"><h2 class="fv4-dialog-title">编辑映射值 · ' +
      esc(dialog.key || dialog.section) +
      '</h2><p class="fv4-dialog-hint">整段映射值都在这里编辑：JSON 表达式写全文；只写 <code>/nodes/a/out/x</code> 这样的路径会当成字段引用。点「保存」写回 <code>' +
      esc(dialog.key ? dialog.section + '/' + dialog.key : dialog.section) +
      '</code>。</p></header><div class="fv4-dialog-body"><div class="fv4-expr-dialog">' +
      expressionInsert() +
      '<textarea class="fv4-json" rows="10" data-role="expr-text" data-type="json">' +
      esc(dialog.text || '') +
      '</textarea>' +
      (dialog.error ? '<p class="fv4-note fv4-error-text">' + esc(dialog.error) + '</p>' : '') +
      '</div></div><footer class="fv4-dialog-foot"><button type="button" class="ghost fv4-mini" data-action="close-expr-dialog">关闭</button>' +
      '<button type="button" class="fv4-mini" data-action="save-expr-dialog">保存</button></footer></div></div>'
    );
  }

  // 参数映射弹框（#877）：左列可引用字段、右列目标字段。来源靠行图标 + title
  // 区分，不再用「上游参数 / 全局变量」表头分区；右列底部可直接新增字段。
  var MAP_SOURCE_ICONS = {
    nodes:
      '<path d="M12 2l8 5v10l-8 5-8-5V7z"/>',
    input:
      '<path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4"/><path d="M10 17l5-5-5-5"/><path d="M15 12H3"/>',
    params:
      '<path d="M4 6h8M18 6h2M4 12h2M12 12h8M4 18h10"/><circle cx="16" cy="6" r="2"/><circle cx="10" cy="12" r="2"/><circle cx="18" cy="18" r="2"/>',
    const:
      '<path d="M12 2l10 10-10 10L2 12z"/>',
    frame:
      '<path d="M3 12a9 9 0 1 0 3-6.7"/><path d="M3 4v5h5"/>',
    reply:
      '<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>',
    field:
      '<path d="M20.6 13.4l-7.2 7.2a2 2 0 0 1-2.8 0L3 13V3h10l7.6 7.6a2 2 0 0 1 0 2.8z"/><circle cx="7.5" cy="7.5" r="1.5"/>'
  };
  var MAP_SOURCE_TITLES = {
    nodes: '上游节点输出',
    input: '输入参数',
    params: '全局变量',
    const: '全局常量',
    frame: '递归帧输入',
    reply: '本次调用回复',
    field: '目标字段'
  };
  // 排序只影响观感：同类来源挨在一起，图标自己会说明是什么。
  var MAP_SOURCE_ORDER = ['nodes', 'reply', 'frame', 'input', 'params', 'const'];

  /// 这个字段是不是正在弹框里改名（#879）：属性表单的字段名是常驻文本框
  /// （#889），不再共用这份编辑状态，所以只剩弹框这一个表面。
  function keyEditing(state, node, section, key) {
    var edit = state.keyEdit;
    return !!edit && edit.node === node.id && edit.section === section && edit.from === key;
  }

  /// 弹框改名行（#890）：原地把名字换成输入框，字段图标留在原位，✓/✕ 用与
  /// 字段行 × 同尺寸的 20px 小按钮——不换行、不把行撑高。
  function mapKeyEditControls(node, section, key, value) {
    return (
      mapIcon('field') +
      '<input class="fv4-inline fv4-map-key-input" data-role="map-key-edit" data-type="string" data-node="' +
      attr(node.id) +
      '" data-section="' +
      attr(section) +
      '" data-key="' +
      attr(key) +
      '" value="' +
      attr(value === undefined ? key : value) +
      '" aria-label="字段名">' +
      '<button type="button" class="fv4-map-btn ok" data-action="map-key-commit" title="确认改名" aria-label="确认改名">✓</button>' +
      '<button type="button" class="fv4-map-btn danger" data-action="map-key-cancel" title="取消" aria-label="取消">×</button>'
    );
  }

  function mapSourceKind(pointer) {
    var text = String(pointer === undefined || pointer === null ? '' : pointer);
    if (text.indexOf('/nodes/') === 0) return 'nodes';
    if (text === '/params' || text.indexOf('/params/') === 0) return 'params';
    if (text === '/const' || text.indexOf('/const/') === 0) return 'const';
    if (text === '/frame' || text.indexOf('/frame/') === 0) return 'frame';
    if (text === '/reply' || text.indexOf('/reply/') === 0) return 'reply';
    return 'input';
  }

  function mapIcon(kind) {
    var title = MAP_SOURCE_TITLES[kind] || MAP_SOURCE_TITLES.input;
    return (
      '<span class="fv4-map-icon" data-kind="' +
      attr(kind) +
      '" title="' +
      attr(title) +
      '" aria-label="' +
      attr(title) +
      '"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
      MAP_SOURCE_ICONS[kind] +
      '</svg></span>'
    );
  }

  function mapSourceRow(state, pointer) {
    var kind = mapSourceKind(pointer);
    return (
      '<div class="fv4-map-item fv4-map-item-source' +
      (state.mapPending === pointer ? ' on' : '') +
      '" role="button" tabindex="0" draggable="true" data-action="map-source" data-pointer="' +
      attr(pointer) +
      '" data-kind="' +
      attr(kind) +
      '">' +
      mapIcon(kind) +
      '<span class="fv4-map-label" title="' +
      attr(pointer) +
      '">' +
      esc(pointer) +
      '</span>' +
      '<button type="button" class="fv4-map-plus" data-action="map-field-from" data-pointer="' +
      attr(pointer) +
      '" title="基于这个字段新增目标字段" aria-label="基于这个字段新增目标字段">＋</button>' +
      '</div>'
    );
  }

  function mapTargetRow(state, node, section, key, wire, mapped) {
    if (keyEditing(state, node, section, key)) {
      // 编辑行不是拖放/点击目标，但要保住连线（#896）：带上 data-wire/data-key，
      // drawMapWires 按「带 data-wire 的行」取目标。
      return (
        '<div class="fv4-map-item fv4-map-item-target fv4-map-key-edit" data-key="' +
        attr(key) +
        '"' +
        (wire ? ' data-wire="' + attr(wire) + '"' : '') +
        '>' +
        mapKeyEditControls(node, section, key, state.keyEdit.name) +
        '</div>'
      );
    }
    return (
      '<div class="fv4-map-item fv4-map-item-target' +
      (wire ? ' fv4-mapped' : '') +
      (mapped ? '' : ' fv4-map-no-delete') +
      '" role="button" tabindex="0" data-action="map-target" data-map-target="1" data-node="' +
      attr(node.id) +
      '" data-section="' +
      attr(section) +
      '" data-key="' +
      attr(key) +
      '"' +
      (wire ? ' data-wire="' + attr(wire) + '"' : '') +
      ' title="点击改字段名；选中左侧字段后点击接线">' +
      mapIcon('field') +
      '<span class="fv4-map-label" title="' +
      attr(key) +
      '">' +
      esc(key) +
      '</span>' +
      (wire
        ? '<span class="fv4-map-tag" title="来自 ' + attr(wire) + '">' + esc(wire) + '</span>'
        : '<span class="fv4-map-tag fv4-map-tag-empty">未接</span>') +
      // 只有文档里真有这个字段才给删除（#879）：schema 推导出来的删不掉。
      (mapped
        ? '<button type="button" class="fv4-map-btn danger" data-action="map-remove" data-node="' +
          attr(node.id) +
          '" data-section="' +
          attr(section) +
          '" data-key="' +
          attr(key) +
          '" title="删除字段" aria-label="删除字段">×</button>'
        : '') +
      '</div>'
    );
  }

  function mapDraftRow(state) {
    var draft = state.mapDraft;
    if (!draft) {
      return (
        '<button type="button" class="fv4-map-addrow" data-action="map-field-add" title="在弹框里新增一个目标字段">＋ 新增字段</button>'
      );
    }
    // 草稿行复用改名行的网格与 20px 按钮（#893）：来源写进输入框的 title，
    // 不再独占第二行。
    var source = draft.pointer ? '引用 ' + draft.pointer : '默认引用 /input';
    return (
      '<div class="fv4-map-item fv4-map-item-target fv4-map-key-edit">' +
      mapIcon('field') +
      '<input class="fv4-inline fv4-map-key-input" data-role="map-draft" data-type="string" placeholder="新字段名" aria-label="新字段名" title="' +
      attr(source) +
      '" value="' +
      attr(draft.name || '') +
      '">' +
      '<button type="button" class="fv4-map-btn ok" data-action="map-field-commit" title="确认新增" aria-label="确认新增">✓</button>' +
      '<button type="button" class="fv4-map-btn danger" data-action="map-field-cancel" title="取消" aria-label="取消">×</button>' +
      '</div>'
    );
  }

  function mapDialogHtml(state) {
    var dialog = state.mapDialog;
    if (!dialog) return '';
    var node = state.doc.node(dialog.node);
    if (!node) return '';
    var pointers = availablePointers(state, node, dialog.section);
    var sources = pointers.slice().sort(function (left, right) {
      var delta =
        MAP_SOURCE_ORDER.indexOf(mapSourceKind(left)) - MAP_SOURCE_ORDER.indexOf(mapSourceKind(right));
      if (delta !== 0) return delta;
      return left < right ? -1 : left > right ? 1 : 0;
    });
    var keys = mapTargetKeys(state, node, dialog.section);
    var mapping = isObject(node[dialog.section]) ? node[dialog.section] : {};
    return (
      '<div class="fv4-modal" data-map-dialog="1" role="dialog" aria-modal="true" aria-label="参数映射">' +
      '<div class="fv4-dialog fv4-dialog-wide fv4-map-dialog"><header class="fv4-dialog-head"><h2 class="fv4-dialog-title">参数映射 · ' +
      esc(node.id) +
      ' · ' +
      esc(dialog.section) +
      '</h2><p class="fv4-dialog-hint">左列是可引用字段（图标区分来源），右列是目标字段：点左右两侧接线，或把左边拖到右边；连线中间的 × 断开。' +
      (dialog.key ? ' 点左边直接引用到 <code>' + esc(dialog.key) + '</code>。' : '') +
      (state.mapPending ? ' 已选：<code>' + esc(state.mapPending) + '</code>' : '') +
      '</p></header><div class="fv4-dialog-body"><div class="fv4-map-columns" data-role="map-columns">' +
      '<div class="fv4-map-side" data-side="left">' +
      (sources.length
        ? sources
            .map(function (pointer) {
              return mapSourceRow(state, pointer);
            })
            .join('')
        : '<p class="fv4-note">（没有可引用字段）</p>') +
      '</div><div class="fv4-map-side" data-side="right">' +
      keys
        .map(function (key) {
          var value = mapping[key];
          var wire = value && typeof value.$from === 'string' ? value.$from : '';
          return mapTargetRow(state, node, dialog.section, key, wire, mapping[key] !== undefined);
        })
        .join('') +
      mapDraftRow(state) +
      '</div><svg class="fv4-map-wires" data-role="wires" aria-hidden="true"></svg>' +
      '<div class="fv4-map-cuts" data-role="cuts"></div>' +
      '</div></div><footer class="fv4-dialog-foot"><button type="button" class="ghost fv4-mini" data-action="close-map-dialog">关闭</button></footer></div></div>'
    );
  }

  function mappingEditor(state, node, field, path) {
    var section = path[0];
    var mapping = fieldValue(state, node, path);
    return (
      '<div class="fv4-map">' +
      mappingRows(state, node, field, section, mapping) +
      '<div class="fv4-map-add">' +
      '<input class="fv4-inline" data-role="map-key" data-node="' +
      attr(node.id) +
      '" data-section="' +
      attr(section) +
      '" placeholder="字段名">' +
      '<button type="button" class="fv4-icon-btn" data-action="map-add" data-node="' +
      attr(node.id) +
      '" data-section="' +
      attr(section) +
      '" title="添加字段" aria-label="添加字段">＋</button>' +
      '</div></div>'
    );
  }

  function edgeInspector(state, edge, index) {
    var target = nodeById(graphOf(state), edge.to);
    return (
      '<div class="fv4-pane-body">' +
      paneHead(state, '边 ' + esc(edge.from) + ' → ' + esc(edge.to)) +
      selectionTools(state, 'edge') +
      '<label class="fv4-field"><span>条件 on</span><select data-action="set-edge" data-edge="' +
      index +
      '" data-key="on" data-type="string">' +
      options(['success', 'failure', 'skipped', 'settled'], edge.on || 'success') +
      '</select></label>' +
      '<label class="fv4-field"><span>端口 port</span><input class="fv4-inline" data-action="set-edge" data-edge="' +
      index +
      '" data-key="port" data-type="string" value="' +
      attr(edge.port || '') +
      '"></label>' +
      // when 只要 textarea（#867）：上面那个「（不设置）/引用」下拉框已去掉。
      '<div class="fv4-field fv4-field-complex"><span>when 表达式</span>' +
      '<textarea class="fv4-json" rows="3" data-action="edge-when" data-edge="' +
      index +
      '" data-type="json" placeholder=\'{&quot;$from&quot;: &quot;/nodes/a/out&quot;} 或 {&quot;$eq&quot;: [...]}\'>' +
      esc(edge.when === undefined || edge.when === null ? '' : jsonText(edge.when)) +
      '</textarea>' +
      expressionInsert() +
      '</div>' +
      '<p class="fv4-note">汇合 join 属于目标节点：' +
      (target
        ? '<button type="button" class="ghost fv4-mini" data-action="node" data-node="' + attr(target.id) + '">选中 ' + esc(target.id) + '</button>'
        : '目标节点不存在') +
      '</p></div>'
    );
  }

  function selectionTools(state, kind) {
    if (kind === 'edge') {
      return (
        '<div class="fv4-tools"><button type="button" class="ghost fv4-mini danger" data-action="delete-selection">删除连线</button></div>'
      );
    }
    var node = state.doc.node(state.selection.id);
    if (!node) return '';
    var html =
      '<div class="fv4-tools"><button type="button" class="ghost fv4-mini" data-action="duplicate-node">复制节点</button>' +
      '<button type="button" class="ghost fv4-mini danger" data-action="delete-selection">删除节点</button>';
    if (isNestedKind(node.kind)) {
      html +=
        '<button type="button" class="ghost fv4-mini" data-action="enter-body" data-node="' +
        attr(node.id) +
        '">展开分组</button>';
    }
    if (node.kind === 'subflow' && node.flow) {
      html +=
        '<button type="button" class="ghost fv4-mini" data-action="enter-subflow" data-node="' +
        attr(node.id) +
        '" data-flow="' +
        attr(node.flow) +
        '">展开子流</button>';
    }
    return html + '</div>';
  }

  /// 文档级 interface：入口 capability 与 triggers。
  function interfaceEditor(state) {
    var doc = state.doc.doc;
    var surface = isObject(doc.interface) ? doc.interface : {};
    var capability = isObject(surface.capability) ? surface.capability : {};
    var triggers = surface.triggers === undefined ? [] : surface.triggers;
    var ids = [];
    (graphOf(state).nodes || []).forEach(function (node) {
      ids.push(node.id);
    });
    function pick(path, current) {
      var value = current ? String(current) : '';
      var items = ids.slice();
      if (value && items.indexOf(value) < 0) items.push(value);
      return (
        '<select data-action="set-doc" data-path="' +
        jsonAttr(path) +
        '" data-type="string"><option value="">（不设置）</option>' +
        items
          .map(function (id) {
            return (
              '<option value="' + attr(id) + '"' + (id === value ? ' selected' : '') + '>' + esc(id) + '</option>'
            );
          })
          .join('') +
        '</select>'
      );
    }
    return (
      '<div class="fv4-doc-section"><h4 class="fv4-subtitle">接口</h4>' +
      '<label class="fv4-field"><span>入口能力</span><input class="fv4-inline" data-action="set-doc" data-path="' +
      jsonAttr(['interface', 'capability', 'name']) +
      '" data-type="string" placeholder="run" value="' +
      attr(capability.name || '') +
      '"></label>' +
      '<label class="fv4-field"><span>入口节点</span>' +
      pick(['interface', 'capability', 'entry'], capability.entry) +
      '</label>' +
      '<label class="fv4-field"><span>输出节点</span>' +
      pick(['interface', 'capability', 'output'], capability.output) +
      '</label>' +
      '<div class="fv4-field fv4-field-complex"><span>触发器</span>' +
      (triggers.length
        ? triggers
            .map(function (trigger, index) {
              // runtime 只认 interval / schedule；cron 是 schedule 的表达式字段。
              var kind = trigger.kind || 'interval';
              var kindValues = ['interval', 'schedule'];
              if (kindValues.indexOf(kind) < 0) kindValues.push(kind);
              var fieldKind = kind === 'interval' ? 'interval' : 'schedule';
              function field(key, type, placeholder, value) {
                return (
                  '<input class="fv4-inline" data-action="set-doc" data-path="' +
                  jsonAttr(['interface', 'triggers', String(index), key]) +
                  '" data-type="' +
                  type +
                  '" placeholder="' +
                  attr(placeholder) +
                  '" value="' +
                  attr(value === undefined || value === null ? '' : value) +
                  '">'
                );
              }
              var kindSelect =
                '<select data-action="set-doc" data-path="' +
                jsonAttr(['interface', 'triggers', String(index), 'kind']) +
                '" data-type="string">' +
                kindValues
                  .map(function (value) {
                    var label =
                      value === 'interval' || value === 'schedule' ? value : value + '（不支持）';
                    return '<option value="' + value + '"' + (value === kind ? ' selected' : '') + '>' + label + '</option>';
                  })
                  .join('') +
                '</select>';
              return (
                '<div class="fv4-trigger-card"><div class="fv4-trigger-row">' +
                field('id', 'string', 'id', trigger.id) +
                kindSelect +
                '<button type="button" class="fv4-icon-btn danger" data-action="remove-trigger" data-index="' +
                index +
                '" title="删除触发器" aria-label="删除触发器">×</button></div>' +
                '<div class="fv4-trigger-row fv4-trigger-extra">' +
                (fieldKind === 'interval'
                  ? field('every_secs', 'integer', '间隔秒数 1–604800', trigger.every_secs || 3600)
                  : field('cron', 'string', 'cron 表达式（秒 分 时 日 月 周）', trigger.cron) +
                    field('tz', 'string', '时区（可空）', trigger.tz)) +
                '</div></div>'
              );
            })
            .join('')
        : '<p class="fv4-note">还没有触发器。</p>') +
      '<button type="button" class="ghost fv4-mini" data-action="add-trigger">添加触发器</button></div></div>'
    );
  }

  /// 全局变量：const 常量与 contract.params 部署参数。
  function globalsEditor(state) {
    var doc = state.doc.doc;
    var consts = doc.const === undefined ? {} : doc.const;
    var params = doc.contract && doc.contract.params !== undefined ? doc.contract.params : {};
    var limits = doc.contract && doc.contract.limits ? doc.contract.limits : {};
    return (
      '<h4 class="fv4-subtitle">全局变量</h4>' +
      '<label class="fv4-field fv4-field-complex"><span>常量 const（JSON 对象）</span><textarea class="fv4-json" rows="4" data-action="set-doc" data-path="' +
      jsonAttr(['const']) +
      '" data-type="json" placeholder=\'{"apiBase": "https://example.test"}\'>' +
      esc(jsonText(consts)) +
      '</textarea></label>' +
      '<label class="fv4-field fv4-field-complex"><span>部署参数 contract.params（JSON 对象）</span><textarea class="fv4-json" rows="4" data-action="set-doc" data-path="' +
      jsonAttr(['contract', 'params']) +
      '" data-type="json" placeholder=\'{"region": {"schema": {"type": "string"}}}\'>' +
      esc(jsonText(params)) +
      '</textarea></label>' +
      '<h4 class="fv4-subtitle">运行上限</h4>' +
      '<label class="fv4-field"><span>最大节点数 max_nodes</span><input class="fv4-inline" type="number" min="1" data-action="set-doc" data-path="' +
      jsonAttr(['contract', 'limits', 'max_nodes']) +
      '" data-type="integer" title="不得超过部署档上限" value="' +
      (limits.max_nodes === undefined ? '' : attr(limits.max_nodes)) +
      '"></label>' +
      '<label class="fv4-field"><span>最大深度 max_depth</span><input class="fv4-inline" type="number" min="1" data-action="set-doc" data-path="' +
      jsonAttr(['contract', 'limits', 'max_depth']) +
      '" data-type="integer" title="不得超过部署档上限" value="' +
      (limits.max_depth === undefined ? '' : attr(limits.max_depth)) +
      '"></label>'
    );
  }

  /// 契约：效果/幂等/运行要求等固定枚举。
  function contractEditor(state) {
    var doc = state.doc.doc;
    var contract = isObject(doc.contract) ? doc.contract : {};
    var requirements = isObject(contract.requirements) ? contract.requirements : {};
    function select(path, values, current) {
      return (
        '<select data-action="set-doc" data-path="' +
        jsonAttr(path) +
        '" data-type="string">' +
        values
          .map(function (value) {
            return (
              '<option value="' + attr(value) + '"' + (value === current ? ' selected' : '') + '>' + esc(value) + '</option>'
            );
          })
          .join('') +
        '</select>'
      );
    }
    return (
      '<h4 class="fv4-subtitle">契约</h4>' +
      '<label class="fv4-field"><span>效果 effect</span>' +
      select(['contract', 'effect'], ['read', 'write'], contract.effect || 'read') +
      '</label>' +
      '<label class="fv4-field"><span>幂等 idempotent</span><input type="checkbox" data-action="set-doc" data-path="' +
      jsonAttr(['contract', 'idempotent']) +
      '" data-type="boolean"' +
      (contract.idempotent ? ' checked' : '') +
      '></label>' +
      '<h4 class="fv4-subtitle">运行要求</h4>' +
      '<label class="fv4-field"><span>UI</span>' +
      select(['contract', 'requirements', 'ui'], ['optional', 'required'], requirements.ui || 'optional') +
      '</label>' +
      '<label class="fv4-field"><span>事件入口</span>' +
      select(['contract', 'requirements', 'event_ingress'], ['optional', 'required'], requirements.event_ingress || 'optional') +
      '</label>' +
      '<label class="fv4-field"><span>网络</span>' +
      select(['contract', 'requirements', 'network'], ['none', 'outbound', 'inbound'], requirements.network || 'none') +
      '</label>' +
      '<label class="fv4-field"><span>内存</span>' +
      select(['contract', 'requirements', 'memory'], ['small', 'normal'], requirements.memory || 'normal') +
      '</label>' +
      '<label class="fv4-field"><span>存储</span>' +
      select(['contract', 'requirements', 'storage'], ['local', 'shared'], requirements.storage || 'local') +
      '</label>'
    );
  }

  function codeToggle(state) {
    var label = state.codeMode ? '返回表单' : '查看代码';
    return (
      '<button type="button" class="fv4-icon-btn" onclick="FlowV4EditorToggleCode()" title="' +
      label +
      '" aria-label="' +
      label +
      '">' +
      (state.codeMode ? '▤' : '{}') +
      '</button>'
    );
  }

  function codeEditor(state) {
    return (
      '<textarea class="fv4-json fv4-code-editor" data-action="code-input" spellcheck="false" aria-label="代码模式">' +
      esc(state.codeJSON()) +
      '</textarea>'
    );
  }

  function paneHead(state, title) {
    return '<div class="fv4-pane-head"><h3 class="fv4-title">' + title + '</h3>' + codeToggle(state) + '</div>';
  }

  function docIssueBanner(state) {
    var found = null;
    (state.issues || []).some(function (issue) {
      var path = String(issue.path || '');
      if (path.indexOf('/nodes/') < 0 && !/^\/graph\/edges/.test(path)) {
        found = issue;
        return true;
      }
      return false;
    });
    if (!found) return '';
    return (
      '<p class="fv4-issue-banner"><code>' +
      esc(found.code) +
      '</code><span>' +
      esc(found.detail || '') +
      '</span></p>'
    );
  }

  function inspector(state) {
    var selection = state.selection;
    if (!selection) {
      var banner = docIssueBanner(state);
      return (
        '<div class="fv4-pane-body' + (banner ? ' fv4-doc-flagged' : '') + '">' +
        paneHead(state, '文档') +
        banner +
        (state.codeMode
          ? codeEditor(state)
          : '<label class="fv4-field"><span>流 id</span><input class="fv4-inline" data-action="set-doc" data-path="[&quot;id&quot;]" data-type="string" value="' +
            attr(state.doc.doc.id) +
            '"></label>' +
            '<label class="fv4-field"><span>版本</span><input class="fv4-inline" data-action="set-doc" data-path="[&quot;version&quot;]" data-type="string" value="' +
            attr(state.doc.doc.version) +
            '"></label>' +
            '<label class="fv4-field fv4-field-complex"><span>描述 desc</span><textarea class="fv4-json" rows="2" data-action="set-doc" data-path="' +
            jsonAttr(['meta', 'desc']) +
            '" data-type="string">' +
            esc(state.doc.doc.meta && state.doc.doc.meta.desc ? state.doc.doc.meta.desc : '') +
            '</textarea></label>' +
            inputParametersField(state, false) +
            contractEditor(state) +
            interfaceEditor(state) +
            globalsEditor(state) +
            '<p class="fv4-note">选中节点编辑属性；选中边编辑 on/port/when。' +
            '入口 capability 与 layout 由画布/保存维护。</p>') +
        '</div>'
      );
    }
    if (selection.kind === 'edge') {
      var graph = graphOf(state);
      var edge = (graph.edges || [])[selection.index];
      if (!edge) return '<div class="fv4-pane-body"><p class="fv4-note">边已不存在。</p></div>';
      if (state.codeMode) {
        return (
          '<div class="fv4-pane-body">' +
          paneHead(state, '边 ' + esc(edge.from) + ' → ' + esc(edge.to)) +
          codeEditor(state) +
          '</div>'
        );
      }
      return edgeInspector(state, edge, selection.index);
    }
    var node = state.doc.node(selection.id);
    if (!node) return '<div class="fv4-pane-body"><p class="fv4-note">节点已不存在。</p></div>';
    return (
      '<div class="fv4-pane-body">' +
      paneHead(
        state,
        esc(node.id) + ' <span class="fv4-tag">' + esc(kindLabel(node.kind)) + '</span>'
      ) +
      (state.codeMode
        ? codeEditor(state)
        : selectionTools(state, 'node') + nodeFields(state, node)) +
      '</div>'
    );
  }

  function issues(state) {
    // 来源提示：后端请求失败时说明问题面板来自本地规则，不伪装成后端结论。
    var source =
      state.validationSource === 'offline'
        ? '<p class="fv4-note">离线：本地规则（后端校验不可达）</p>'
        : '';
    if (!state.issues || !state.issues.length) {
      return source + '<p class="fv4-note fv4-ok">校验通过</p>';
    }
    return (
      source +
      '<ol class="fv4-issues">' +
      state.issues
        .map(function (issue, index) {
          return (
            '<li><button type="button" data-action="issue" data-index="' +
            index +
            '"><code>' +
            esc(issue.code) +
            '</code><span>' +
            esc(issue.path || '文档级') +
            '</span><small>' +
            esc(issue.detail) +
            '</small></button></li>'
          );
        })
        .join('') +
      '</ol>'
    );
  }

  function head(state) {
    var doc = state.doc.doc;
    var parts = ['<span class="fv4-doc-id">文档 ' + esc(doc.id || '未命名') + '</span>'];
    if (doc.version) {
      parts.push('<span class="fv4-doc-version">v' + esc(doc.version) + '</span>');
    }
    parts.push(
      '<span class="fv4-dirty">' +
        (state.docDirty && state.docDirty() ? '未保存' : '已保存') +
        '</span>'
    );
    if (state.message) parts.push('<span class="fv4-message">' + esc(state.message) + '</span>');
    return parts.join('<span class="fv4-sep">·</span>');
  }

  function render(state) {
    return {
      head: head(state),
      catalog: catalogPane(state),
      mapDialog: mapDialogHtml(state),
      exprDialog: exprDialogHtml(state),
      canvas: canvas(state),
      inspector: inspector(state),
      issues: issues(state)
    };
  }

  global.FlowV4View = {
    render: render,
    // 单面板快照：画布拖动/平移/缩放只需要这些，避免整页视图字符串都重建。
    canvas: canvas,
    catalog: catalogPane,
    inspector: inspector,
    // 就地更新用的同一份标记语义，避免 editor.js 重写一遍坐标/选中判断。
    viewportTransform: viewportTransform,
    connectAttrs: connectAttrs,
    nodeSelected: nodeSelected,
    // 正交路由：guardrail 直接断言折线形状与避让结果，不用去解析整页 HTML。
    edgeRoute: edgeRoute,
    orthogonalPath: orthogonalPath,
    blockedSegmentCount: blockedSegmentCount,
    // 容器几何：guardrail 要断言「连线接在框边上」而不是隐藏的卡片上。
    canvasBoxes: canvasBoxes,
    nodeBoxes: nodeBoxes,
    containerFrames: containerFrames
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
