// flow/2.0 编辑器模型（P2-A）：只维护一套 `graph.nodes/edges`，不碰 DOM，
// 也不认识 v1 的步骤文档。
//
// 文档对象就是磁盘上的 IR：`toJSON()` 返回可保存的整份文档；`contentJSON()`
// 去掉 layout / meta / extensions 与节点 desc，用它可以验证“移动节点不改变内容哈希”。
// 编辑器状态（dirty / revision）只活在实例上，不写进文档。
(function (global) {
  'use strict';

  function schema() {
    return global.FlowV4Schema;
  }

  var isObject = global.FlowV4Util.isObject;
  var clone = global.FlowV4Util.clone;
  var eachNode = global.FlowV4Util.eachNode;

  /// 表达式指针 `/nodes/<id>[/...]` 的 id 替换（#872）：原地改字符串。
  /// 遍历本身在 `FlowV4Util.eachString` 里，指针校查用同一份（#875）。
  function rewriteIdRefs(value, from, to) {
    global.FlowV4Util.eachString(value, function (text) {
      return rewritePointerString(text, from, to);
    });
  }

  function rewritePointerString(value, from, to) {
    if (value === '/nodes/' + from) return '/nodes/' + to;
    if (value.indexOf('/nodes/' + from + '/') === 0) {
      return '/nodes/' + to + value.slice('/nodes/'.length + from.length);
    }
    return value;
  }

  /// 把 `container` 里以 `oldPrefix` 开头的表达式指针整段换成 `newPrefix`
  /// （#887）：graph 与 interface 两段共用同一份遍历与替换规则。
  function rewritePointerPrefix(container, oldPrefix, newPrefix) {
    global.FlowV4Util.eachString(container, function (text) {
      if (text === oldPrefix) return newPrefix;
      if (text.indexOf(oldPrefix + '/') === 0) return newPrefix + text.slice(oldPrefix.length);
      return text;
    });
  }

  function assertObject(value, what) {
    if (!isObject(value)) throw new Error(what + ' 必须是对象');
  }

  /// 统一成后端 layout schema：`{schema:1, positions:{id:{x,y}}}`；旧编辑器的
  /// `layout.nodes` 在加载/保存前就地转换，未知字段丢弃。
  function normalizeLayout(doc) {
    if (!isObject(doc.layout)) return;
    var layout = doc.layout;
    if (isObject(layout.nodes)) {
      var positions = isObject(layout.positions) ? layout.positions : {};
      Object.keys(layout.nodes).forEach(function (id) {
        if (!isObject(positions[id])) positions[id] = layout.nodes[id];
      });
      layout.positions = positions;
      delete layout.nodes;
    }
    layout.schema = 1;
    if (!isObject(layout.positions)) layout.positions = {};
    // `folded` 是编辑器自己的折叠态（region/recursion 框被折起时记它的 id）。
    // layout 不进内容哈希，放这里不改变 flow 语义；顺手去重、只留字符串。
    if (layout.folded !== undefined) {
      var folded = [];
      (Array.isArray(layout.folded) ? layout.folded : []).forEach(function (id) {
        if (typeof id === 'string' && id && folded.indexOf(id) < 0) folded.push(id);
      });
      if (folded.length) layout.folded = folded;
      else delete layout.folded;
    }
    Object.keys(layout).forEach(function (key) {
      if (key !== 'schema' && key !== 'positions' && key !== 'end' && key !== 'folded') {
        delete layout[key];
      }
    });
  }

  // 边上的可选字段在 JSON 里常写成 `null`（导入的定义尤其常见）。后端 IR 是
  // `Option<Value>` / `Option<String>`，`null` 等于「未设置」；编辑器跟着归一，
  // 否则 when 文本域会显示字面量 `null`、本地校验还会报错（#876）。
  var EDGE_OPTIONAL_NULLABLE = ['when', 'port'];

  function normalizeEdges(graph) {
    if (!isObject(graph)) return;
    (Array.isArray(graph.edges) ? graph.edges : []).forEach(function (edge) {
      if (!isObject(edge)) return;
      EDGE_OPTIONAL_NULLABLE.forEach(function (key) {
        if (edge[key] === null) delete edge[key];
      });
    });
    (Array.isArray(graph.nodes) ? graph.nodes : []).forEach(function (node) {
      if (isObject(node) && isObject(node.body)) normalizeEdges(node.body);
    });
  }

  function FlowV4Doc(input, options) {
    options = options || {};
    var doc;
    if (input === undefined || input === null) {
      doc = schema().emptyDoc(options.id || '');
    } else if (typeof input === 'string') {
      doc = JSON.parse(input);
    } else {
      doc = clone(input);
    }
    assertObject(doc, 'flow/2.0 文档');
    if (doc.ir !== 'flow/2.0') {
      throw new Error('编辑器只支持 flow/2.0，收到 ' + JSON.stringify(doc.ir));
    }
    assertObject(doc.graph, 'graph');
    doc.graph.nodes = doc.graph.nodes || [];
    doc.graph.edges = doc.graph.edges || [];
    normalizeEdges(doc.graph);
    normalizeLayout(doc);
    this.doc = doc;
    this.revision = options.revision || null;
    // revision 只对「打开/保存时的那个 id」有效。用户把文档 id 改掉之后，
    // 旧令牌不能当 If-Match 发出去，否则服务端会拿新 id 的版本号去比。
    this.revisionId = options.revisionId
      || (this.revision ? String((this.doc && this.doc.id) || '') : null);
    // 文档是从哪个 id 打开的：保存时它和当前 id 不一致就说明用户在改名。
    // 新建的草稿没有来源 id（null），第一次保存就是新建。
    this.loadedId = options.loadedId !== undefined
      ? options.loadedId
      : (this.revision ? String((this.doc && this.doc.id) || '') : null);
    this.dirty = false;
  }

  FlowV4Doc.fromJSON = function (text, options) {
    return new FlowV4Doc(text, options);
  };

  FlowV4Doc.prototype.graph = function () {
    return this.doc.graph;
  };

  FlowV4Doc.prototype.nodes = function () {
    return this.doc.graph.nodes;
  };

  FlowV4Doc.prototype.edges = function () {
    return this.doc.graph.edges;
  };

  FlowV4Doc.prototype.node = function (id) {
    var found = null;
    eachNode(this.doc.graph, function (node) {
      if (!found && node.id === id) found = node;
    });
    return found;
  };

  FlowV4Doc.prototype.nodeIds = function () {
    var ids = [];
    eachNode(this.doc.graph, function (node) {
      ids.push(node.id);
    });
    return ids;
  };

  // ---- 内容视图 ----------------------------------------------------------

  // content hash 只看这些：layout / meta / extensions / 节点 desc 不进哈希（compile.rs）。
  FlowV4Doc.prototype.contentJSON = function () {
    var copy = clone(this.doc);
    delete copy.layout;
    delete copy.meta;
    delete copy.extensions;
    eachNode(copy.graph, function (node) {
      delete node.desc;
    });
    return copy;
  };

  FlowV4Doc.prototype.contentText = function () {
    return JSON.stringify(this.contentJSON());
  };

  // ---- 编辑操作 ----------------------------------------------------------

  FlowV4Doc.prototype.uniqueId = function (base) {
    var used = {};
    this.nodeIds().forEach(function (id) {
      used[id] = true;
    });
    var stem = String(base || 'node').trim() || 'node';
    if (!used[stem]) return stem;
    var index = 2;
    while (used[stem + '-' + index]) index += 1;
    return stem + '-' + index;
  };

  FlowV4Doc.prototype.addNodeAt = function (path, kind, fields) {
    var graph = this.graphAt(path);
    if (!graph) throw new Error('graph 路径不存在');
    graph.nodes = graph.nodes || [];
    var patch = fields ? clone(fields) : {};
    var explicit = patch.id === undefined ? '' : String(patch.id).trim();
    if (explicit && this.node(explicit)) {
      throw new Error('节点 id ' + explicit + ' 已存在');
    }
    var id = explicit || this.uniqueId(kind);
    var node = schema().defaultFor(kind, id);
    Object.keys(patch).forEach(function (key) {
      if (key !== 'id' && patch[key] !== undefined) node[key] = patch[key];
    });
    graph.nodes.push(node);
    this.dirty = true;
    return node;
  };

  FlowV4Doc.prototype.addNode = function (kind, fields) {
    return this.addNodeAt([], kind, fields);
  };

  FlowV4Doc.prototype.removeNode = function (id) {
    var graph = this.graphOf(id);
    if (!graph) return false;
    graph.nodes = graph.nodes.filter(function (node) {
      return node.id !== id;
    });
    graph.edges = (graph.edges || []).filter(function (edge) {
      return edge.from !== id && edge.to !== id;
    });
    if (this.doc.layout && this.doc.layout.positions) delete this.doc.layout.positions[id];
    this.dirty = true;
    return true;
  };

  // 节点所在的 graph；顶层与 region/recursion body 都算。
  // 按 body 路径取 graph：path 是进入过的 region/recursion 节点 id 列表。
  FlowV4Doc.prototype.graphAt = function (path) {
    var graph = this.doc.graph;
    (path || []).forEach(function (id) {
      if (!graph || !Array.isArray(graph.nodes)) {
        graph = null;
        return;
      }
      var node = graph.nodes.filter(function (item) {
        return item.id === id;
      })[0];
      graph = node && isObject(node.body) ? node.body : null;
    });
    return graph;
  };

  FlowV4Doc.prototype.addEdgeAt = function (path, edge) {
    var graph = this.graphAt(path);
    if (!graph) throw new Error('graph 路径不存在');
    graph.edges = graph.edges || [];
    var value = clone(edge || {});
    graph.edges.push(value);
    this.dirty = true;
    return value;
  };

  FlowV4Doc.prototype.removeEdgeAt = function (path, index) {
    var graph = this.graphAt(path);
    if (!graph || !Array.isArray(graph.edges) || index < 0 || index >= graph.edges.length) {
      return false;
    }
    graph.edges.splice(index, 1);
    this.dirty = true;
    return true;
  };

  FlowV4Doc.prototype.graphOf = function (id) {
    var found = null;
    (function find(graph) {
      if (found || !isObject(graph) || !Array.isArray(graph.nodes)) return;
      graph.nodes.forEach(function (node) {
        if (found) return;
        if (node.id === id) found = graph;
        else if (isObject(node.body)) find(node.body);
      });
    })(this.doc.graph);
    return found;
  };

  FlowV4Doc.prototype.setNodeField = function (id, key, value) {
    var node = this.node(id);
    if (!node) throw new Error('节点 ' + id + ' 不存在');
    if (value === undefined) delete node[key];
    else node[key] = clone(value);
    this.dirty = true;
    return node;
  };

  FlowV4Doc.prototype.setNodePath = function (id, path, value) {
    var node = this.node(id);
    if (!node) throw new Error('节点 ' + id + ' 不存在');
    var target = node;
    for (var index = 0; index < path.length - 1; index += 1) {
      var key = path[index];
      if (!isObject(target[key])) target[key] = {};
      target = target[key];
    }
    var last = path[path.length - 1];
    if (value === undefined) delete target[last];
    else target[last] = clone(value);
    this.dirty = true;
    return node;
  };

  FlowV4Doc.prototype.addEdge = function (edge) {
    var value = clone(edge || {});
    value.from = String(value.from || '');
    value.to = String(value.to || '');
    return this.addEdgeAt([], value);
  };

  FlowV4Doc.prototype.removeEdge = function (from, to, on) {
    var edges = this.doc.graph.edges;
    for (var index = 0; index < edges.length; index += 1) {
      var edge = edges[index];
      if (edge.from !== from || edge.to !== to) continue;
      if (on !== undefined && (edge.on || 'success') !== on) continue;
      return this.removeEdgeAt([], index);
    }
    return false;
  };

  FlowV4Doc.prototype.setDocField = function (key, value) {
    if (value === undefined) delete this.doc[key];
    else this.doc[key] = clone(value);
    this.dirty = true;
  };

  FlowV4Doc.prototype.setDocPath = function (path, value) {
    var target = this.doc;
    for (var index = 0; index < path.length - 1; index += 1) {
      var key = path[index];
      var nextKey = path[index + 1];
      if (/^\d+$/.test(nextKey)) {
        if (!Array.isArray(target[key])) target[key] = [];
      } else if (!isObject(target[key]) || Array.isArray(target[key])) {
        target[key] = {};
      }
      target = target[key];
    }
    var last = path[path.length - 1];
    if (value === undefined) delete target[last];
    else target[last] = clone(value);
    this.dirty = true;
  };

  /// 按 path 取/建数组；不存在就创建空数组。
  FlowV4Doc.prototype.ensureArrayAt = function (path) {
    var target = this.doc;
    for (var index = 0; index < path.length - 1; index += 1) {
      var key = path[index];
      if (!isObject(target[key])) target[key] = {};
      target = target[key];
    }
    var last = path[path.length - 1];
    if (!Array.isArray(target[last])) target[last] = [];
    return target[last];
  };

  FlowV4Doc.prototype.appendAt = function (path, value) {
    var items = this.ensureArrayAt(path);
    items.push(clone(value));
    this.dirty = true;
    return items[items.length - 1];
  };

  FlowV4Doc.prototype.removeAt = function (path, index) {
    var items = this.ensureArrayAt(path);
    if (index < 0 || index >= items.length) return false;
    items.splice(index, 1);
    this.dirty = true;
    return true;
  };

  // ---- layout ------------------------------------------------------------

  FlowV4Doc.prototype.ensureLayout = function () {
    if (!isObject(this.doc.layout)) this.doc.layout = {};
    this.doc.layout.schema = 1;
    if (!isObject(this.doc.layout.positions)) this.doc.layout.positions = {};
    return this.doc.layout;
  };

  FlowV4Doc.prototype.layout = function () {
    if (!isObject(this.doc.layout)) return { schema: 1, positions: {} };
    return this.doc.layout;
  };

  /// 折叠态：region/recursion 的框折起来时记在 `layout.folded`（不进内容哈希，
  /// 但随保存写回，刷新后还在）。
  FlowV4Doc.prototype.foldedIds = function () {
    var layout = this.doc.layout;
    return isObject(layout) && Array.isArray(layout.folded) ? layout.folded : [];
  };

  FlowV4Doc.prototype.isFolded = function (id) {
    return this.foldedIds().indexOf(String(id)) >= 0;
  };

  FlowV4Doc.prototype.setFolded = function (id, folded) {
    var layout = this.ensureLayout();
    var key = String(id);
    var ids = this.foldedIds().filter(function (item) {
      return item !== key;
    });
    if (folded) ids.push(key);
    if (ids.length) layout.folded = ids;
    else delete layout.folded;
    this.dirty = true;
    return !!folded;
  };

  /// 保存边界：把内存里的 layout 再规范一次（旧会话/旧文件也能写回后端）。
  FlowV4Doc.prototype.normalizeLayout = function () {
    normalizeLayout(this.doc);
    return this;
  };

  /// 把边上 `null` 的可选字段重新归一成「未设置」（#876）：整份文档加载时已经
  /// 归一过，代码模式直接替换节点/边时还要再跑一次。
  FlowV4Doc.prototype.normalizeEdges = function () {
    normalizeEdges(this.doc.graph);
    return this;
  };

  /// 字段改名（#879）：在节点的 `in`/`out` 映射里搬字段。`out` 段还要把
  /// `/nodes/<id>/out/<旧名>` 的指针一起改成新名——别处引用旧字段名会悬空。
  FlowV4Doc.prototype.renameMappingKey = function (id, section, from, to) {
    var node = this.node(id);
    if (!node) throw new Error('节点 ' + id + ' 不存在');
    var mapping = isObject(node[section]) ? node[section] : null;
    if (!mapping || mapping[from] === undefined) throw new Error('字段 ' + from + ' 不存在');
    var next = String(to === undefined || to === null ? '' : to).trim();
    if (!next) throw new Error('字段名不能为空');
    if (next.charAt(0) === '$') throw new Error('字段名不能以 $ 开头');
    if (next === from) return node;
    if (mapping[next] !== undefined) throw new Error('字段 ' + next + ' 已存在');
    // 原位换名（#881）：`delete + 赋值` 会把键排到末尾，表单与弹框里的行顺序
    // 会跟着跳；按原键序重建，只有名字变、位置不变。
    var rebuilt = {};
    Object.keys(mapping).forEach(function (key) {
      if (key === from) rebuilt[next] = mapping[from];
      else rebuilt[key] = mapping[key];
    });
    node[section] = rebuilt;
    this.dirty = true;
    if (section === 'out') {
      var oldPrefix = '/nodes/' + id + '/out/' + from;
      var newPrefix = '/nodes/' + id + '/out/' + next;
      rewritePointerPrefix(this.doc.graph, oldPrefix, newPrefix);
      if (isObject(this.doc.interface)) {
        rewritePointerPrefix(this.doc.interface, oldPrefix, newPrefix);
      }
    }
    return node;
  };

  /// 节点 id 的合法性（#871）：非空、不含 `/` 与 `#`（帧 id 语法）、本定义内唯一。
  /// `exceptId` 是正在改名的节点（改成自己视为合法）。
  FlowV4Doc.prototype.nodeIdProblem = function (nextId, exceptId) {
    var id = String(nextId === undefined || nextId === null ? '' : nextId).trim();
    if (!id) return 'id 不能为空';
    if (/[\/#]/.test(id)) return 'id 不能包含 / 或 #';
    var taken = this.nodeIds().some(function (other) {
      return other === id && other !== exceptId;
    });
    if (taken) return '已有节点叫 ' + id;
    return '';
  };

  /// 改节点 id（#871）：节点、所有图的 `edges[].from/to`、layout 位置一起搬。
  FlowV4Doc.prototype.renameNode = function (id, nextId) {
    var node = this.node(id);
    if (!node) throw new Error('节点 ' + id + ' 不存在');
    var next = String(nextId === undefined || nextId === null ? '' : nextId).trim();
    var problem = this.nodeIdProblem(next, id);
    if (problem) throw new Error(problem);
    if (next === id) return node;
    node.id = next;
    // id 全局唯一，跨 body 重写边也安全；图的递归遍历用共享的 `eachNode`。
    var rewriteEdges = function (graph) {
      (graph.edges || []).forEach(function (edge) {
        if (edge.from === id) edge.from = next;
        if (edge.to === id) edge.to = next;
      });
    };
    rewriteEdges(this.doc.graph);
    eachNode(this.doc.graph, function (each) {
      if (isObject(each.body)) rewriteEdges(each.body);
    });
    // 表达式指针、interface.entry 也引用节点 id（#872）；原地改，别换掉
    // 图对象——否则返回的 node 与原文档脱钩（#874）。
    rewriteIdRefs(this.doc.graph, id, next);
    if (isObject(this.doc.interface)) {
      rewriteIdRefs(this.doc.interface, id, next);
      // 入口/出口挂在 interface.capability 上（#872 复核）。
      var capability = this.doc.interface.capability;
      if (isObject(capability)) {
        if (capability.entry === id) capability.entry = next;
        if (capability.output === id) capability.output = next;
      }
    }
    var layout = this.doc.layout;
    if (isObject(layout) && isObject(layout.positions) && layout.positions[id]) {
      layout.positions[next] = layout.positions[id];
      delete layout.positions[id];
    }
    this.dirty = true;
    return node;
  };

  FlowV4Doc.prototype.position = function (id) {
    var layout = isObject(this.doc.layout) ? this.doc.layout : null;
    var position = layout && layout.positions ? layout.positions[id] : null;
    if (!position) return null;
    return { x: Number(position.x) || 0, y: Number(position.y) || 0 };
  };

  FlowV4Doc.prototype.moveNode = function (id, x, y) {
    if (!this.node(id)) throw new Error('节点 ' + id + ' 不存在');
    var layout = this.ensureLayout();
    layout.positions[id] = { x: Math.round(Number(x) || 0), y: Math.round(Number(y) || 0) };
    this.dirty = true;
    return layout.positions[id];
  };

  // ---- 保存边界 ----------------------------------------------------------

  FlowV4Doc.prototype.toJSON = function () {
    return clone(this.doc);
  };

  FlowV4Doc.prototype.toText = function () {
    return JSON.stringify(this.doc);
  };

  FlowV4Doc.prototype.markSaved = function (revision) {
    this.dirty = false;
    // 保存成功后，磁盘上的 id 就是当前文档 id：改名的下一次保存不再触发改名。
    this.loadedId = String((this.doc && this.doc.id) || '') || null;
    if (revision === undefined) return;
    this.revision = revision;
    this.revisionId = revision ? String((this.doc && this.doc.id) || '') : null;
  };

  /// 文档是否改了 id（保存时要走改名而不是新建）。
  FlowV4Doc.prototype.renamed = function () {
    var current = String((this.doc && this.doc.id) || '');
    return !!this.loadedId && this.loadedId !== current;
  };

  /// 目标 id 对应的 If-Match 令牌；id 与打开/保存时不一致就返回 null
  /// （改名走 rename，旧令牌属于旧 id，不能拿去比新 id 的版本）。
  FlowV4Doc.prototype.ifMatch = function (id) {
    var target = String(
      id === undefined || id === null ? (this.doc && this.doc.id) || '' : id
    );
    return this.revision && this.revisionId === target ? this.revision : null;
  };

  global.FlowV4Model = {
    FlowV4Doc: FlowV4Doc
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
