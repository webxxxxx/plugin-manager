// P2-B：flow/2.0 编辑器的状态机与文档操作（纯逻辑，不碰 DOM）。
//
// editor.js 把 DOM 事件翻译成这里的方法调用；view.js 再把状态渲染成字符串。
// 这样画布/检查器/试运行的验收可以在 Node guardrail 里直接跑，不依赖浏览器。
(function (global) {
  'use strict';

  function util() {
    return global.FlowV4Util;
  }

  function modelOf() {
    return global.FlowV4Model;
  }

  function validateOf() {
    return global.FlowV4Validate;
  }

  function viewOf() {
    return global.FlowV4View;
  }

  function mappingOf() {
    return global.FlowV4Mapping;
  }

  function isObject(value) {
    return util().isObject(value);
  }

  function clone(value) {
    return util().clone(value);
  }

  /// 递归替换 graph（含 region/recursion body）里的节点。
  function replaceNodeInGraph(graph, id, value) {
    if (!isObject(graph) || !Array.isArray(graph.nodes)) return false;
    for (var index = 0; index < graph.nodes.length; index += 1) {
      if (graph.nodes[index].id === id) {
        graph.nodes[index] = value;
        return true;
      }
    }
    for (var cursor = 0; cursor < graph.nodes.length; cursor += 1) {
      var node = graph.nodes[cursor];
      if (node.body && replaceNodeInGraph(node.body, id, value)) return true;
    }
    return false;
  }

  // ---- human 表单（P3）：只支持引擎 form.schema 的同一份子集 ------------
  function typeOk(type, value) {
    if (type === 'null') return value === null;
    if (type === 'boolean') return typeof value === 'boolean';
    if (type === 'object') return isObject(value);
    if (type === 'array') return Array.isArray(value);
    if (type === 'string') return typeof value === 'string';
    if (type === 'number') return typeof value === 'number' && isFinite(value);
    if (type === 'integer') return typeof value === 'number' && isFinite(value) && value % 1 === 0;
    return true;
  }

  function formError(schema, values) {
    if (!isObject(schema)) return null;
    var props = isObject(schema.properties) ? schema.properties : {};
    var required = Array.isArray(schema.required) ? schema.required : [];
    var name;
    for (var r = 0; r < required.length; r += 1) {
      name = required[r];
      if (!Object.prototype.hasOwnProperty.call(values, name)) return '字段 ' + name + ' 必填';
    }
    if (schema.additionalProperties === false) {
      for (name in values) {
        if (Object.prototype.hasOwnProperty.call(values, name) && !Object.prototype.hasOwnProperty.call(props, name)) {
          return '字段 ' + name + ' 不认识';
        }
      }
    }
    for (name in values) {
      if (!Object.prototype.hasOwnProperty.call(values, name)) continue;
      var field = props[name];
      if (!isObject(field)) continue;
      var value = values[name];
      if (Array.isArray(field.type)) {
        var any = false;
        for (var t = 0; t < field.type.length; t += 1) {
          if (typeOk(field.type[t], value)) any = true;
        }
        if (!any) return '字段 ' + name + ' 类型不对';
      } else if (field.type && !typeOk(field.type, value)) {
        return '字段 ' + name + ' 类型不对';
      }
      if (Array.isArray(field.enum)) {
        var hit = false;
        for (var e = 0; e < field.enum.length; e += 1) {
          if (JSON.stringify(field.enum[e]) === JSON.stringify(value)) hit = true;
        }
        if (!hit) return '字段 ' + name + ' 不在允许的取值里';
      }
      if (Object.prototype.hasOwnProperty.call(field, 'const') && JSON.stringify(field.const) !== JSON.stringify(value)) {
        return '字段 ' + name + ' 必须等于 ' + JSON.stringify(field.const);
      }
      if (typeof value === 'string') {
        if (typeof field.minLength === 'number' && value.length < field.minLength) return '字段 ' + name + ' 太短';
        if (typeof field.maxLength === 'number' && value.length > field.maxLength) return '字段 ' + name + ' 太长';
      }
      if (typeof value === 'number') {
        if (typeof field.minimum === 'number' && value < field.minimum) return '字段 ' + name + ' 小于最小值';
        if (typeof field.maximum === 'number' && value > field.maximum) return '字段 ' + name + ' 大于最大值';
      }
      if (Array.isArray(value)) {
        if (typeof field.minItems === 'number' && value.length < field.minItems) return '字段 ' + name + ' 项太少';
        if (typeof field.maxItems === 'number' && value.length > field.maxItems) return '字段 ' + name + ' 项太多';
      }
    }
    return null;
  }

  /// 接管一份文档：普通对象交给 `FlowV4Doc`；已有实例时把 revision 换成这次
  /// 打开拿到的值（没有就清空），不沿用上一份文档的版本令牌。
  function adoptDoc(doc, revision) {
    var Doc = modelOf().FlowV4Doc;
    var token = revision || null;
    if (doc instanceof Doc) {
      doc.revision = token;
      return doc;
    }
    return new Doc(doc === undefined ? undefined : doc, { revision: token });
  }

  function FlowV4EditorState(doc, options) {
    options = options || {};
    // 打开已有流时 GET definition 会带 revision：它是保存时 If-Match 的令牌，
    // 必须随文档一起带进编辑器，否则替换写入会被后端拒绝。
    this.doc = adoptDoc(doc, options.revision);
    if (!this.doc.doc.id) {
      this.doc.setDocField('id', 'demo');
      this.doc.setDocField('version', '0.1.0');
    }
    this.catalog = options.catalog || [];
    this.flows = options.flows || [];
    this.query = '';
    this.kind = 'node';
    this.leftSelected = null;
    this.leftGroups = {};
    this.mobileTab = 'canvas';
    this.mapDialog = null;
    this.mapPending = '';
    // 弹框里正在填的「新增字段」草稿：`pointer` 为空表示空白新增（#877）。
    this.mapDraft = null;
    // 正在行内改名的字段（#879）：{node, section, from}。
    this.keyEdit = null;
    this.exprDialog = null;
    this.subflowStack = [];
    this.mcpServers = [];
    this.mcpTools = {};
    this.mcpOpen = {};
    this.selection = null;
    this.graphPath = [];
    this.viewport = { x: 40, y: 40, zoom: 1 };
    this.connect = null;
    this.issues = [];
    this.remoteIssues = [];
    this.remoteFor = '';
    // 校验结果来源：'local'（离线规则）/ 'remote'（后端新鲜结果）/ 'offline'
    // （刚刚请求失败，继续用本地规则并在面板里注明）。#873
    this.validationSource = 'local';
    this.run = { status: 'idle', events: [], activeNode: null, failedNode: null, pause: null };
    this.message = '';
    this.error = false;
    this.highlightField = '';
    this.transport = null;
    this.running = false;
  }

  FlowV4EditorState.prototype.graph = function () {
    return this.doc.graphAt(this.graphPath) || this.doc.graph();
  };

  FlowV4EditorState.prototype.nodes = function () {
    return this.graph().nodes || [];
  };

  FlowV4EditorState.prototype.edges = function () {
    return this.graph().edges || [];
  };

  FlowV4EditorState.prototype.node = function (id) {
    return this.doc.node(id);
  };

  FlowV4EditorState.prototype.setMessage = function (message, isError) {
    this.message = message || '';
    this.error = !!isError;
    return this;
  };

  // ---- 选择 / 画布 -------------------------------------------------------

  FlowV4EditorState.prototype.selectNode = function (id) {
    if (!this.doc.node(id)) return this;
    this.selection = { kind: 'node', id: id };
    this.highlightField = '';
    // 换节点时丢掉还在行内改名的字段（#879），免得回车改到别的节点上。
    this.keyEdit = null;
    this.mapDraft = null;
    return this;
  };

  FlowV4EditorState.prototype.selectEdge = function (index) {
    if (!this.edges()[index]) return this;
    this.selection = { kind: 'edge', index: index };
    return this;
  };

  FlowV4EditorState.prototype.clearSelection = function () {
    this.selection = null;
    this.highlightField = '';
    this.keyEdit = null;
    this.mapDraft = null;
    return this;
  };

  FlowV4EditorState.prototype.addNode = function (kind, x, y, fields) {
    var id = this.doc.uniqueId(kind);
    var patch = fields || {};
    patch.id = id;
    var node = this.doc.addNodeAt(this.graphPath, kind, patch);
    var at = x === undefined || y === undefined ? null : { x: x, y: y };
    if (!at) {
      var nodes = this.nodes();
      at = { x: 40 + (nodes.length % 4) * 240, y: 40 + Math.floor(nodes.length / 4) * 120 };
    }
    this.doc.moveNode(id, at.x, at.y);
    this.selection = { kind: 'node', id: id };
    this.message = '已添加 ' + kind + ' 节点';
    return node;
  };

  FlowV4EditorState.prototype.setFlows = function (flows) {
    this.flows = (Array.isArray(flows) ? flows : []).filter(function (flow) {
      return flow && typeof flow.id === 'string' && flow.id;
    });
    return this;
  };

  /// 直接添加一个引用已定义流的 subflow 节点。
  FlowV4EditorState.prototype.addTrigger = function () {
    this.doc.appendAt(['interface', 'triggers'], {
      id: '',
      kind: 'interval',
      every_secs: 3600
    });
    this.message = '已添加触发器';
    return this;
  };

  FlowV4EditorState.prototype.removeTrigger = function (index) {
    if (this.doc.removeAt(['interface', 'triggers'], index)) {
      this.message = '已删除触发器';
    }
    return this;
  };

  FlowV4EditorState.prototype.addSubflowNode = function (flowId, x, y) {
    if (!flowId) return null;
    return this.addNode('subflow', x, y, { flow: flowId });
  };

  /// 左侧列表的一行：能力行生成带 uses 的 task，节点类型行按 kind 创建。
  FlowV4EditorState.prototype.addFromRow = function (row, x, y) {
    var payload = row || {};
    if (payload.uses) {
      var task = this.addNode('task', x, y, { uses: String(payload.uses) });
      this.message = '已添加 ' + payload.uses;
      return task;
    }
    return this.addNode(payload.kind || 'task', x, y);
  };

  FlowV4EditorState.prototype.setCatalog = function (rows) {
    // targets 行没有 uses：这里统一补 `<service>.<capability>@<major>`，
    // 校验与视图都按同一份索引工作。
    this.catalog = (Array.isArray(rows) ? rows : []).map(function (row) {
      if (!row || row.uses) return row;
      var copy = {};
      Object.keys(row).forEach(function (key) {
        copy[key] = row[key];
      });
      var major = row.major === undefined || row.major === null ? 1 : row.major;
      copy.uses = String(row.service || '') + '.' + String(row.capability || '') + '@' + major;
      return copy;
    });
    return this;
  };

  FlowV4EditorState.prototype.setQuery = function (value) {
    this.query = String(value === undefined || value === null ? '' : value);
    return this;
  };

  FlowV4EditorState.prototype.setKind = function (kind) {
    this.kind = ['node', 'flow', 'capability', 'mcp'].indexOf(kind) >= 0 ? kind : 'node';
    return this;
  };

  /// 左侧列表里单击只选中行；加节点必须拖拽或点行内「＋」。
  FlowV4EditorState.prototype.selectRow = function (kind, value) {
    this.leftSelected = {
      kind: kind,
      value: String(value === undefined || value === null ? '' : value)
    };
    return this;
  };

  /// 可视化参数映射弹框：左上游、右下游，点击两项即接线；右列也能直接加字段。
  FlowV4EditorState.prototype.openMapDialog = function (nodeId, section, key) {
    if (!this.doc.node(nodeId)) return this;
    this.mapDialog = { node: nodeId, section: section || 'in', key: key || '' };
    this.mapPending = '';
    this.mapDraft = null;
    this.keyEdit = null;
    return this;
  };

  FlowV4EditorState.prototype.closeMapDialog = function () {
    this.mapDialog = null;
    this.mapPending = '';
    this.mapDraft = null;
    this.keyEdit = null;
    return this;
  };

  /// expression 的完整编辑弹框：行内是单行摘要，这里读写全文。
  FlowV4EditorState.prototype.openExprDialog = function (nodeId, section, key) {
    if (!this.doc.node(nodeId)) return this;
    var value = this.mappingValue(nodeId, section, key);
    var text = value === undefined || value === null ? '' : JSON.stringify(value, null, 2);
    this.exprDialog = {
      node: nodeId,
      section: section || 'in',
      key: key || '',
      text: text,
      error: ''
    };
    return this;
  };

  FlowV4EditorState.prototype.closeExprDialog = function () {
    this.exprDialog = null;
    return this;
  };

  FlowV4EditorState.prototype.saveExprDialog = function (raw) {
    var dialog = this.exprDialog;
    if (!dialog) return false;
    var text = String(raw === undefined || raw === null ? '' : raw).trim();
    if (!text) {
      dialog.error = '表达式不能为空';
      return false;
    }
    var value;
    try {
      value = JSON.parse(text);
    } catch (error) {
      dialog.error = 'JSON 不合法：' + error.message;
      return false;
    }
    this.setMappingValue(dialog.node, dialog.section, dialog.key, value);
    this.exprDialog = null;
    return true;
  };

  FlowV4EditorState.prototype.pickMapSource = function (pointer) {
    var dialog = this.mapDialog;
    if (!dialog) return this;
    this.mapPending = String(pointer || '');
    if (dialog.key && this.mapPending) {
      this.connectMap(dialog.key, this.mapPending);
      this.mapDialog = null;
      this.mapPending = '';
    }
    return this;
  };

  FlowV4EditorState.prototype.connectMap = function (key, pointer) {
    var dialog = this.mapDialog;
    if (!dialog || !key || !pointer) return false;
    this.doc.setNodePath(dialog.node, [dialog.section, key], { $from: String(pointer) });
    this.mapPending = '';
    this.setMessage('已引用 ' + pointer + ' → ' + key);
    return true;
  };

  /// 断开一条连线（#879）：只清掉引用，字段保留——写成空常量，等用户重新接线
  /// 或直接改成别的值。删除字段走单独的删除按钮。
  FlowV4EditorState.prototype.disconnectMap = function (key) {
    var dialog = this.mapDialog;
    if (!dialog || !key) return false;
    this.doc.setNodePath(dialog.node, [dialog.section, key], '');
    this.setMessage('已断开 ' + key + '（字段保留）');
    return true;
  };

  /// 在弹框里开一行「新增字段」草稿（#877）：带 `pointer` 就是基于某个上游
  /// 字段新增（确认时写成 `{$from: pointer}`），不带就是空白新增。
  FlowV4EditorState.prototype.beginMapField = function (pointer) {
    if (!this.mapDialog) return this;
    this.mapDraft = {
      pointer: String(pointer === undefined || pointer === null ? '' : pointer),
      name: ''
    };
    this.setMessage(
      this.mapDraft.pointer
        ? '新增字段将引用 ' + this.mapDraft.pointer
        : '新增字段默认引用 /input，可再接线'
    );
    return this;
  };

  FlowV4EditorState.prototype.setMapDraftName = function (name) {
    if (!this.mapDraft) return this;
    this.mapDraft.name = String(name === undefined || name === null ? '' : name);
    return this;
  };

  FlowV4EditorState.prototype.cancelMapField = function () {
    this.mapDraft = null;
    return this;
  };

  /// 弹框里点字段行改名（#879）：文档里已有的字段进编辑行；推导出来的字段
  /// 没有可改的东西，改成预填名字的「新增字段」草稿。属性表单的字段名是常驻
  /// 文本框（#889），不共用这份编辑状态。
  FlowV4EditorState.prototype.editMapKey = function (nodeId, section, key) {
    var node = this.doc.node(nodeId);
    if (!node) return this;
    var mapping = isObject(node[section]) ? node[section] : {};
    this.mapDraft = null;
    if (mapping[key] === undefined) {
      this.beginMapField('');
      this.setMapDraftName(key);
      this.setMessage('字段 ' + key + ' 还没设置：确认后按这个名字新增');
      return this;
    }
    this.keyEdit = { node: nodeId, section: section, from: key, name: key };
    this.setMessage('改字段名：' + key);
    return this;
  };

  FlowV4EditorState.prototype.setKeyEditName = function (name) {
    if (!this.keyEdit) return this;
    this.keyEdit.name = String(name === undefined || name === null ? '' : name);
    return this;
  };

  FlowV4EditorState.prototype.cancelKeyEdit = function () {
    this.keyEdit = null;
    return this;
  };

  /// 提交字段改名：重名/空名/`$` 开头都拒绝，输入留在编辑框里。
  FlowV4EditorState.prototype.commitKeyEdit = function (name) {
    var edit = this.keyEdit;
    if (!edit) return false;
    var typed = name === undefined ? edit.name : name;
    try {
      this.doc.renameMappingKey(edit.node, edit.section, edit.from, typed);
    } catch (error) {
      this.setMessage(String(error && error.message ? error.message : error), true);
      return false;
    }
    var renamed = String(typed === undefined || typed === null ? '' : typed).trim();
    this.keyEdit = null;
    this.setMessage('字段已改名为 ' + renamed);
    return true;
  };

  /// 属性表单里的字段名文本框（#889）：回车或失焦提交。被拒（空名/`$` 开头/
  /// 重名）时把这一行标红并说明原因，重绘后输入框回到文档里的旧名字。
  FlowV4EditorState.prototype.renameMapKey = function (nodeId, section, from, name) {
    try {
      this.doc.renameMappingKey(nodeId, section, from, name);
    } catch (error) {
      this.highlightField = section + '/' + from;
      this.setMessage(String(error && error.message ? error.message : error), true);
      return false;
    }
    var renamed = String(name === undefined || name === null ? '' : name).trim();
    this.highlightField = '';
    // 只改了首尾空格时文档没动，别再报一句「已改名」。
    if (renamed !== from) this.setMessage('字段已改名为 ' + renamed);
    return true;
  };

  /// 提交草稿（#877）。与属性表单的「添字段」同一套默认值：没有来源时写
  /// `/input`；重名、空名、`$` 开头都拒绝，草稿保留让用户改。
  FlowV4EditorState.prototype.commitMapField = function (name) {
    var dialog = this.mapDialog;
    if (!dialog) return false;
    var typed = name === undefined ? (this.mapDraft && this.mapDraft.name) : name;
    var key = String(typed === undefined || typed === null ? '' : typed).trim();
    if (!key) {
      this.setMessage('字段名不能为空', true);
      return false;
    }
    if (key.charAt(0) === '$') {
      this.setMessage('字段名不能以 $ 开头', true);
      return false;
    }
    var node = this.doc.node(dialog.node);
    if (!node) return false;
    var mapping = isObject(node[dialog.section]) ? clone(node[dialog.section]) : {};
    if (mapping[key] !== undefined) {
      this.setMessage('字段 ' + key + ' 已存在', true);
      return false;
    }
    var pointer = this.mapDraft && this.mapDraft.pointer ? this.mapDraft.pointer : '/input';
    mapping[key] = mappingOf().field(pointer);
    this.doc.setNodeField(dialog.node, dialog.section, mapping);
    this.mapDraft = null;
    this.setMessage('已新增字段 ' + key + ' ← ' + pointer);
    return true;
  };

  FlowV4EditorState.prototype.toggleGroup = function (name) {
    var open = this.leftGroups[name] === true;
    this.leftGroups = {};
    if (!open) this.leftGroups[name] = true;
    return this;
  };

  FlowV4EditorState.prototype.setMobileTab = function (name) {
    this.mobileTab = ['left', 'canvas', 'side'].indexOf(name) >= 0 ? name : 'canvas';
    return this;
  };

  /// 复制选中的节点（不带边），id 加 `-copy` 后缀并保证唯一。
  FlowV4EditorState.prototype.duplicateSelection = function () {
    if (!this.selection || this.selection.kind !== 'node') return null;
    var source = this.doc.node(this.selection.id);
    if (!source) return null;
    var clone = JSON.parse(JSON.stringify(source));
    var id = String(source.id) + '-copy';
    var index = 2;
    while (this.doc.node(id)) {
      id = String(source.id) + '-copy' + index;
      index += 1;
    }
    clone.id = id;
    var position = this.doc.position(source.id) || { x: 0, y: 0 };
    this.doc.addNodeAt(this.graphPath, clone.kind, clone);
    this.doc.moveNode(id, position.x + 32, position.y + 32);
    this.selection = { kind: 'node', id: id };
    this.message = '已复制 ' + source.id + ' → ' + id;
    return this.doc.node(id);
  };

  /// 进入子流：把父文档/选择/视口压栈，画布与检查器切到子流文档。
  FlowV4EditorState.prototype.enterSubflowDoc = function (flow, doc, revision) {
    this.subflowStack.push({
      doc: this.doc,
      graphPath: this.graphPath,
      viewport: this.viewport,
      selection: this.selection,
      flow: flow
    });
    this.doc = adoptDoc(doc, revision);
    this.graphPath = [];
    this.selection = null;
    this.connect = null;
    this.viewport = { x: 40, y: 40, zoom: 1 };
    this.issues = [];
    this.remoteIssues = [];
    this.remoteFor = '';
    this.validationSource = 'local';
    this.message = '已展开子流 ' + flow;
    return this;
  };

  FlowV4EditorState.prototype.leaveSubflow = function () {
    var frame = this.subflowStack.pop();
    if (!frame) return false;
    this.doc = frame.doc;
    this.graphPath = frame.graphPath;
    this.viewport = frame.viewport;
    this.selection = frame.selection;
    this.connect = null;
    this.message = '已返回 ' + (frame.flow || '根图');
    return true;
  };

  /// 返回到保留 `depth` 层子流的位置；0 表示回到根图。
  FlowV4EditorState.prototype.leaveSubflowTo = function (depth) {
    var keep = Math.max(0, Math.floor(Number(depth) || 0));
    while (this.subflowStack.length > keep) this.leaveSubflow();
    if (keep === 0) this.graphPath = [];
    return this;
  };

  /// 根文档或任意子流层有未保存修改。
  FlowV4EditorState.prototype.docDirty = function () {
    if (this.doc.dirty) return true;
    return this.subflowStack.some(function (frame) {
      return frame.doc.dirty;
    });
  };

  FlowV4EditorState.prototype.setMcpServers = function (servers) {
    this.mcpServers = Array.isArray(servers) ? servers : [];
    return this;
  };

  FlowV4EditorState.prototype.setMcpTools = function (server, tools) {
    this.mcpTools[server] = Array.isArray(tools) ? tools : [];
    return this;
  };

  FlowV4EditorState.prototype.toggleMcpServer = function (server) {
    var open = this.mcpOpen[server] === true;
    this.mcpOpen = {};
    if (!open) this.mcpOpen[server] = true;
    return this;
  };

  /// MCP 工具行：生成 mcp.call task，in 预填 server/tool/arguments。
  FlowV4EditorState.prototype.addMcpTool = function (server, tool, x, y) {
    var row = null;
    (this.catalog || []).some(function (candidate) {
      if (candidate.service === 'mcp' && candidate.capability === 'call') {
        row = candidate;
        return true;
      }
      return false;
    });
    if (!row) {
      this.setMessage('MCP 能力还没有注册（flow.targets 缺 mcp.call）', true);
      return null;
    }
    var major = row.major === undefined || row.major === null ? 1 : row.major;
    var node = this.addNode('task', x, y, {
      uses: 'mcp.call@' + major,
      in: { server: server, tool: tool, arguments: {} }
    });
    this.message = '已添加 MCP ' + server + '/' + tool;
    return node;
  };

  FlowV4EditorState.prototype.removeSelection = function () {
    if (!this.selection) return false;
    if (this.selection.kind === 'edge') {
      var removedEdge = this.doc.removeEdgeAt(this.graphPath, this.selection.index);
      if (removedEdge) this.clearSelection();
      return removedEdge;
    }
    var id = this.selection.id;
    var removed = this.doc.removeNode(id);
    if (removed) this.clearSelection();
    return removed;
  };

  FlowV4EditorState.prototype.removeEdge = function (index) {
    var removed = this.doc.removeEdgeAt(this.graphPath, index);
    this.selection = null;
    this.message = removed ? '已删除连线' : '连线不存在';
    return removed;
  };

  /// 节点当前实际显示位置：有 layout 用 layout，没有则按节点序号给默认格位。
  /// 拖动与视图必须共用这一份，否则点击没有 layout 的节点会从 (0,0) 起拖。
  FlowV4EditorState.prototype.nodePosition = function (id) {
    var saved = this.doc.position(id);
    if (saved) return saved;
    var nodes = this.graph().nodes || [];
    var index = -1;
    for (var i = 0; i < nodes.length; i += 1) {
      if (nodes[i].id === id) {
        index = i;
        break;
      }
    }
    if (index < 0) return { x: 0, y: 0 };
    return {
      x: 40 + (index % 4) * 240,
      y: 40 + Math.floor(index / 4) * 120
    };
  };

  FlowV4EditorState.prototype.moveNode = function (id, x, y) {
    if (!this.doc.node(id)) return this;
    this.doc.moveNode(id, x, y);
    return this;
  };

  /// 画布「整理」：按 DAG 分层（Kahn）。并行的同层节点纵向居中，汇合节点
  /// 排在所有依赖之后；自环忽略，异常环放到最后兜底，避免所有节点叠在 0,0。
  FlowV4EditorState.prototype.arrangeGraph = function (options) {
    options = options || {};
    var graph = this.graph();
    var nodes = graph.nodes || [];
    if (!nodes.length) {
      this.setMessage('没有节点可整理');
      return this;
    }
    var margin = 40;
    var layerGap = 260;
    var nodeGap = 104;
    var rowGap = 80;
    var width = Number(options.width) > 0 ? Number(options.width) : 900;
    // 按画布宽度决定一行放几层；长链换行，避免拉成一条屏幕外的直线。
    var columns = Math.max(1, Math.floor((width - margin * 2) / layerGap));
    columns = Math.min(columns, 6);
    var ids = nodes.map(function (node) {
      return node.id;
    });
    var known = {};
    ids.forEach(function (id) {
      known[id] = true;
    });
    var layer = {};
    var indegree = {};
    var next = {};
    ids.forEach(function (id) {
      layer[id] = 0;
      indegree[id] = 0;
      next[id] = [];
    });
    (graph.edges || []).forEach(function (edge) {
      if (!edge || edge.from === edge.to) return;
      if (!known[edge.from] || !known[edge.to]) return;
      next[edge.from].push(edge.to);
      indegree[edge.to] += 1;
    });
    var queue = ids.filter(function (id) {
      return indegree[id] === 0;
    });
    while (queue.length) {
      var id = queue.shift();
      next[id].forEach(function (to) {
        layer[to] = Math.max(layer[to], layer[id] + 1);
        indegree[to] -= 1;
        if (indegree[to] === 0) queue.push(to);
      });
    }
    // 非自环的环不合法；仍然给一个不重叠的兜底层级，不要把节点都放回 0。
    var fallback = 0;
    ids.forEach(function (id) {
      if (indegree[id] > 0) fallback = Math.max(fallback, layer[id] + 1);
    });
    ids.forEach(function (id) {
      if (indegree[id] > 0) {
        layer[id] = fallback;
        fallback += 1;
      }
    });
    var groups = {};
    ids.forEach(function (id) {
      (groups[layer[id]] = groups[layer[id]] || []).push(id);
    });
    var layers = Object.keys(groups)
      .map(Number)
      .sort(function (left, right) {
        return left - right;
      });
    var self = this;
    var cursor = margin;
    for (var start = 0; start < layers.length; start += columns) {
      var rowLayers = layers.slice(start, start + columns);
      var maxRows = rowLayers.reduce(function (max, key) {
        return Math.max(max, groups[key].length);
      }, 1);
      rowLayers.forEach(function (key, column) {
        var group = groups[key];
        var top = cursor + (maxRows - group.length) * 52;
        group.forEach(function (id, index) {
          self.doc.moveNode(id, margin + column * layerGap, top + index * nodeGap);
        });
      });
      cursor += maxRows * nodeGap + rowGap;
    }
    this.setMessage('已整理 ' + ids.length + ' 个节点');
    return this;
  };

  /// 把当前 graph 的节点包围盒装进画布：只缩小不放大，并居中。
  FlowV4EditorState.prototype.fitViewport = function (width, height) {
    var w = Number(width) > 0 ? Number(width) : 900;
    var h = Number(height) > 0 ? Number(height) : 600;
    var nodes = this.graph().nodes || [];
    if (!nodes.length) {
      this.viewport = { x: 40, y: 40, zoom: 1 };
      return this;
    }
    var minX = Infinity;
    var minY = Infinity;
    var maxX = -Infinity;
    var maxY = -Infinity;
    nodes.forEach(function (node) {
      var position = this.nodePosition(node.id);
      minX = Math.min(minX, position.x);
      minY = Math.min(minY, position.y);
      maxX = Math.max(maxX, position.x + 190);
      maxY = Math.max(maxY, position.y + 64);
    }, this);
    var pad = 40;
    var boxWidth = Math.max(1, maxX - minX);
    var boxHeight = Math.max(1, maxY - minY);
    var zoom = Math.min(
      1,
      (w - pad * 2) / boxWidth,
      (h - pad * 2) / boxHeight
    );
    zoom = Math.max(0.2, Math.round(zoom * 1000) / 1000);
    this.viewport = {
      x: (w - boxWidth * zoom) / 2 - minX * zoom,
      y: (h - boxHeight * zoom) / 2 - minY * zoom,
      zoom: zoom
    };
    return this;
  };

  FlowV4EditorState.prototype.enterGraph = function (id) {
    var node = this.doc.node(id);
    if (!node || !isObject(node.body)) return false;
    this.graphPath.push(id);
    this.clearSelection();
    return true;
  };

  FlowV4EditorState.prototype.leaveGraph = function (depth) {
    var keep = depth === undefined ? 0 : Math.max(0, Number(depth) || 0);
    this.graphPath = this.graphPath.slice(0, keep);
    this.clearSelection();
    return this;
  };

  // ---- 连线 --------------------------------------------------------------

  FlowV4EditorState.prototype.beginConnect = function (id, x, y) {
    if (!this.doc.node(id)) return this;
    this.connect = { from: id, x1: x || 0, y1: y || 0, x2: x || 0, y2: y || 0 };
    return this;
  };

  FlowV4EditorState.prototype.updateConnect = function (x, y) {
    if (!this.connect) return this;
    this.connect.x2 = x;
    this.connect.y2 = y;
    return this;
  };

  FlowV4EditorState.prototype.cancelConnect = function () {
    this.connect = null;
    return this;
  };

  FlowV4EditorState.prototype.connectTo = function (targetId) {
    if (!this.connect) return false;
    var from = this.connect.from;
    this.connect = null;
    if (!from || !targetId) {
      this.setMessage('没有选中连线目标', true);
      return false;
    }
    var selfLoop = from === targetId;
    if (selfLoop) {
      var selfNode = this.doc.node(from);
      if (!selfNode || selfNode.kind !== 'recursion') {
        this.setMessage('只有 recursion 节点允许自环', true);
        return false;
      }
    }
    var existing = this.edges().some(function (edge) {
      return edge.from === from && edge.to === targetId && (edge.on || 'success') === 'success';
    });
    if (existing) {
      this.setMessage('这条边已经存在', true);
      return false;
    }
    this.doc.addEdgeAt(this.graphPath, { from: from, to: targetId });
    var index = this.edges().length - 1;
    this.selection = { kind: 'edge', index: index };
    this.message = '已连线 ' + from + (selfLoop ? ' ↺' : ' → ' + targetId);
    return true;
  };

  // ---- 视口 --------------------------------------------------------------

  FlowV4EditorState.prototype.zoomAt = function (delta, center) {
    var zoom = Math.max(0.4, Math.min(2, (this.viewport.zoom || 1) * (delta || 1)));
    var point = center || { x: 0, y: 0 };
    var ratio = zoom / (this.viewport.zoom || 1);
    this.viewport.x = point.x - (point.x - this.viewport.x) * ratio;
    this.viewport.y = point.y - (point.y - this.viewport.y) * ratio;
    this.viewport.zoom = zoom;
    return this;
  };

  FlowV4EditorState.prototype.panBy = function (dx, dy) {
    this.viewport.x += Number(dx) || 0;
    this.viewport.y += Number(dy) || 0;
    return this;
  };

  FlowV4EditorState.prototype.toWorld = function (screenX, screenY) {
    return {
      x: (screenX - this.viewport.x) / this.viewport.zoom,
      y: (screenY - this.viewport.y) / this.viewport.zoom
    };
  };

  // ---- 属性编辑 ----------------------------------------------------------

  function coerce(type, raw) {
    if (type === 'integer' || type === 'number') {
      if (raw === '' || raw === undefined || raw === null) return undefined;
      var number = Number(raw);
      if (!isFinite(number)) throw new Error('不是数字');
      return type === 'integer' ? Math.round(number) : number;
    }
    if (type === 'boolean') return raw === true || raw === 'true' || raw === 'on';
    if (type === 'json') {
      if (typeof raw !== 'string') return raw;
      return raw === '' ? undefined : JSON.parse(raw);
    }
    if (type === 'join') {
      if (raw === 'quorum') return { mode: 'quorum', n: 2 };
      return raw;
    }
    return raw;
  }

  /// 改节点 id（#871）：非法（空 / 含 / 或 # / 重名）只提示，不改文档。
  FlowV4EditorState.prototype.renameNode = function (id, nextId) {
    try {
      this.doc.renameNode(id, nextId);
    } catch (error) {
      // 被拒的 id 把字段标红（#875）：只发一条消息，用户看不出是哪个输入框。
      this.highlightField = 'id';
      this.setMessage(String(error && error.message ? error.message : error), true);
      return false;
    }
    this.selection = { kind: 'node', id: String(nextId).trim() };
    this.highlightField = '';
    this.setMessage('节点 id 已改为 ' + this.selection.id);
    return true;
  };

  FlowV4EditorState.prototype.setNodeValue = function (id, path, type, raw) {
    var node = this.doc.node(id);
    if (!node) throw new Error('节点 ' + id + ' 不存在');
    var value;
    try {
      value = coerce(type, raw);
    } catch (error) {
      this.setMessage('值不合法：' + error.message, true);
      return false;
    }
    this.doc.setNodePath(id, path, value);
    this.setMessage('已修改 ' + id + ' / ' + path.join('/'));
    return true;
  };

  FlowV4EditorState.prototype.setDocValue = function (path, type, raw) {
    try {
      this.doc.setDocPath(path, coerce(type, raw));
    } catch (error) {
      this.setMessage('值不合法：' + error.message, true);
      return false;
    }
    return true;
  };

  FlowV4EditorState.prototype.setEdgeField = function (index, key, type, raw) {
    var edge = this.edges()[index];
    if (!edge) return false;
    if (key === 'port' && (raw === '' || raw === undefined)) {
      delete edge.port;
      this.doc.dirty = true;
      return true;
    }
    try {
      var value = coerce(type, raw);
      if (value === undefined) delete edge[key];
      else edge[key] = value;
      this.doc.dirty = true;
      return true;
    } catch (error) {
      this.setMessage('值不合法：' + error.message, true);
      return false;
    }
  };

  // ---- 映射编辑 ----------------------------------------------------------

  function mappingPath(state, section) {
    return section === 'when' ? null : [section];
  }

  FlowV4EditorState.prototype.mappingValue = function (nodeId, section, key) {
    var node = this.doc.node(nodeId);
    if (!node) return undefined;
    if (section === 'when') return undefined;
    // 空 key 表示整个 section 本身就是一个表达式（如 out 直接写 $from/$add）。
    if (!key) return node[section];
    var mapping = node[section];
    return isObject(mapping) ? mapping[key] : undefined;
  };

  FlowV4EditorState.prototype.setMapping = function (nodeId, section, key, value) {
    var node = this.doc.node(nodeId);
    if (!node) return false;
    var mapping = isObject(node[section]) ? node[section] : {};
    if (value === undefined) delete mapping[key];
    else mapping[key] = clone(value);
    this.doc.setNodeField(nodeId, section, mapping);
    return true;
  };

  FlowV4EditorState.prototype.setEdgeMapping = function (index, key, value) {
    var edge = this.edges()[index];
    if (!edge) return false;
    if (key === 'when') {
      // 清空或输入 `null` 都等于「不设置」（#876）：后端 `Option<Value>` 也是
      // 这个语义，编辑器不该留一个 null 让检查器把它显示成字面量。
      if (value === undefined || value === null) delete edge.when;
      else edge.when = clone(value);
      this.doc.dirty = true;
      return true;
    }
    return false;
  };

  FlowV4EditorState.prototype.setMappingField = function (nodeId, section, key, pointer) {
    return this.setMapping(nodeId, section, key, mappingOf().field(pointer));
  };

  FlowV4EditorState.prototype.setMappingMode = function (nodeId, section, key, mode) {
    var current = this.mappingValue(nodeId, section, key);
    if (mode === 'field') {
      var pointer = isObject(current) && current.$from ? current.$from : '/input';
      return this.setMapping(nodeId, section, key, mappingOf().field(pointer));
    }
    if (mode === 'default') {
      var inner = isObject(current) && current.$default ? current.$default[0] : current;
      return this.setMapping(nodeId, section, key, mappingOf().withDefault(inner === undefined ? '' : inner, ''));
    }
    if (mode === 'expression') {
      if (isObject(current) && !current.$from && !current.$default) {
        return this.setMapping(nodeId, section, key, current);
      }
      var inner = current === undefined ? '' : clone(current);
      return this.setMapping(nodeId, section, key, {
        $if: [{ $exists: '/input' }, inner, inner]
      });
    }
    return this.setMapping(nodeId, section, key, '');
  };

  FlowV4EditorState.prototype.setMappingValue = function (nodeId, section, key, raw) {
    if (!key) {
      // 整段 out 就是表达式：直接替换 section，不写空字符串键。
      this.doc.setNodeField(nodeId, section, raw);
      return true;
    }
    var current = this.mappingValue(nodeId, section, key);
    if (isObject(current) && current.$default) {
      current.$default[0] = raw;
      return this.setMapping(nodeId, section, key, current);
    }
    return this.setMapping(nodeId, section, key, raw);
  };

  FlowV4EditorState.prototype.setMappingFallback = function (nodeId, section, key, fallback) {
    var current = this.mappingValue(nodeId, section, key);
    if (isObject(current) && current.$default) {
      current.$default[1] = fallback;
      return this.setMapping(nodeId, section, key, current);
    }
    return this.setMapping(nodeId, section, key, mappingOf().withDefault(current, fallback));
  };

  FlowV4EditorState.prototype.addMappingKey = function (nodeId, section, key) {
    if (!key) return false;
    var node = this.doc.node(nodeId);
    if (!node) return false;
    var mapping = isObject(node[section]) ? clone(node[section]) : {};
    if (mapping[key] !== undefined) {
      this.setMessage('字段 ' + key + ' 已存在', true);
      return false;
    }
    mapping[key] = mappingOf().field('/input');
    this.doc.setNodeField(nodeId, section, mapping);
    return true;
  };

  FlowV4EditorState.prototype.removeMappingKey = function (nodeId, section, key) {
    return this.setMapping(nodeId, section, key, undefined);
  };

  /// 人工节点的表单 schema：每次改一项都重建 properties/required，再整块写回。
  FlowV4EditorState.prototype.updateHumanSchema = function (nodeId, mutate) {
    var node = this.doc.node(nodeId);
    if (!node) return false;
    var form = isObject(node.form) ? clone(node.form) : {};
    var schema = isObject(form.schema) ? clone(form.schema) : { type: 'object', properties: {} };
    if (!isObject(schema.properties)) schema.properties = {};
    if (!Array.isArray(schema.required)) schema.required = [];
    schema.type = 'object';
    mutate(schema);
    form.schema = schema;
    this.doc.setNodePath(nodeId, ['form'], form);
    return true;
  };

  // ---- 校验 / 定位 ------------------------------------------------------

  /// 属性面板的表单/代码双模式：当前选中节点、边或整份文档。
  FlowV4EditorState.prototype.toggleCode = function () {
    this.codeMode = !this.codeMode;
    return this;
  };

  FlowV4EditorState.prototype.codeTarget = function () {
    var selection = this.selection;
    if (selection && selection.kind === 'node') {
      var node = this.doc.node(selection.id);
      return node ? clone(node) : null;
    }
    if (selection && selection.kind === 'edge') {
      var edge = this.edges()[selection.index];
      return edge ? clone(edge) : null;
    }
    return clone(this.doc.doc);
  };

  FlowV4EditorState.prototype.codeJSON = function () {
    return JSON.stringify(this.codeTarget(), null, 2);
  };

  /// 应用代码模式文本；节点 id 不允许改，整文档必须是 flow/2.0。
  FlowV4EditorState.prototype.applyCode = function (text) {
    var parsed;
    try {
      parsed = JSON.parse(String(text));
    } catch (error) {
      this.setMessage('代码不是合法 JSON：' + error.message, true);
      return false;
    }
    if (!isObject(parsed) || Array.isArray(parsed)) {
      this.setMessage('代码必须是 JSON 对象', true);
      return false;
    }
    var selection = this.selection;
    if (selection && selection.kind === 'node') {
      if (parsed.id !== selection.id) {
        this.setMessage('代码模式下不能修改节点 id', true);
        return false;
      }
      if (!replaceNodeInGraph(this.graph(), selection.id, parsed)) {
        this.setMessage('节点已不存在', true);
        return false;
      }
      this.doc.dirty = true;
    } else if (selection && selection.kind === 'edge') {
      var graph = this.graph();
      if (!graph.edges || !graph.edges[selection.index]) {
        this.setMessage('边已不存在', true);
        return false;
      }
      graph.edges[selection.index] = parsed;
      this.doc.dirty = true;
    } else {
      try {
        this.doc = new global.FlowV4Model.FlowV4Doc(parsed, { revision: this.doc.revision });
      } catch (error) {
        this.setMessage('文档代码不合法：' + error.message, true);
        return false;
      }
      this.doc.dirty = true;
    }
    // 代码模式直接贴进来的节点/边可能带 `when: null`（#876）；整份文档那条
    // 分支在构造时已归一，这里再跑一次，三条入口一个口径。
    this.doc.normalizeEdges();
    this.setMessage('已应用代码修改');
    return true;
  };

  FlowV4EditorState.prototype.validate = function () {
    var local = validateOf().local(this.doc, { catalog: this.catalog });
    // 后端校验是权威：同一份内容的后端结果直接替代本地提示；文档改过
    // 之后 fingerprint 不匹配，回到本地即时校验，直到下一次后端校验。
    // 请求失败（offline）同样用本地结果，面板另有来源提示。
    var remoteFresh =
      this.validationSource === 'remote' &&
      this.remoteFor &&
      this.remoteFor === this.doc.contentText();
    this.issues = remoteFresh ? (this.remoteIssues || []).slice() : local;
    if (!this.issues.length) {
      this.highlightField = '';
      this.error = false;
    }
    var summary = this.issues.length ? '校验发现 ' + this.issues.length + ' 个问题' : '校验通过';
    if (this.validationSource === 'offline') summary += '（离线：本地规则）';
    this.setMessage(summary);
    return this.issues;
  };

  FlowV4EditorState.prototype.setRemoteIssues = function (issues) {
    this.remoteIssues = (issues || []).slice();
    this.remoteFor = this.doc.contentText();
    this.validationSource = 'remote';
    return this.validate();
  };

  /// 后端校验请求失败：保留本地结果，并让问题面板注明「离线：本地规则」。
  FlowV4EditorState.prototype.setValidationOffline = function () {
    this.remoteIssues = [];
    this.remoteFor = '';
    this.validationSource = 'offline';
    return this.validate();
  };

  /// 没有后端 transport（纯离线/单测）：本地规则就是唯一来源。
  FlowV4EditorState.prototype.setValidationLocal = function () {
    if (this.validationSource === 'local' && !this.remoteFor) return this;
    this.remoteIssues = [];
    this.remoteFor = '';
    this.validationSource = 'local';
    return this.validate();
  };

  function pathTo(doc, nodeId) {
    var trail = [];
    function find(graph, prefix) {
      var nodes = (graph && graph.nodes) || [];
      for (var index = 0; index < nodes.length; index += 1) {
        var node = nodes[index];
        if (node.id === nodeId) {
          trail = prefix;
          return true;
        }
        if (isObject(node.body) && find(node.body, prefix.concat([node.id]))) return true;
      }
      return false;
    }
    find(doc.graph, []);
    return trail;
  }

  FlowV4EditorState.prototype.jumpToIssue = function (index) {
    var issue = this.issues[index];
    if (!issue) return false;
    var located = validateOf().locate(this.doc, issue.path);
    if (located.kind === 'node' && located.nodeId) {
      this.graphPath = pathTo(this.doc, located.nodeId);
      this.selection = { kind: 'node', id: located.nodeId };
      this.highlightField = located.field || '';
      this.setMessage('定位到 ' + located.nodeId + ' / ' + (located.field || issue.code));
      return true;
    }
    if (located.kind === 'edges') {
      var match = /^\/graph\/edges\/(\d+)/.exec(String(issue.path || ''));
      this.selection = match ? { kind: 'edge', index: Number(match[1]) } : null;
      this.highlightField = located.field || '';
      this.setMessage('问题在图上（' + issue.code + '）');
      return true;
    }
    this.selection = null;
    this.highlightField = located.field || '';
    this.setMessage('问题在文档级：' + (issue.detail || issue.code), true);
    return true;
  };

  // ---- 试运行 ------------------------------------------------------------

  FlowV4EditorState.prototype.startRun = function (transport, onUpdate) {
    this.transport = transport || null;
    if (!this.transport || typeof this.transport.start !== 'function') {
      this.setMessage('没有 run transport（P4 接控制面后可用）', true);
      return false;
    }
    var self = this;
    this.running = true;
    this.run = { status: 'running', events: [], activeNode: null, failedNode: null, pause: null };
    this.transport.start(this.doc.toJSON(), {
      onEvent: function (event) {
        self.handleRunEvent(event);
        if (onUpdate) onUpdate();
      },
      onError: function (error) {
        self.running = false;
        self.run.status = 'failed';
        self.run.error = error && error.detail ? error : { detail: String(error || 'run failed') };
        if (onUpdate) onUpdate();
      }
    });
    this.setMessage('已启动 run');
    return true;
  };

  FlowV4EditorState.prototype.stopRun = function () {
    if (this.transport && typeof this.transport.stop === 'function') this.transport.stop();
    this.running = false;
    return this;
  };

  // ---- 暂停 / 提交 / 恢复（P3） -----------------------------------------

  FlowV4EditorState.prototype.runAction = function (name, args) {
    if (!this.transport || typeof this.transport[name] !== 'function') {
      this.setMessage('没有 ' + name + ' transport（P4 接控制面后可用）', true);
      return false;
    }
    try {
      this.transport[name].apply(this.transport, args);
    } catch (error) {
      this.setMessage(String((error && error.message) || error), true);
      return false;
    }
    return true;
  };

  FlowV4EditorState.prototype.submitRun = function (values) {
    var pause = this.run.pause;
    if (!pause || pause.reason !== 'wait_input') {
      this.setMessage('run 没有在等表单', true);
      return false;
    }
    var error = formError(pause.form, values || {});
    if (error) {
      this.setMessage(error, true);
      return false;
    }
    if (!this.runAction('submit', [pause.wait_id, values || {}])) return false;
    this.setMessage('已提交');
    return true;
  };

  FlowV4EditorState.prototype.approveRun = function () {
    var pause = this.run.pause;
    if (!pause || pause.reason !== 'gate') {
      this.setMessage('run 没有在等审批', true);
      return false;
    }
    if (!this.runAction('approve', [pause.wait_id])) return false;
    this.setMessage('已批准');
    return true;
  };

  FlowV4EditorState.prototype.signalRun = function (payload) {
    var pause = this.run.pause;
    if (!pause || pause.reason !== 'wait' || !pause.signal) {
      this.setMessage('run 没有在等信号', true);
      return false;
    }
    if (!this.runAction('signal', [pause.wait_id, payload])) return false;
    this.setMessage('已发送信号');
    return true;
  };

  FlowV4EditorState.prototype.recoverRun = function (node, action, output, note) {
    var pause = this.run.pause;
    if (!pause || pause.reason !== 'interrupted') {
      this.setMessage('run 没有在等恢复裁决', true);
      return false;
    }
    if (action === 'success' && output === undefined) {
      this.setMessage('success 必须带 output', true);
      return false;
    }
    if (!this.runAction('recover', [node, action, output, note])) return false;
    this.setMessage('已记录恢复裁决');
    return true;
  };

  FlowV4EditorState.prototype.cancelRun = function () {
    if (!this.runAction('cancel', [])) return false;
    this.setMessage('已请求取消');
    return true;
  };

  function eventType(event) {
    return event && (event.type || (event.kind && event.kind.type) || event.kind);
  }

  function eventPayload(event) {
    return (event && event.payload) || event || {};
  }

  FlowV4EditorState.prototype.handleRunEvent = function (event) {
    var type = eventType(event);
    var payload = eventPayload(event);
    if (!type) return this;
    this.run.events.push(event);
    if (this.run.events.length > 200) this.run.events.shift();
    if (type === 'run.started' || type === 'run.resumed') {
      this.run.status = 'running';
      this.run.pause = null;
      this.running = true;
    } else if (type === 'run.paused') {
      this.run.status = 'paused';
      this.running = false;
      this.run.activeNode = null;
      this.run.pause = {
        reason: payload.reason || '',
        node: payload.node || null,
        wait_id: payload.wait_id || null,
        form: payload.form || null,
        deadline_ms: payload.deadline_ms === undefined ? null : payload.deadline_ms,
        signal: payload.signal || null,
        child_run: payload.child_run || null,
        child_wait_id: payload.child_wait_id || null
      };
      if (payload.node && this.doc.node(payload.node)) {
        this.graphPath = pathTo(this.doc, payload.node);
      }
      this.setMessage(pauseMessage(this.run.pause));
    } else if (type === 'node.started') {
      this.run.activeNode = payload.node || null;
    } else if (type === 'node.succeeded' || type === 'node.failed') {
      this.run.activeNode = null;
      if (type === 'node.failed') {
        this.run.failedNode = payload.node || null;
        this.graphPath = pathTo(this.doc, this.run.failedNode);
        this.selection = { kind: 'node', id: this.run.failedNode };
        this.setMessage('节点 ' + this.run.failedNode + ' 失败', true);
      }
    } else if (type === 'run.succeeded') {
      this.run.status = 'succeeded';
      this.run.output = payload.output;
      this.run.pause = null;
      this.running = false;
    } else if (type === 'run.failed') {
      this.run.status = 'failed';
      this.run.error = payload.error || { detail: 'run failed' };
      this.run.pause = null;
      this.running = false;
    } else if (type === 'run.cancelled') {
      this.run.status = 'cancelled';
      this.run.pause = null;
      this.running = false;
    }
    return this;
  };

  /// 崩溃恢复里还没裁决的节点：从当前 run 事件流推导；事件流从
  /// `run.paused(interrupted)` 开始时退回暂停事件给的落点。
  FlowV4EditorState.prototype.pendingNodes = function () {
    var started = {};
    var order = [];
    (this.run.events || []).forEach(function (event) {
      var type = eventType(event);
      var payload = eventPayload(event);
      if (!payload || !payload.node) return;
      if (type === 'node.started') {
        if (!started[payload.node]) order.push(payload.node);
        started[payload.node] = true;
      } else if (
        type === 'node.succeeded' ||
        type === 'node.failed' ||
        type === 'node.skipped' ||
        type === 'node.recovered'
      ) {
        started[payload.node] = false;
      }
    });
    var pending = order.filter(function (id) {
      return started[id];
    });
    if (!pending.length && this.run.pause && this.run.pause.node) {
      pending.push(this.run.pause.node);
    }
    return pending;
  };

  function pauseMessage(pause) {
    if (!pause) return '';
    if (pause.reason === 'wait_input') return '等待表单输入';
    if (pause.reason === 'gate') return '等待审批';
    if (pause.reason === 'wait') return pause.signal ? '等待信号 ' + pause.signal : '等待到点';
    if (pause.reason === 'interrupted') return '崩溃恢复：需要裁决 in-flight 节点';
    return 'run 已暂停';
  }

  // ---- 渲染 --------------------------------------------------------------

  FlowV4EditorState.prototype.render = function () {
    return viewOf().render(this);
  };

  global.FlowV4Interaction = {
    FlowV4EditorState: FlowV4EditorState
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
