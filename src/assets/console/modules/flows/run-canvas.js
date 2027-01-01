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
    activity: '持久活动',
    value: '值',
    human: '人工',
    wait: '等待',
    region: '区域',
    recursion: '递归',
    subflow: '子流',
    opaque: '不透明'
  };

  // 与编辑器同一套类型图标（editor-v4/view.js 的 NODE_ICONS）：形状表达类型，
  // 颜色只由状态决定。运行图不共享编辑器状态，所以路径抄一份。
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

  function truncate(text, limit) {
    var value = String(text === undefined || text === null ? '' : text);
    return value.length > limit ? value.slice(0, limit - 1) + '…' : value;
  }

  function formatDuration(ms) {
    if (ms === null || ms === undefined || isNaN(ms) || ms < 0) return '';
    return ms < 1000 ? Math.round(ms) + 'ms' : (ms / 1000).toFixed(1) + 's';
  }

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
  /// 会不会产出帧段（`id#帧号`）：recursion，以及 map/loop 模式的 region。
  function producesFrames(node) {
    if (!node) return false;
    if (node.kind === 'recursion') return true;
    return node.kind === 'region' && (node.mode === 'map' || node.mode === 'loop');
  }

  /// 路径上会产出帧段的祖先：recursion，以及 map/loop 模式的 region。面包屑的
  /// 迭代选择器、抽屉的「第几次」、子 run id 的兜底都用它。
  function frameOwners(definition, path) {
    return walkPath(definition, path).filter(function (entry) {
      return producesFrames(entry.node);
    });
  }

  /// 当前视图里**看得见**的产帧容器：下钻路径上的祖先，加上内联展开在画布上的
  /// 那些。`path` 是容器所在的那一层 —— 帧号按那一层数。
  function visibleFrameOwners(definition, path) {
    var folded = foldedIds(definition);
    var owners = [];
    var seen = {};
    (function walk(nodes, prefix) {
      (nodes || []).forEach(function (node) {
        if (!node) return;
        if (producesFrames(node) && !seen[node.id]) {
          seen[node.id] = true;
          owners.push({ node: node, path: prefix });
        }
        var inner = inlineBody(node, folded);
        if (inner) walk(inner.nodes, prefix.concat([node.id]));
      });
    })((bodyAt(definition, path).nodes || []), (path || []).slice());
    return owners;
  }

  /// 拆一条 run key：`loop#7/step` → `{ frames: [{owner:'loop', frame:7}], id:'step' }`。
  function splitKey(key) {
    var parts = String(key == null ? '' : key).split('/');
    var id = parts.pop();
    var frames = [];
    for (var index = 0; index < parts.length; index += 1) {
      var match = /^(.+)#(\d+)$/.exec(parts[index]);
      if (!match) return null;
      frames.push({ owner: logicalId(match[1]), frame: Number(match[2]) });
    }
    return { frames: frames, id: id };
  }

  /// 帧段是否属于当前路径：每个所有者都得是路径上的祖先、顺序一致；选了具体
  /// 帧的祖先要求相等，`all`/未选接受任何帧。
  ///
  /// 不能用「尾部对齐」：region 只有 map/loop 模式产帧，`loop`（递归）里套一个
  /// parallel region 时 key 是 `loop#7/x`，最后一段祖先却是那个 region。
  function framesMatch(frames, ancestors, iteration) {
    var previous = -1;
    for (var index = 0; index < frames.length; index += 1) {
      var at = -1;
      for (var ancestor = previous + 1; ancestor < ancestors.length; ancestor += 1) {
        var node = ancestors[ancestor].node;
        if (node && logicalId(node.id) === frames[index].owner) {
          at = ancestor;
          break;
        }
      }
      if (at < 0) return false;
      previous = at;
      var chosen = iteration && iteration[ancestors[at].node.id];
      if (chosen === undefined || chosen === null || chosen === '' || chosen === 'all') continue;
      if (frames[index].frame !== Number(chosen)) return false;
    }
    return true;
  }

  /// 本层 `id` 在当前路径 / 帧选择下的实例（可能多条：祖先选了「全部」时）。
  function instances(run, definition, path, iteration, id) {
    var nodes = (run && run.nodes) || {};
    var ancestors = walkPath(definition, path);
    var out = [];
    Object.keys(nodes).forEach(function (key) {
      var split = splitKey(key);
      if (!split || split.id !== id) return;
      if (!framesMatch(split.frames, ancestors, iteration)) return;
      out.push({ key: key, node: nodes[key] });
    });
    return out;
  }

  /// 某个递归节点在本层已经跑过的帧号（升序）。
  ///
  /// 只数这一层的帧：取 key 里第一个属于它的帧段，外层帧段必须先符合当前选择
  /// （它自己的帧号不受选择约束，否则选择器只会剩一个选项）。
  function iterations(run, definition, path, iteration, recId) {
    var nodes = (run && run.nodes) || {};
    var ancestors = walkPath(definition, path);
    var owner = logicalId(recId);
    var seen = {};
    var out = [];
    Object.keys(nodes).forEach(function (key) {
      var split = splitKey(key);
      if (!split) return;
      var at = -1;
      for (var index = 0; index < split.frames.length; index += 1) {
        if (split.frames[index].owner === owner) {
          at = index;
          break;
        }
      }
      if (at < 0) return;
      if (!framesMatch(split.frames.slice(0, at), ancestors, iteration)) return;
      var frame = split.frames[at].frame;
      if (seen[frame]) return;
      seen[frame] = true;
      out.push(frame);
    });
    return out.sort(function (left, right) { return left - right; });
  }

  /// 体内节点在运行视图里的具体 key（子 run id 用）。
  ///
  /// 先在 run 里找符合当前选择的真实实例，多条时取帧号之和最大的那次（合并
  /// 视图下「最新一次」最贴近操作者看到的状态）；还没跑过就按祖先的最新帧
  /// 拼一个。
  function eventKeyAt(run, definition, path, iteration, id) {
    var matches = instances(run, definition, path, iteration, id);
    if (matches.length) {
      var best = matches[0];
      for (var index = 1; index < matches.length; index += 1) {
        if (framesRank(matches[index].key) >= framesRank(best.key)) best = matches[index];
      }
      return best.key;
    }
    var ancestors = frameOwners(definition, path);
    if (!ancestors.length) return id;
    var parts = ancestors.map(function (entry) {
      var chosen = iteration && iteration[entry.node.id];
      if (chosen === undefined || chosen === null || chosen === '' || chosen === 'all') {
        var frames = iterations(run, definition, path.slice(0, entry.depth), iteration, entry.node.id);
        chosen = frames.length ? frames[frames.length - 1] : 1;
      }
      return logicalId(entry.node.id) + '#' + chosen;
    });
    return parts.join('/') + '/' + id;
  }

  /// 一条 key 的帧号之和，用于比较两实例谁更新。
  function framesRank(key) {
    var split = splitKey(key);
    if (!split) return 0;
    var sum = 0;
    split.frames.forEach(function (frame) { sum += frame.frame; });
    return sum;
  }

  /// 递归 / 循环节点的次数文案（徽标）。
  ///
  /// 只有「没有 `until`、纯靠 `max` 截断」时上限才是真分母；`until` 驱动的
  /// 循环在结束前不知道总数，把 `max` 当分母就成了「100 / 200 但已经结束」。
  /// 所以：有 `until` 只写次数，只有 `max` 才写 `N / max`。
  function iterationText(run, definition, path, iteration, node) {
    if (!node || node.kind !== 'recursion') return '';
    var frames = iterations(run, definition, path, iteration, node.id);
    var recurse = node.mode === 'recurse' || (!node.mode && node.combine !== undefined && node.combine !== null);
    if (recurse) {
      if (!frames.length) return '';
      return '深度 ' + (frames[frames.length - 1] + 1);
    }
    if (!frames.length) return '';
    var capped = node.until === undefined || node.until === null;
    if (capped && typeof node.max === 'number') return frames.length + ' / ' + node.max;
    return '已跑 ' + frames.length + ' 次';
  }

  /// 抽屉里的完整说法：次数、上限、结束条件（#904）。
  function iterationSummary(run, definition, path, iteration, node) {
    if (!node || node.kind !== 'recursion') return '';
    var frames = iterations(run, definition, path, iteration, node.id);
    if (!frames.length) return '';
    var recurse = node.mode === 'recurse' || (!node.mode && node.combine !== undefined && node.combine !== null);
    var parts = [];
    if (recurse) {
      parts.push('深度 ' + (frames[frames.length - 1] + 1));
      if (typeof node.max_depth === 'number') parts.push('上限 ' + node.max_depth + ' 层');
    } else {
      parts.push('已跑 ' + frames.length + ' 次');
      if (typeof node.max === 'number') parts.push('上限 ' + node.max + ' 次');
      if (node.until !== undefined && node.until !== null) parts.push('满足 until 即停');
    }
    return parts.join(' · ');
  }

  /// 当前路径 / 帧选择下的状态：匹配到的实例按优先级合并，没有实例即未执行。
  function stateAt(run, definition, path, iteration, id) {
    var list = instances(run, definition, path, iteration, id);
    var merged = 'idle';
    list.forEach(function (item) {
      merged = mergeState(merged, item.node.state || 'idle');
    });
    return merged;
  }

  /// 当前路径 / 帧选择下的节点视图（抽屉要的是整个 NodeView，不只是状态）。
  ///
  /// 祖先选了「全部」时可能匹配多个实例，取状态优先级最高、attempt 更大的
  /// 那一次——和画布合并出来的结论一致。
  function nodeAt(run, definition, path, iteration, id) {
    var list = instances(run, definition, path, iteration, id);
    var best = null;
    var bestRank = -1;
    var bestAttempt = -1;
    list.forEach(function (item) {
      var rank = STATE_RANK[item.node.state] || 0;
      var attempt = item.node.attempts || 0;
      if (rank > bestRank || (rank === bestRank && attempt >= bestAttempt)) {
        best = item.node;
        bestRank = rank;
        bestAttempt = attempt;
      }
    });
    return best;
  }

  /// 单个 NodeView 的耗时；还没结束的算到 `now`。
  function nodeDurationMs(node, now) {
    if (!node || !node.started_at) return null;
    var start = new Date(node.started_at).getTime();
    var end = node.finished_at ? new Date(node.finished_at).getTime() : now;
    if (isNaN(start) || isNaN(end) || end < start) return null;
    return end - start;
  }

  /// 当前路径 / 帧选择下这个逻辑节点的各次执行起止；只留时间戳，供 DOM 上的
  /// 每秒耗时刷新复用，不把整份 NodeView 写进属性。
  function durationEntriesAt(run, definition, path, iteration, id) {
    return instances(run, definition, path, iteration, id).map(function (item) {
      return {
        started_at: item.node.started_at || null,
        finished_at: item.node.finished_at || null
      };
    });
  }

  function entriesDurationText(entries, now) {
    var total = 0;
    var seen = false;
    (entries || []).forEach(function (entry) {
      var ms = nodeDurationMs(entry, now);
      if (ms !== null) {
        total += ms;
        seen = true;
      }
    });
    return seen ? formatDuration(total) : '';
  }

  /// 当前路径 / 帧选择下这个逻辑节点的总耗时：循环/区域展开时把各次相加。
  function durationAt(run, definition, path, iteration, id, now) {
    return entriesDurationText(durationEntriesAt(run, definition, path, iteration, id), now);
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

  // ---- 内联展开：与编辑器同一套规则 --------------------------------------
  // 查看图要按**最后保存的状态**显示：`layout.folded` 里的容器收成一张卡片
  // （双击照旧下钻），没在里面的按框展开、子节点直接画在画布上。subflow 的
  // body 在别的定义里，永远只看它自己的卡片。
  function foldedIds(definition) {
    var folded = definition && definition.layout && definition.layout.folded;
    return Array.isArray(folded) ? folded : [];
  }

  /// 这个容器的 body 要内联画出来吗？折叠的、没体的、不是 region/recursion 的
  /// 都不内联。
  function inlineBody(node, folded) {
    if (!node || (node.kind !== 'region' && node.kind !== 'recursion')) return null;
    if (!node.body || !Array.isArray(node.body.nodes) || !node.body.nodes.length) return null;
    if (folded.indexOf(node.id) >= 0) return null;
    return {
      nodes: node.body.nodes,
      edges: Array.isArray(node.body.edges) ? node.body.edges : []
    };
  }

  /// 当前视图要画的每一层：`[{ nodes, edges, path }]`，父层在前。
  /// `path` 是这一层在定义树里的位置（也是取运行数据要用的路径）。
  function layersOf(definition, path, folded) {
    var layers = [];
    (function walk(body, prefix) {
      layers.push({ nodes: body.nodes || [], edges: body.edges || [], path: prefix });
      (body.nodes || []).forEach(function (node) {
        var inner = inlineBody(node, folded);
        if (inner) walk(inner, prefix.concat([node.id]));
      });
    })(bodyAt(definition, path), (path || []).slice());
    return layers;
  }

  function positionOf(definition, node, index, origin) {
    var positions = (definition && definition.layout && definition.layout.positions) || {};
    var position = positions[node.id];
    if (position && typeof position.x === 'number' && typeof position.y === 'number') {
      return { x: position.x, y: position.y };
    }
    var base = origin || { x: 40, y: 40 };
    return {
      x: base.x + (index % 4) * COL_GAP,
      y: base.y + Math.floor(index / 4) * ROW_GAP
    };
  }

  /// 体内节点没有保存坐标时的起点：从容器那张卡片往右下排，别压回根图网格。
  function originOf(boxes, path) {
    var parent = path && path.length ? boxes[path[path.length - 1]] : null;
    if (!parent) return { x: 40, y: 40 };
    return { x: parent.x + 16, y: parent.y + 42 };
  }

  function nodeBoxes(definition, layers) {
    var boxes = {};
    (layers || []).forEach(function (layer) {
      var origin = originOf(boxes, layer.path);
      (layer.nodes || []).forEach(function (node, index) {
        var position = positionOf(definition, node, index, origin);
        boxes[node.id] = {
          node: node,
          x: position.x,
          y: position.y,
          w: NODE_W,
          h: NODE_H
        };
      });
    });
    return boxes;
  }

  var CORNER_RADIUS = 8;
  var PORT_STUB = 26;

  /// 正交折线：与编辑器同一套画法（圆角 8，出/入端口先横着引出 26）。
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
        'L' + entering.x + ',' + entering.y +
        'Q' + current.x + ',' + current.y + ' ' + leaving.x + ',' + leaving.y;
    }
    var last = points[points.length - 1];
    return d + 'L' + last.x + ',' + last.y;
  }

  function pointTowards(from, to, distance) {
    var dx = to.x - from.x;
    var dy = to.y - from.y;
    return {
      x: from.x + (dx === 0 ? 0 : dx > 0 ? distance : -distance),
      y: from.y + (dy === 0 ? 0 : dy > 0 ? distance : -distance)
    };
  }

  /// 与编辑器一致的走线：前向边横-竖-横，回边绕到两框下方，自环走方括号。
  function edgePath(from, to) {
    var sx = from.x + from.w;
    var sy = from.y + from.h / 2;
    if (from === to) {
      var top = from.y - 46;
      return orthogonalPath([
        { x: sx, y: sy },
        { x: sx + PORT_STUB, y: sy },
        { x: sx + PORT_STUB, y: top },
        { x: from.x - PORT_STUB, y: top },
        { x: from.x - PORT_STUB, y: sy },
        { x: from.x, y: sy }
      ]);
    }
    var tx = to.x;
    var ty = to.y + to.h / 2;
    if (tx > sx) {
      if (ty === sy) return 'M' + sx + ',' + sy + 'L' + tx + ',' + ty;
      var midX = (sx + tx) / 2;
      return orthogonalPath([
        { x: sx, y: sy },
        { x: midX, y: sy },
        { x: midX, y: ty },
        { x: tx, y: ty }
      ]);
    }
    var bottom = Math.max(from.y + from.h, to.y + to.h) + 46;
    return orthogonalPath([
      { x: sx, y: sy },
      { x: sx + PORT_STUB, y: sy },
      { x: sx + PORT_STUB, y: bottom },
      { x: tx - PORT_STUB, y: bottom },
      { x: tx - PORT_STUB, y: ty },
      { x: tx, y: ty }
    ]);
  }

  function edgeMidpoint(from, to) {
    if (from === to) return { x: from.x + from.w / 2, y: from.y - 44 };
    var sx = from.x + from.w;
    var tx = to.x;
    if (tx > sx) {
      return {
        x: (sx + tx) / 2,
        y: (from.y + from.h / 2 + to.y + to.h / 2) / 2
      };
    }
    return {
      x: (sx + tx) / 2,
      y: Math.max(from.y + from.h, to.y + to.h) + 46
    };
  }

  function kindLabel(kind) {
    var schema = global.FlowV4Schema;
    if (schema && schema.KIND_LABELS && schema.KIND_LABELS[kind]) return schema.KIND_LABELS[kind];
    return KIND_LABELS[kind] || kind || '节点';
  }

  function subtitleOf(node) {
    if (!node) return '';
    if (node.kind === 'task' || node.kind === 'activity') return node.uses || '(未选能力)';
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

  /// 从截断的预览文本里抠一个标量字段：预览被保留策略截断后不是合法 JSON，
  /// 但 `"key": true` 这类片段通常还在。只认最后一层字段名，取不到就算了。
  function loosePreviewValue(preview, rest) {
    var parts = String(rest == null ? '' : rest).split('/').filter(function (part) { return part !== ''; });
    var key = parts[parts.length - 1];
    if (!key) return undefined;
    var quoted = '"' + key.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '"';
    var pattern = new RegExp(quoted + '\\s*:\\s*("(?:[^"\\\\]|\\\\.)*"|true|false|null|-?\\d+(?:\\.\\d+)?)');
    var content = String(preview == null ? '' : preview);
    var match = pattern.exec(content);
    if (match) {
      try {
        return JSON.parse(match[1]);
      } catch (_) {
        return undefined;
      }
    }
    // 字符串值本身把预览撑破了：把引号之后的内容原样给出（明显是截断的）。
    var head = new RegExp(quoted + '\\s*:\\s*"').exec(content);
    if (!head) return undefined;
    var tail = content.slice(head.index + head[0].length);
    return tail.length > 400 ? tail.slice(0, 400) + '…' : tail;
  }

  /// 收集一个值映射里所有 `$from` 指针（去重、保序）。
  function collectPointers(mapping, out) {
    var list = out || [];
    if (mapping === null || mapping === undefined) return list;
    if (Array.isArray(mapping)) {
      mapping.forEach(function (item) { collectPointers(item, list); });
      return list;
    }
    if (typeof mapping !== 'object') return list;
    if (typeof mapping.$from === 'string') {
      if (list.indexOf(mapping.$from) < 0) list.push(mapping.$from);
      return list;
    }
    Object.keys(mapping).forEach(function (key) { collectPointers(mapping[key], list); });
    return list;
  }

  /// 沿 `/a/b/0/c` 取一个 JSON 里的值；取不到返回 `undefined`。
  function valueAtPath(value, rest) {
    if (!rest) return value;
    var current = value;
    var parts = String(rest).split('/');
    for (var index = 0; index < parts.length; index += 1) {
      var key = parts[index];
      if (key === '') continue;
      if (current === null || current === undefined || typeof current !== 'object') return undefined;
      if (Array.isArray(current)) {
        var at = Number(key);
        if (!Number.isInteger(at) || at < 0 || at >= current.length) return undefined;
        current = current[at];
        continue;
      }
      if (!Object.prototype.hasOwnProperty.call(current, key)) return undefined;
      current = current[key];
    }
    return current;
  }

  /// 一个 `$from` 指针指向的东西：能解析就带值，不能就带原因。
  ///
  /// `value` / `wait` / `human` / `region` 没有 `in`，面板要回答的其实是
  /// 「它读到了什么」：`/nodes/<id>/out/...` 用同一帧的节点输出解析，
  /// `/input`、`/params` 取 run 起点，`/frame/*`、`/item`、`/index` 这些本轮
  /// 循环上下文 run 视图里没有，只能说明未记录（#903）。
  function pointerSource(run, definition, path, iteration, pointer, nodeView) {
    var text = String(pointer == null ? '' : pointer);
    var source = { pointer: text };
    var parts = text.split('/').filter(function (part) { return part !== ''; });
    var root = parts[0] || '';
    if (root === 'nodes') {
      var nodeId = parts[1] || '';
      var rest = parts.slice(3).join('/');
      var view = nodeAt(run, definition, path, iteration, nodeId);
      source.label = nodeId + '.out' + (rest ? '.' + rest.replace(/\//g, '.') : '');
      if (!view) {
        source.note = '上游节点 ' + nodeId + ' 在本帧没有执行记录';
        return source;
      }
      if (view.output === undefined) {
        if (view.blob) {
          source.note = '上游输出在 blob 里，按需展开';
          return source;
        }
        if (view.preview) {
          // 预览是完整输出的前缀：能解析就按路径取值，否则把开头原样给出来。
          var parsed;
          try {
            parsed = JSON.parse(view.preview);
          } catch (_) {
            parsed = undefined;
          }
          var sliced = parsed === undefined ? undefined : valueAtPath(parsed, rest);
          var loose = false;
          if (sliced === undefined) {
            sliced = loosePreviewValue(view.preview, rest);
            loose = true;
          }
          if (sliced === undefined) {
            source.note = '上游输出已按保留策略删除，保留的预览里取不到这个字段';
            return source;
          }
          source.value = sliced;
          source.note = loose
            ? '上游输出已按保留策略删除，值取自保留的预览（可能被截断）'
            : '上游输出已按保留策略删除，值取自保留的预览';
          return source;
        }
        source.note = '上游节点 ' + nodeId + ' 没有输出记录';
        return source;
      }
      var value = valueAtPath(view.output, rest);
      if (value === undefined) {
        source.note = '上游输出里没有这个路径';
        return source;
      }
      source.value = value;
      return source;
    }
    if (root === 'input') {
      source.label = 'run input' + (parts.length > 1 ? '.' + parts.slice(1).join('.') : '');
      var fromInput = valueAtPath(run && run.input, parts.slice(1).join('/'));
      if (fromInput === undefined) source.note = 'run 起点没有这个字段';
      else source.value = fromInput;
      return source;
    }
    if (root === 'params') {
      source.label = 'contract.params' + (parts.length > 1 ? '.' + parts.slice(1).join('.') : '');
      var params = valueAtPath(run && run.params, parts.slice(1).join('/'));
      if (params === undefined) source.note = '这条 run 没有这个参数';
      else source.value = params;
      return source;
    }
    if (root === 'frame' || root === 'item' || root === 'index' || root === 'state' ||
        root === 'result' || root === 'child') {
      // journal 在派发时记下了 `frame` / `item` / `index`（#913）：优先用真实值；
      // 大上下文转 blob 时只剩预览，旧 run 则确实没有记录。
      var context = nodeView && nodeView.frame !== undefined ? nodeView.frame : null;
      if (context && typeof context === 'object' && Object.prototype.hasOwnProperty.call(context, root)) {
        var base = context[root];
        var restPath = parts.slice(1).join('/');
        var resolved = valueAtPath(base, restPath);
        source.label = text;
        if (resolved === undefined) {
          source.note = '记录的上下文里没有这个路径';
          return source;
        }
        source.value = resolved;
        return source;
      }
      if (nodeView && nodeView.frame_preview) {
        source.label = text;
        source.note = '上下文在 blob 里，这里只留预览';
        source.value = nodeView.frame_preview;
        return source;
      }
      source.label = text;
      source.note = '这条 run 没有记录本轮的 frame / item / index（旧 journal）';
      return source;
    }
    if (root === 'acc') {
      source.label = '/acc';
      source.note = 'reduce 的累加器：求值过程的内部变量，没有记录';
      return source;
    }
    source.label = text;
    source.note = '这个作用域没有记录在 run 视图里';
    return source;
  }

  /// 定义里按逻辑 id 找节点及它所在的那张图（根或某个容器 body）。
  /// flow/2.0 的节点 id 在整份文档里唯一，第一处就是它。
  function locateNode(definition, id) {
    function walk(body) {
      var nodes = body && Array.isArray(body.nodes) ? body.nodes : [];
      var index;
      for (index = 0; index < nodes.length; index += 1) {
        if (nodes[index] && nodes[index].id === id) {
          return { node: nodes[index], body: body };
        }
      }
      for (index = 0; index < nodes.length; index += 1) {
        var inner = nodes[index] ? bodyOf(nodes[index]) : null;
        if (!inner || !inner.nodes.length) continue;
        var found = walk(inner);
        if (found) return found;
      }
      return null;
    }
    return walk({ nodes: graphOf(definition).nodes || [], edges: graphOf(definition).edges || [] });
  }

  /// 一个（可能带帧前缀的）节点在当前 run 里的直接上游：按定义入边取源节点，
  /// 并给出它们在本帧的 run key 与 NodeView。人工 / wait 节点没有 `in` 映射，
  /// 控制台用它在暂停面板与输入页展示上游结果，不改变求值或 journal。
  function upstreamResults(run, definition, eventId) {
    if (!run || !definition || !eventId) return [];
    var split = splitKey(eventId);
    if (!split) return [];
    var located = locateNode(definition, split.id);
    if (!located) return [];
    var prefix = split.frames.map(function (frame) {
      return frame.owner + '#' + frame.frame;
    });
    var nodes = run.nodes && typeof run.nodes === 'object' ? run.nodes : {};
    var seen = {};
    var results = [];
    var edges = Array.isArray(located.body.edges) ? located.body.edges : [];
    edges.forEach(function (edge) {
      if (!edge || edge.to !== split.id || !edge.from) return;
      if (Object.prototype.hasOwnProperty.call(seen, edge.from)) return;
      seen[edge.from] = true;
      var key = prefix.concat([edge.from]).join('/');
      results.push({ id: edge.from, key: key, node: nodes[key] || null });
    });
    return results;
  }

  /// 一个没有 `in` 的节点读到的上游值：`{ sources, pointers }`。
  function inputSources(run, definition, path, iteration, node, nodeView) {
    if (!node) return { sources: [], pointers: [] };
    var mapping = node.out !== undefined ? node.out : (node.for !== undefined ? node.for : node.value);
    var pointers = collectPointers(mapping, []);
    var sources = pointers.map(function (pointer) {
      return pointerSource(run, definition, path, iteration, pointer, nodeView);
    });
    return { sources: sources, pointers: pointers };
  }

  /// 这个节点点进去能不能继续走：region/recursion 有体内节点，subflow 有子 run。
  function drillable(node) {
    if (!node) return false;
    if (node.kind === 'subflow') return true;
    return !!(node.body && Array.isArray(node.body.nodes) && node.body.nodes.length);
  }

  function nodeSvg(box, state, selected, badge, duration, durationEntries) {
    var node = box.node;
    var classes = ['frg-node', 'is-' + state];
    if (selected) classes.push('is-selected');
    if (drillable(node)) classes.push('is-drillable');
    var badgeX = NODE_W - 12;
    var badgeY = -8;
    var mark = drillable(node) ? ' ›' : '';
    var subtitle = truncate(subtitleOf(node), 24) + mark;
    var hint = drillable(node)
      ? (node.kind === 'subflow' ? ' · 双击打开子 run' : ' · 双击进入内部')
      : '';
    return (
      '<g class="' + classes.join(' ') + '" data-frg-node="' + attr(node.id) + '"' +
      (drillable(node) ? ' data-frg-drill="' + (node.kind === 'subflow' ? 'child' : 'body') + '"' : '') +
      ' role="button" tabindex="0" aria-label="' +
      attr(node.id + ' · ' + kindLabel(node.kind) + ' · ' + (STATE_TEXT[state] || state)) +
      '" transform="translate(' + box.x + ',' + box.y + ')">' +
      '<title>' + esc(node.id + ' · ' + kindLabel(node.kind) + ' · ' + (STATE_TEXT[state] || state) + hint) + '</title>' +
      '<rect class="frg-box" width="' + NODE_W + '" height="' + NODE_H + '" rx="12"></rect>' +
      // 选中/聚焦用一圈细浅蓝（#906）：不再依赖浏览器默认的黑色 focus 框。
      (selected
        ? '<rect class="frg-select-ring" x="-4" y="-4" width="' + (NODE_W + 8) + '" height="' + (NODE_H + 8) + '" rx="16"></rect>'
        : '') +
      // 与编辑器同一张卡片：左上类型图标、id 在图标右侧、第二行是副标题。
      '<g class="frg-node-icon" transform="translate(12,12) scale(0.6667)" aria-hidden="true">' +
      '<path d="' + iconPath(node.kind) + '"></path></g>' +
      (badge
        ? '<text class="frg-count" x="' + (NODE_W - 26) + '" y="-3" text-anchor="end">' + esc(badge) + '</text>'
        : '') +
      '<text class="frg-id" x="36" y="23">' + esc(truncate(node.id, 20)) + '</text>' +
      '<text class="frg-sub" x="12" y="47">' + esc(subtitle) + '</text>' +
      (duration
        ? '<text class="frg-duration" data-duration="' + attr(JSON.stringify(durationEntries || [])) +
          '" x="' + (NODE_W - 12) + '" y="60" text-anchor="end">' + esc(duration) + '</text>'
        : '') +
      '<g class="frg-badge" transform="translate(' + badgeX + ',' + badgeY + ')">' +
      '<circle r="8"></circle>' +
      '<text y="3.4">' + esc(STATE_ICON[state] || '') + '</text>' +
      '</g>' +
      '</g>'
    );
  }

  /// `bodyOnly`：展开容器体内的连线，画得淡一档，和当前层的边区分开。
  function edgeSvg(boxes, edge, state, bodyOnly) {
    var from = boxes[edge.from];
    var to = boxes[edge.to];
    if (!from || !to) return '';
    var label = edge.on && edge.on !== 'success' ? 'on: ' + edge.on : '';
    if (edge.when !== undefined && edge.when !== null) label = label ? label + ' · when' : 'when';
    var mid = edgeMidpoint(from, to);
    return (
      '<g class="frg-edge is-' + state + (bodyOnly ? ' is-body' : '') + '">' +
      '<path class="frg-edge-line" d="' + edgePath(from, to) + '"></path>' +
      (label
        ? '<text class="frg-edge-label" x="' + mid.x + '" y="' + (mid.y - 6) + '">' + esc(label) + '</text>'
        : '') +
      '</g>'
    );
  }

  /// 展开容器的框：包住它所有看得见的后代（含更深层展开的）。和编辑器同一套
  /// 几何 —— 左右各留 16、标题条 42、下边留 16。算完把框的矩形盖到容器盒子上，
  /// 这样连线接的是框边，不是被框包住的卡片。
  function containerFrames(definition, path, folded, boxes) {
    var frames = [];
    (function walk(nodes, prefix) {
      (nodes || []).forEach(function (node) {
        var inner = inlineBody(node, folded);
        if (!inner) return;
        var descendants = [];
        (function collect(body) {
          (body.nodes || []).forEach(function (child) {
            if (boxes[child.id]) descendants.push(boxes[child.id]);
            var deeper = inlineBody(child, folded);
            if (deeper) collect(deeper);
          });
        })(inner);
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
          path: prefix,
          x: minX - 16,
          y: minY - 42,
          w: maxX - minX + 32,
          h: maxY - minY + 58,
          count: descendants.length
        });
        walk(inner.nodes, prefix.concat([node.id]));
      });
    })((bodyAt(definition, path).nodes || []), (path || []).slice());
    frames.forEach(function (frame) {
      var box = boxes[frame.node.id];
      if (!box) return;
      box.x = frame.x;
      box.y = frame.y;
      box.w = frame.w;
      box.h = frame.h;
      box.frame = frame;
    });
    return frames;
  }

  function frameMeta(node, frame, badge) {
    var mode = node.mode || (node.kind === 'recursion' ? 'iterate' : 'sequence');
    var parts = [mode + ' · ' + frame.count];
    if (badge) parts.push(badge);
    return parts.join(' · ');
  }

  function frameSvg(frame, state, selected, badge, duration) {
    var node = frame.node;
    var classes = ['frg-frame', 'is-' + state];
    if (selected) classes.push('is-selected');
    return (
      '<g class="' + classes.join(' ') + '" data-frg-node="' + attr(node.id) + '"' +
      ' data-frg-drill="body" role="button" tabindex="0" aria-label="' +
      attr(node.id + ' · ' + (STATE_TEXT[state] || state) + ' · 已展开') + '">' +
      '<title>' + esc(node.id + ' · ' + (STATE_TEXT[state] || state) + ' · 展开的' + kindLabel(node.kind)) + '</title>' +
      '<rect class="frg-frame-box" x="' + frame.x + '" y="' + frame.y +
      '" width="' + frame.w + '" height="' + frame.h + '" rx="14"></rect>' +
      '<rect class="frg-frame-head" x="' + frame.x + '" y="' + frame.y +
      '" width="' + frame.w + '" height="30" rx="14"></rect>' +
      (selected
        ? '<rect class="frg-select-ring" x="' + (frame.x - 4) + '" y="' + (frame.y - 4) +
          '" width="' + (frame.w + 8) + '" height="' + (frame.h + 8) + '" rx="18"></rect>'
        : '') +
      '<text class="frg-frame-state" x="' + (frame.x + 12) + '" y="' + (frame.y + 20) + '">' +
      esc(STATE_ICON[state] || '') + '</text>' +
      '<text class="frg-frame-kind" x="' + (frame.x + 30) + '" y="' + (frame.y + 20) + '">' +
      esc(kindLabel(node.kind)) + '</text>' +
      '<text class="frg-frame-id" x="' + (frame.x + 70) + '" y="' + (frame.y + 20) + '">' +
      esc(node.id) + '</text>' +
      '<text class="frg-frame-meta" x="' + (frame.x + frame.w - 14) + '" y="' + (frame.y + 20) +
      '" text-anchor="end">' + esc(frameMeta(node, frame, badge)) + '</text>' +
      (duration
        ? '<text class="frg-frame-duration" x="' + (frame.x + frame.w - 14) +
          '" y="' + (frame.y + frame.h - 10) + '" text-anchor="end">' + esc(duration) + '</text>'
        : '') +
      '</g>'
    );
  }

  /// 小地图：节点画成小矩形、当前视口画成高亮框。返回 viewBox 与两组矩形，
  /// flows.js 只负责拼成 `<svg>`、把点击换算成视口中心。
  /// 视口在世界坐标里的矩形：小地图的高亮框就是它。
  function viewportRect(viewport, size) {
    var zoom = viewport && viewport.zoom > 0 ? viewport.zoom : 1;
    var width = Number(size && size.width) > 0 ? Number(size.width) : 900;
    var height = Number(size && size.height) > 0 ? Number(size.height) : 600;
    return {
      x: -(viewport ? viewport.x : 0) / zoom,
      y: -(viewport ? viewport.y : 0) / zoom,
      w: width / zoom,
      h: height / zoom
    };
  }

  function minimap(boxes, viewport, size) {
    var ids = Object.keys(boxes || {});
    if (!ids.length) return null;
    var rect = viewportRect(viewport, size);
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
    var left = Math.min(minX, rect.x);
    var top = Math.min(minY, rect.y);
    var right = Math.max(maxX, rect.x + rect.w);
    var bottom = Math.max(maxY, rect.y + rect.h);
    var pad = 40;
    return {
      view: { x: left - pad, y: top - pad, w: right - left + pad * 2, h: bottom - top + pad * 2 },
      rect: rect,
      nodes: ids.map(function (id) {
        var box = boxes[id];
        return { x: box.x, y: box.y, w: box.w, h: box.h };
      })
    };
  }

  /// 生成整张画布的 SVG 内容：先框、再连线、最后节点（节点在上层）。
  ///
  /// 展开容器的 body 内联画进来，所以一块画布上可能同时有好几层的节点。每个
  /// 节点属于哪一层由 `paths` 交出去 —— 抽屉要按它自己那层的路径取运行数据，
  /// 不然递归里的子节点在别的帧上会读成「未执行」。
  function render(definition, run, selection, view) {
    var path = (view && view.path) || [];
    var iteration = (view && view.iteration) || {};
    var folded = foldedIds(definition);
    var layers = layersOf(definition, path, folded);
    var boxes = nodeBoxes(definition, layers);
    var paths = {};
    layers.forEach(function (layer) {
      (layer.nodes || []).forEach(function (node) {
        paths[node.id] = layer.path;
      });
    });
    var frames = containerFrames(definition, path, folded, boxes);
    var now = Date.now();
    var framed = {};
    frames.forEach(function (frame) {
      framed[frame.node.id] = true;
    });
    var frameHtml = frames
      .map(function (frame) {
        var state = stateAt(run, definition, frame.path, iteration, frame.node.id);
        var badge = iterationText(run, definition, frame.path, iteration, frame.node);
        var duration = durationAt(run, definition, frame.path, iteration, frame.node.id, now);
        return frameSvg(frame, state, selection === frame.node.id, badge, duration);
      })
      .join('');
    var edges = layers
      .map(function (layer) {
        var bodyOnly = layer.path.length > path.length;
        return (layer.edges || [])
          .map(function (edge) {
            return edgeSvg(boxes, edge, edgeState(run, definition, layer.path, iteration, edge), bodyOnly);
          })
          .join('');
      })
      .join('');
    var nodes = layers
      .map(function (layer) {
        return (layer.nodes || [])
          .map(function (node) {
            var box = boxes[node.id];
            if (!box || framed[node.id]) return '';
            var state = stateAt(run, definition, layer.path, iteration, node.id);
            var badge = iterationText(run, definition, layer.path, iteration, node);
            var durationEntries = durationEntriesAt(run, definition, layer.path, iteration, node.id);
            var duration = entriesDurationText(durationEntries, now);
            return nodeSvg(box, state, selection === node.id, badge, duration, durationEntries);
          })
          .join('');
      })
      .join('');
    var root = bodyAt(definition, path);
    return {
      html: frameHtml + edges + nodes,
      boxes: boxes,
      frames: frames,
      paths: paths,
      empty: !(root.nodes || []).length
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
    minimap: minimap,
    kindLabel: kindLabel,
    // #902：下钻用到的纯函数，交给 flows.js 与 guardrail 共用。
    bodyAt: bodyAt,
    walkPath: walkPath,
    frameOwners: frameOwners,
    visibleFrameOwners: visibleFrameOwners,
    viewportRect: viewportRect,
    stateAt: stateAt,
    nodeAt: nodeAt,
    durationAt: durationAt,
    iterations: iterations,
    iterationText: iterationText,
    iterationSummary: iterationSummary,
    drillable: drillable,
    childRunId: childRunId,
    eventKeyAt: eventKeyAt,
    inputSources: inputSources,
    upstreamResults: upstreamResults,
    collectPointers: collectPointers
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
