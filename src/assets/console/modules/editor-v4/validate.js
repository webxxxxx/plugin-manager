// flow/2.0 编辑器的本地校验与后端校验适配（P2-A）。
//
// 本地校验只做“编辑器能在保存前发现”的规则：节点/边 schema、映射类型与
// 必填、图引用与环。规则与 src/flow/validate.rs 的 code/path 对齐，方便
// P2-B 直接按 path 定位；后端 flow validate 仍是权威，remote() 把它的 issue
// 原样带回来。映射校验用 mapping.js，节点字段表用 schema.js。
(function (global) {
  'use strict';

  function schema() {
    return global.FlowV4Schema;
  }

  function mapping() {
    return global.FlowV4Mapping;
  }

  var isObject = global.FlowV4Util.isObject;
  var clone = global.FlowV4Util.clone;
  var issue = global.FlowV4Util.issue;
  var eachNode = global.FlowV4Util.eachNode;

  function docOf(input) {
    if (input && input.doc) return input.doc;
    return input;
  }

  function graphPath(path, nodeId, suffix) {
    return path + '/nodes/' + nodeId + (suffix ? '/' + suffix : '');
  }

  function catalogIndex(catalog) {
    var index = {};
    (catalog || []).forEach(function (row) {
      if (row && typeof row.uses === 'string') index[row.uses] = row;
    });
    return index;
  }

  function literalSchema(value) {
    if (value === null) return { type: 'null' };
    if (Array.isArray(value)) return { type: 'array' };
    if (isObject(value)) return { type: 'object' };
    var type = mapping().literalType(value);
    return { type: type };
  }

  function constSchemas(doc) {
    var properties = {};
    Object.keys((doc && doc.const) || {}).forEach(function (name) {
      properties[name] = literalSchema(doc.const[name]);
    });
    return { type: 'object', properties: properties };
  }

  function paramSchemas(doc) {
    var properties = {};
    var params = (doc && doc.contract && doc.contract.params) || {};
    Object.keys(params).forEach(function (name) {
      var row = params[name] || {};
      properties[name] = row.schema || {};
    });
    return { type: 'object', properties: properties };
  }

  function outputSchemaOf(node, catalog) {
    if (!node) return {};
    if (node.kind === 'task' || node.kind === 'activity') {
      var row = catalog[node.uses];
      return row && row.outputSchema ? row.outputSchema : {};
    }
    return {};
  }

  function allNodeIds(doc) {
    var ids = [];
    eachNode(doc.graph, function (node) {
      ids.push(node.id);
    });
    return ids;
  }

  function nodeRoots(doc, catalog) {
    var properties = {};
    eachNode(doc.graph, function (node) {
      properties[node.id] = {
        type: 'object',
        // 节点暴露 /out 与 /error（失败边/守卫读错误信息）。
        properties: { out: outputSchemaOf(node, catalog), error: {} }
      };
    });
    return { type: 'object', properties: properties };
  }

  function contextFor(doc, catalog, extra) {
    var roots = {
      input: (doc.contract && doc.contract.input) || {},
      params: paramSchemas(doc),
      const: constSchemas(doc),
      nodes: nodeRoots(doc, catalog),
      run_id: { type: 'string' }
    };
    // 额外根的可见性由调用方决定；undefined 表示「不在此作用域」。
    ['reply', 'item', 'index', 'state', 'frame', 'result', 'child'].forEach(function (name) {
      if (extra && extra[name] !== undefined) roots[name] = extra[name];
    });
    return {
      roots: roots,
      nodeIds: allNodeIds(doc),
      path: (extra && extra.path) || ''
    };
  }

  // ---- 节点字段 ----------------------------------------------------------

  function fieldIssues(node, field, path, issues, options) {
    var value = node[field.key];
    var at = path + '/' + field.key;
    if (value === undefined || value === null) {
      if (field.required) {
        issues.push(issue(at, 'flow.schema', '缺少必填字段 ' + field.key));
      }
      return;
    }
    switch (field.type) {
      case 'string':
        if (typeof value !== 'string') {
          issues.push(issue(at, 'flow.schema', field.key + ' 必须是字符串'));
        } else if (field.required && !value.trim()) {
          issues.push(issue(at, 'flow.schema', field.key + ' 不能为空'));
        }
        break;
      case 'uses':
        usesIssues(value, at, issues);
        break;
      case 'integer':
        if (!Number.isInteger(value)) {
          issues.push(issue(at, 'flow.schema', field.key + ' 必须是整数'));
        } else {
          if (field.min !== undefined && value < field.min) {
            issues.push(issue(at, 'flow.schema', field.key + ' 必须 >= ' + field.min));
          }
          if (field.max !== undefined && value > field.max) {
            issues.push(issue(at, 'flow.schema', field.key + ' 必须 <= ' + field.max));
          }
        }
        break;
      case 'number':
        if (typeof value !== 'number' || !Number.isFinite(value)) {
          issues.push(issue(at, 'flow.schema', field.key + ' 必须是数字'));
        }
        break;
      case 'boolean':
        if (typeof value !== 'boolean') {
          issues.push(issue(at, 'flow.schema', field.key + ' 必须是布尔值'));
        }
        break;
      case 'enum':
        if (field.values.indexOf(value) < 0) {
          issues.push(
            issue(at, 'flow.schema', field.key + ' 只能是 ' + field.values.join(' / '))
          );
        }
        break;
      case 'json':
        break;
      case 'object':
        objectIssues(value, field, at, issues, options);
        break;
      case 'mapping':
        mappingIssues(value, field, at, issues, options);
        break;
      case 'join':
        joinIssues(value, at, issues);
        break;
      case 'wait_for':
        waitIssues(value, at, issues);
        break;
      case 'graph':
        graphIssues(value, at, issues, options);
        break;
      default:
        break;
    }
  }

  function usesIssues(value, at, issues) {
    if (typeof value !== 'string') {
      issues.push(issue(at, 'flow.uses', 'uses 必须是字符串'));
      return;
    }
    var parts = value.split('@');
    var major = parts.length > 1 ? parts[parts.length - 1] : '';
    var capability = parts.slice(0, -1).join('@');
    if (!capability || /\s/.test(capability)) {
      issues.push(issue(at, 'flow.uses', 'uses 的能力名不能为空或含空白'));
    }
    if (!/^\d+$/.test(major)) {
      issues.push(issue(at, 'flow.uses', 'uses 的 major 必须是整数'));
    }
  }

  function objectIssues(value, field, at, issues, options) {
    if (isObject(value)) {
      var allowed = {};
      (field.fields || []).forEach(function (child) {
        allowed[child.key] = true;
      });
      if (!field.open && !field.allowUnknown) {
        Object.keys(value).forEach(function (key) {
          if (!allowed[key]) issues.push(issue(at, 'flow.schema', '不认识的字段 ' + key));
        });
      }
      (field.fields || []).forEach(function (child) {
        fieldIssues(value, child, at, issues, options);
      });
      return;
    }
    issues.push(issue(at, 'flow.schema', field.key + ' 必须是对象'));
  }

  function joinIssues(value, at, issues) {
    if (typeof value === 'string') {
      if (['all', 'any', 'best_effort', 'no_failure'].indexOf(value) < 0) {
        issues.push(issue(at, 'flow.schema', '不认识的 join 模式 ' + value));
      }
      return;
    }
    if (isObject(value)) {
      Object.keys(value).forEach(function (key) {
        if (key !== 'mode' && key !== 'n' && key !== 'count') {
          issues.push(issue(at, 'flow.schema', 'join 不认识的字段 ' + key));
        }
      });
      if (typeof value.mode !== 'string') {
        issues.push(issue(at, 'flow.schema', 'join 对象需要 mode'));
        return;
      }
      if (value.mode === 'quorum') {
        if (!Number.isInteger(value.n) || value.n < 1) {
          issues.push(issue(at, 'flow.schema', 'quorum 需要正整数 n'));
        }
      } else if (['all', 'any', 'best_effort', 'no_failure'].indexOf(value.mode) < 0) {
        issues.push(issue(at, 'flow.schema', '不认识的 join 模式 ' + value.mode));
      }
      return;
    }
    issues.push(issue(at, 'flow.schema', 'join 必须是字符串或对象'));
  }

  function waitIssues(value, at, issues) {
    if (!isObject(value)) {
      issues.push(issue(at, 'flow.schema', 'for 必须是对象'));
      return;
    }
    var keys = Object.keys(value);
    if (keys.length !== 1 || (keys[0] !== 'duration_ms' && keys[0] !== 'signal')) {
      issues.push(issue(at, 'flow.schema', 'for 只能是 {duration_ms} 或 {signal}'));
      return;
    }
    if (keys[0] === 'duration_ms' && (!Number.isInteger(value.duration_ms) || value.duration_ms <= 0)) {
      issues.push(issue(at + '/duration_ms', 'flow.wait.duration', 'duration_ms 必须大于 0'));
    }
    if (keys[0] === 'signal' && (typeof value.signal !== 'string' || !value.signal.trim())) {
      issues.push(issue(at + '/signal', 'flow.wait.signal', 'signal 不能为空'));
    }
  }

  function mappingIssues(value, field, at, issues, options) {
    var catalog = options.catalog || {};
    var node = options.node;
    var row = node && (node.kind === 'task' || node.kind === 'activity') ? catalog[node.uses] : null;
    var expected = field.expressionSchema || null;
    var extra = {
      path: at,
      frame: options.frame,
      state: options.state,
      item: options.item,
      index: options.index
    };
    if (!expected && field.key === 'in') expected = row ? row.inputSchema || null : null;
    if (field.key === 'out') {
      if (node && (node.kind === 'task' || node.kind === 'activity')) {
        expected = row ? row.outputSchema || null : null;
        extra.reply = row ? row.outputSchema || {} : {};
      } else if (node && node.kind === 'human') {
        // human 的 out 引用 /reply/<field>，reply 形状就是 form.schema。
        extra.reply = node.form && node.form.schema ? node.form.schema : { type: 'object', properties: {} };
      } else if (node && node.kind === 'subflow') {
        // 子 run 的 reply 形状由子流契约决定，静态校验按 any 放行。
        extra.reply = { type: 'object', properties: {} };
      } else if (node && node.kind === 'recursion') {
        // recursion 的最终结果只在这里可见（引擎的 /result）。
        extra.result = { type: 'object', properties: {} };
      }
    }
    if (node && node.kind === 'recursion') {
      // base/until/next 等控制映射在进入这一轮之后求值，能看到本节点的 frame；
      // `in` 仍是外层 frame。combine 额外能读 /child/out。
      if (['base', 'base_out', 'measure', 'until', 'next', 'combine'].indexOf(field.key) >= 0) {
        extra.frame = recursionFrameSchema(node);
      }
      if (field.key === 'combine') {
        extra.child = { type: 'object', properties: { out: {} } };
      }
    }
    if (node && node.kind === 'region') {
      if (node.mode === 'loop' && ['until', 'next', 'out'].indexOf(field.key) >= 0) {
        extra.state = regionStateSchema(node);
      }
      if (node.mode === 'map' && field.key === 'out') {
        extra.item = {};
        extra.index = { type: 'integer' };
      }
    }
    var context = contextFor(options.doc, catalog, extra);
    mapping().validate(value, expected, context).forEach(function (item) {
      issues.push(item);
    });
  }

  // ---- 图与节点 ----------------------------------------------------------

  /// loop region 的 `/state`：首轮状态是 `region.state` 的字面量形状（引擎首轮
  /// 直接把它当状态，不做求值）。
  function regionStateSchema(node) {
    var properties = {};
    if (isObject(node.state)) {
      Object.keys(node.state).forEach(function (key) {
        properties[key] = literalSchema(node.state[key]);
      });
    }
    return { type: 'object', properties: properties };
  }

  /// recursion body 里的 /frame/input 来自 in 的初值与 next 的键；初值能给出
  /// 具体类型，next 才出现的键按 any 处理。
  /// recursion body 里的 /frame/input 来自 in 的初值与 next 的键；初值能给出
  /// 具体类型，next 才出现的键按 any 处理。表达式初值不猜类型（按 any）。
  function frameValueSchema(value) {
    if (isObject(value) && Object.keys(value).some(function (key) {
      return key.charAt(0) === '$';
    })) {
      return {};
    }
    return literalSchema(value);
  }

  function recursionFrameSchema(node) {
    var properties = {};
    Object.keys(isObject(node.in) ? node.in : {}).forEach(function (key) {
      properties[key] = frameValueSchema(node.in[key]);
    });
    Object.keys(isObject(node.next) ? node.next : {}).forEach(function (key) {
      if (properties[key] === undefined) properties[key] = {};
    });
    return {
      type: 'object',
      properties: {
        input: { type: 'object', properties: properties },
        depth: { type: 'integer' },
        output: {},
        measure: {}
      }
    };
  }

  function graphIssues(graph, path, issues, options) {
    // 进入 recursion 的 body 时建立 frame 作用域；region body 沿用外层 frame。
    if (options.node && options.node.kind === 'recursion') {
      options = Object.assign({}, options, { frame: recursionFrameSchema(options.node) });
    }
    // region body 的额外求值作用域：loop 看 /state，map 看 /item、/index。
    if (options.node && options.node.kind === 'region') {
      if (options.node.mode === 'map') {
        options = Object.assign({}, options, { item: {}, index: { type: 'integer' } });
      } else if (options.node.mode === 'loop') {
        options = Object.assign({}, options, { state: regionStateSchema(options.node) });
      }
    }
    if (!isObject(graph)) {
      issues.push(issue(path, 'flow.graph', 'graph 必须是对象'));
      return;
    }
    if (!Array.isArray(graph.nodes) || !Array.isArray(graph.edges || [])) {
      issues.push(issue(path, 'flow.schema', 'graph.nodes/edges 必须是数组'));
      return;
    }
    var nodes = graph.nodes || [];
    var edges = graph.edges || [];
    if (!nodes.length) {
      issues.push(issue(path + '/nodes', 'flow.graph.empty', 'graph 至少需要一个节点'));
    }
    var byId = {};
    options.ids = options.ids || {};
    nodes.forEach(function (node) {
      if (!node || typeof node.id !== 'string' || !node.id.trim()) {
        issues.push(issue(path + '/nodes', 'flow.node.id', '节点 id 不能为空'));
      } else if (byId[node.id] || options.ids[node.id]) {
        issues.push(issue(graphPath(path, node.id), 'flow.node.duplicate', '节点 id ' + node.id + ' 重复'));
      } else {
        byId[node.id] = node;
        options.ids[node.id] = true;
      }
    });
    // 指针可见域（#875）：本图 + 祖先图，往下传给 body。之前把「已见过的
    // 全部 id」当可见域，兄弟分支 body 里的节点会误通过校验。
    var scope = Object.assign({}, options.scope || {}, byId);
    var nodeOptions = Object.assign({}, options, { scope: scope });
    nodes.forEach(function (node) {
      if (!node || typeof node.id !== 'string') return;
      nodeIssues(node, graphPath(path, node.id), issues, nodeOptions);
    });
    // 表达式指针必须指向可见的节点（#872）：改名后残留的 `/nodes/old/...`
    // 不能悄悄通过校验。
    nodes.forEach(function (node) {
      if (!node || typeof node.id !== 'string') return;
      // 容器节点自己的 `until`/`next`/`in` 可以引用它 body 里的节点，所以
      // 可见集还要并上自己 body 的 id（#872）。
      var visible = Object.assign({}, scope, nestedIds(node));
      pointerIssues(node, graphPath(path, node.id), visible, issues);
    });
    edges.forEach(function (edge) {
      edgeIssues(edge, path, byId, issues, options || {});
    });
    selfEdgeIssues(nodes, edges, path, byId, issues);
    if (hasCycle(nodes, edges)) {
      issues.push(issue(path + '/edges', 'flow.edge.cycle', '图内存在环；只有 recursion 的 self-edge 允许'));
    }
  }

  /// 容器节点 body 里的全部节点 id（含多层 body），供指针可见性判断。
  /// 遍历用共享的 `eachNode`（#875）。
  function nestedIds(node) {
    var ids = {};
    eachNode(node.body, function (each) {
      if (isObject(each) && typeof each.id === 'string') ids[each.id] = true;
    });
    return ids;
  }

  /// 真正的指针位置（#887）：`$from` / `$exists` 的操作数，嵌在 `$if` /
  /// `$default` 等算子分支里也算。普通字符串常量、`uses` 等即使以 `/nodes/`
  /// 开头也不是指针，不能报悬空。
  var POINTER_OPERATORS = ['$from', '$exists'];

  /// 递归找真正的指针位置，指向不可见的节点就报错。
  /// `body` 由各自的 graphIssues 负责（#875）。
  function pointerIssues(value, at, visible, issues) {
    (function walk(item) {
      if (Array.isArray(item)) {
        item.forEach(walk);
        return;
      }
      if (!isObject(item)) return;
      Object.keys(item).forEach(function (key) {
        if (key === 'body') return;
        var operand = item[key];
        if (POINTER_OPERATORS.indexOf(key) >= 0) {
          if (typeof operand === 'string') checkNodePointer(operand, at, visible, issues);
          return;
        }
        walk(operand);
      });
    })(value);
  }

  function checkNodePointer(pointer, at, visible, issues) {
    var match = /^\/nodes\/([^\/]+)/.exec(pointer);
    if (match && !visible[match[1]]) {
      issues.push(issue(at, 'flow.pointer', '表达式引用不存在的节点 ' + match[1]));
    }
  }

  function nodeIssues(node, at, issues, options) {
    if (!node || typeof node.kind !== 'string') {
      issues.push(issue(at, 'flow.schema', '节点需要 kind'));
      return;
    }
    if (schema().NODE_KINDS.indexOf(node.kind) < 0) {
      issues.push(issue(at, 'flow.schema', '不认识的节点 kind ' + node.kind));
      return;
    }
    var fields = schema().fieldsOf(node.kind);
    var allowed = { kind: true };
    fields.forEach(function (field) {
      allowed[field.key] = true;
    });
    Object.keys(node).forEach(function (key) {
      if (!allowed[key]) issues.push(issue(at, 'flow.schema', '节点不认识的字段 ' + key));
    });
    fields.forEach(function (field) {
      var fieldOptions = {
        doc: options.doc,
        catalog: options.catalog,
        // 定义范围的已用 id（查重）与祖先/本图的指针可见域分开传（#875）。
        ids: options.ids,
        scope: options.scope,
        node: node,
        frame: options.frame,
        // 外层 region body 的 /state、/item、/index（嵌套时逐层继承）。
        state: options.state,
        item: options.item,
        index: options.index
      };
      fieldIssues(node, field, at, issues, fieldOptions);
    });
    semanticIssues(node, at, issues, options);
    if (node.kind === 'task') policyIssues(node.policy, at + '/policy', issues);
    if (node.kind === 'activity') activityPolicyIssues(node.policy, at + '/policy', issues);
  }

  function policyIssues(policy, at, issues) {
    if (!isObject(policy)) return;
    if (policy.gate === true && policy.stream !== undefined) {
      issues.push(issue(at, 'flow.policy.gate_stream', 'gate 与 stream 不能同时声明'));
    }
    if (policy.cache !== undefined && policy.stream !== undefined) {
      issues.push(issue(at, 'flow.policy.cache_stream', 'cache 与 stream 不能同时声明'));
    }
    if (policy.stream !== undefined) streamIssues(policy.stream, at + '/stream', issues);
  }

  // 与后端 validate_activity 同一组 code/path；cache/gate/stream 由策略
  // 语义拒绝，而不是当成 schema 不认识的字段。
  function activityPolicyIssues(policy, at, issues) {
    if (!isObject(policy)) return;
    if (policy.cache !== undefined && policy.cache !== null) {
      issues.push(issue(at + '/cache', 'flow.activity.policy', 'activity 不支持 cache'));
    }
    if (policy.gate === true) {
      issues.push(issue(at + '/gate', 'flow.activity.policy', 'activity 不支持 gate'));
    }
    if (policy.stream !== undefined && policy.stream !== null) {
      issues.push(issue(at + '/stream', 'flow.activity.policy', 'activity 不支持 stream'));
    }
    if (policy.timeout_secs === 0) {
      issues.push(
        issue(at + '/timeout_secs', 'flow.activity.policy', 'activity 的 timeout_secs 必须大于 0')
      );
    }
    if (isObject(policy.retry) && policy.retry.attempts === 0) {
      issues.push(
        issue(at + '/retry/attempts', 'flow.activity.policy', 'activity 的 retry.attempts 至少为 1')
      );
    }
  }

  function streamIssues(stream, at, issues) {
    if (!isObject(stream)) return;
    var allowed = { mode: true, max_events: true, max_bytes: true, fold: true };
    Object.keys(stream).forEach(function (key) {
      if (!allowed[key]) issues.push(issue(at, 'flow.policy.stream', 'stream 不认识的字段 ' + key));
    });
    var mode = stream.mode === undefined ? 'collect' : stream.mode;
    if (mode !== 'collect' && mode !== 'fold') {
      issues.push(issue(at + '/mode', 'flow.policy.stream', 'stream.mode 只能是 collect/fold'));
      return;
    }
    if (mode === 'collect') {
      if (stream.fold !== undefined) {
        issues.push(issue(at, 'flow.policy.stream', 'collect 不接受 fold'));
      }
      if (stream.max_events !== undefined && (!Number.isInteger(stream.max_events) || stream.max_events < 1 || stream.max_events > 65536)) {
        issues.push(issue(at + '/max_events', 'flow.policy.stream', 'max_events 必须在 1..=65536'));
      }
      if (stream.max_bytes !== undefined && (!Number.isInteger(stream.max_bytes) || stream.max_bytes < 1 || stream.max_bytes > 1048576)) {
        issues.push(issue(at + '/max_bytes', 'flow.policy.stream', 'max_bytes 必须在 1..=1048576'));
      }
      return;
    }
    if (stream.max_events !== undefined || stream.max_bytes !== undefined) {
      issues.push(issue(at, 'flow.policy.stream', 'fold 不接受 max_events / max_bytes'));
    }
    if (!isObject(stream.fold)) {
      issues.push(issue(at + '/fold', 'flow.policy.stream', 'mode: fold 需要 fold.acc 与 fold.chunk'));
      return;
    }
    Object.keys(stream.fold).forEach(function (key) {
      if (key !== 'acc' && key !== 'chunk') {
        issues.push(issue(at + '/fold', 'flow.policy.stream', 'fold 不认识的字段 ' + key));
      }
    });
    if (stream.fold.acc === undefined || stream.fold.chunk === undefined) {
      issues.push(issue(at + '/fold', 'flow.policy.stream', 'fold 需要 acc 与 chunk'));
    }
  }

  function semanticIssues(node, at, issues, options) {
    if (node.kind === 'value' && node.out !== undefined && !isObject(node.out)) {
      issues.push(issue(at + '/out', 'flow.value.out', 'value.out 必须是对象映射'));
    }
    if (node.kind === 'region') {
      var nestedActivity = firstActivity(node.body);
      if (nestedActivity) {
        issues.push(
          issue(
            at + '/body',
            'flow.activity.region',
            'activity 节点 ' + nestedActivity + ' 不能在 region body 中；首期只支持根 run 顶层平铺图'
          )
        );
      }
      if (node.mode === 'map' && node.over === undefined) {
        issues.push(issue(at + '/over', 'flow.region.over', 'map 模式需要 over'));
      }
      if (node.mode === 'loop' && node.until === undefined) {
        issues.push(issue(at + '/until', 'flow.region.until', 'loop 模式需要 until'));
      }
    }
    if (node.kind === 'subflow' && typeof node.flow !== 'string') {
      issues.push(issue(at + '/flow', 'flow.subflow.flow', 'subflow.flow 不能为空'));
    }
    if (node.kind === 'recursion') {
      if (!isObject(node.body) || !(node.body.nodes || []).length) {
        issues.push(issue(at + '/body', 'flow.recursion.body', 'recursion.body 不能为空'));
      }
      if (node.mode === 'iterate' && node.max === undefined && node.until === undefined) {
        issues.push(issue(at, 'flow.recursion.bound', 'iterate 递归需要 max 或 until'));
      }
      if (node.mode === 'recurse') {
        ['base', 'next', 'combine', 'measure'].forEach(function (field) {
          if (node[field] === undefined) {
            issues.push(issue(at + '/' + field, 'flow.recursion.shape', 'recurse 递归需要 ' + field));
          }
        });
      }
    }
    if (node.kind === 'human') {
      if (!isObject(node.form) || !isObject(node.form.schema)) {
        issues.push(issue(at + '/form/schema', 'flow.human.form', 'form.schema 必须是 JSON Schema 对象'));
      }
      if (node.display !== undefined && !isObject(node.display)) {
        issues.push(issue(at + '/display', 'flow.human.display', 'display 必须是对象映射'));
      } else if (isObject(node.display)) {
        Object.keys(node.display).forEach(function (key) {
          if (!String(key).trim()) {
            issues.push(issue(at + '/display', 'flow.human.display', '展示字段名不能为空'));
          }
        });
      }
      if (node.timeout_secs === 0) {
        issues.push(issue(at + '/timeout_secs', 'flow.human.timeout', 'timeout_secs 必须大于 0'));
      }
      if (node.on_timeout !== undefined && node.on_timeout !== 'fail' && node.on_timeout !== 'cancel') {
        issues.push(issue(at + '/on_timeout', 'flow.human.timeout', 'on_timeout 只能是 fail 或 cancel'));
      }
    }
    if (node.kind === 'opaque') {
      if (!isObject(node.origin) || !String(node.origin.format || '').trim() || !String(node.origin.type || '').trim()) {
        issues.push(issue(at + '/origin', 'flow.opaque.origin', 'opaque 节点需要 origin.format 与 origin.type'));
      }
    }
  }

  function firstActivity(graph) {
    var found = null;
    eachNode(graph, function (node) {
      if (!found && node && node.kind === 'activity' && typeof node.id === 'string') found = node.id;
    });
    return found;
  }

  function edgeIssues(edge, path, byId, issues, options) {
    if (!edge || typeof edge.from !== 'string' || typeof edge.to !== 'string') {
      issues.push(issue(path + '/edges', 'flow.schema', '边需要 from/to 字符串'));
      return;
    }
    var at = path + '/edges';
    var allowed = {};
    schema().EDGE_FIELDS.forEach(function (field) {
      allowed[field.key] = true;
    });
    Object.keys(edge).forEach(function (key) {
      if (!allowed[key]) issues.push(issue(at, 'flow.schema', '边不认识的字段 ' + key));
    });
    if (!byId[edge.from]) {
      issues.push(issue(at, 'flow.edge.from', '边引用不存在的源节点 ' + edge.from));
      return;
    }
    if (!byId[edge.to]) {
      issues.push(issue(at, 'flow.edge.to', '边引用不存在的目标节点 ' + edge.to));
      return;
    }
    var target = byId[edge.to];
    var join = target.join === undefined ? 'all' : target.join;
    var joinMode = isObject(join) ? join.mode : join;
    var on = edge.on === undefined ? 'success' : edge.on;
    if (joinMode === 'all' && on !== 'success') {
      issues.push(issue(at, 'flow.join.edge', 'join=all 不能接 on=' + on + ' 的边'));
    }
    if (joinMode === 'no_failure' && on === 'failure') {
      issues.push(issue(at, 'flow.join.edge', 'join=no_failure 不能接 failure 边'));
    }
    if (edge.on !== undefined && ['success', 'failure', 'skipped', 'settled'].indexOf(edge.on) < 0) {
      issues.push(issue(at, 'flow.schema', '不认识的 on 条件 ' + JSON.stringify(edge.on)));
    }
    if (edge.port !== undefined && edge.port !== null && (typeof edge.port !== 'string' || !edge.port.trim())) {
      issues.push(issue(at, 'flow.edge.port', 'port 不能为空字符串'));
    }
    // `when`/`port` 是 JSON `null` 时按「未设置」校验（#876）：后端 IR 是
    // `Option<Value>` / `Option<String>`，`null` 就是 `None`，这里不能报错。
    if (edge.when !== undefined && edge.when !== null) {
      if (typeof edge.when === 'boolean') {
        // 布尔常量合法。
      } else if (isObject(edge.when)) {
        // self-edge 的 when 在这一轮 frame 里求值；普通边用所在图的 frame。
        var whenExtra = { path: at + '/when' };
        if (options.frame !== undefined) whenExtra.frame = options.frame;
        if (edge.from === edge.to && byId[edge.to] && byId[edge.to].kind === 'recursion') {
          whenExtra.frame = recursionFrameSchema(byId[edge.to]);
        }
        var context = contextFor(options.doc || { contract: {}, graph: { nodes: [] } }, options.catalog || {}, whenExtra);
        var inferred = mapping().infer(edge.when, context);
        inferred.issues.forEach(function (item) {
          issues.push(item);
        });
        if (!mapping().compatible(inferred.type, 'boolean')) {
          issues.push(issue(at + '/when', 'flow.edge.when', 'when 必须是布尔表达式'));
        }
      } else {
        issues.push(issue(at, 'flow.edge.when', 'when 必须是表达式对象或布尔值'));
      }
    }
  }

  function selfEdgeIssues(nodes, edges, path, byId, issues) {
    var self = {};
    edges.forEach(function (edge) {
      if (!edge || edge.from !== edge.to) return;
      self[edge.to] = (self[edge.to] || 0) + 1;
    });
    nodes.forEach(function (node) {
      if (!node || typeof node.id !== 'string') return;
      var count = self[node.id] || 0;
      if (node.kind === 'recursion') {
        if (count !== 1) {
          issues.push(
            issue(
              graphPath(path, node.id),
              'flow.recursion.self_edge',
              'recursion 节点 ' + node.id + ' 必须恰好有一条 self-edge（现在 ' + count + ' 条）'
            )
          );
        }
      } else if (count > 0) {
        issues.push(
          issue(graphPath(path, node.id), 'flow.edge.self', '只有 recursion 节点允许 self-edge')
        );
      }
    });
  }

  function hasCycle(nodes, edges) {
    var indegree = {};
    var outgoing = {};
    var ids = {};
    nodes.forEach(function (node) {
      if (!node || typeof node.id !== 'string') return;
      ids[node.id] = true;
      indegree[node.id] = 0;
    });
    edges.forEach(function (edge) {
      if (!edge || edge.from === edge.to) return;
      if (!ids[edge.from] || !ids[edge.to]) return;
      indegree[edge.to] += 1;
      (outgoing[edge.from] = outgoing[edge.from] || []).push(edge.to);
    });
    var ready = Object.keys(indegree).filter(function (id) {
      return indegree[id] === 0;
    });
    var seen = 0;
    while (ready.length) {
      var id = ready.shift();
      seen += 1;
      (outgoing[id] || []).forEach(function (child) {
        indegree[child] -= 1;
        if (indegree[child] === 0) ready.push(child);
      });
    }
    return seen !== Object.keys(indegree).length;
  }

  function layoutIssues(doc, issues) {
    // layout 可以缺省或显式 null（样例 aggregate-part 就是 null）；两者都
    // 表示还没存布局，不是非法结构。
    if (doc.layout === undefined || doc.layout === null) return;
    if (!isObject(doc.layout)) {
      issues.push(issue('/layout', 'editor.layout', 'layout 必须是对象'));
      return;
    }
    if (doc.layout.schema !== 1) {
      issues.push(issue('/layout/schema', 'editor.layout', 'layout.schema 必须是 1'));
    }
    if (!isObject(doc.layout.positions)) {
      issues.push(issue('/layout/positions', 'editor.layout', 'layout.positions 必须是对象'));
      return;
    }
    Object.keys(doc.layout.positions).forEach(function (id) {
      var position = doc.layout.positions[id];
      if (!isObject(position) || typeof position.x !== 'number' || typeof position.y !== 'number') {
        issues.push(issue('/layout/positions/' + id, 'editor.layout', '节点位置需要数字 x/y'));
      }
    });
  }

  // ---- 入口 --------------------------------------------------------------

  function local(input, options) {
    var doc = docOf(input);
    options = Object.assign({}, options || {});
    options.doc = doc;
    options.catalog = catalogIndex(options.catalog);
    var issues = [];
    if (!doc || typeof doc !== 'object') return [issue('$', 'flow.schema', '文档必须是对象')];
    if (doc.ir !== 'flow/2.0') {
      issues.push(issue('/ir', 'flow.ir', '只支持 flow/2.0，收到 ' + JSON.stringify(doc.ir)));
    }
    if (typeof doc.id !== 'string' || !doc.id.trim()) {
      issues.push(issue('/id', 'flow.id', 'id 不能为空'));
    }
    if (typeof doc.version !== 'string' || !doc.version.trim()) {
      issues.push(issue('/version', 'flow.version', 'version 不能为空'));
    }
    if (!isObject(doc.contract)) issues.push(issue('/contract', 'flow.schema', 'contract 必须是对象'));
    if (!isObject(doc.interface)) issues.push(issue('/interface', 'flow.schema', 'interface 必须是对象'));
    if (doc.extensions !== undefined && !isObject(doc.extensions)) {
      issues.push(issue('/extensions', 'flow.schema', 'extensions 必须是对象'));
    }
    if (doc.const !== undefined && !isObject(doc.const)) {
      issues.push(issue('/const', 'flow.schema', 'const 必须是对象'));
    }
    if (doc.requires !== undefined && !Array.isArray(doc.requires)) {
      issues.push(issue('/requires', 'flow.schema', 'requires 必须是数组'));
    }
    if (doc.meta !== undefined && !isObject(doc.meta)) {
      issues.push(issue('/meta', 'flow.schema', 'meta 必须是对象'));
    }
    if (!isObject(doc.graph)) {
      issues.push(issue('/graph', 'flow.schema', 'graph 必须是对象'));
      return issues;
    }
    graphIssues(doc.graph, '/graph', issues, options);
    if (!Array.isArray(doc.graph.nodes)) return issues;
    if (isObject(doc.interface) && isObject(doc.interface.capability)) {
      var entry = doc.interface.capability.entry;
      var output = doc.interface.capability.output;
      var nodeIds = {};
      (doc.graph.nodes || []).forEach(function (node) {
        nodeIds[node.id] = true;
      });
      if (!nodeIds[entry]) {
        issues.push(issue('/interface/capability/entry', 'flow.entry', '入口节点 ' + entry + ' 不存在'));
      }
      if (output !== undefined && !nodeIds[output]) {
        issues.push(issue('/interface/capability/output', 'flow.entry', '入口输出节点 ' + output + ' 不存在'));
      }
    }
    layoutIssues(doc, issues);
    return issues;
  }

  function normalizeRemote(raw) {
    if (!raw) return [];
    var list = Array.isArray(raw) ? raw : raw.issues || raw.errors || [];
    return list.map(function (item) {
      return {
        path: String(item.path || item.field || ''),
        code: String(item.code || 'flow.remote'),
        detail: String(item.detail || item.message || '')
      };
    });
  }

  // 把后端 validate 的结果带回编辑器；transport 由 P4 注入（HTTP），
  // 测试里是普通函数。同步返回值也接受，统一包成 Promise。
  function remote(input, transport) {
    var doc = docOf(input);
    return Promise.resolve(transport(clone(doc))).then(normalizeRemote);
  }

  // path → 编辑器定位：节点/边/文档。
  function locate(input, path) {
    var doc = docOf(input);
    var text = String(path || '');
    if (/\/nodes\//.test(text)) {
      var parts = text.split('/');
      var id = null;
      var field = [];
      for (var index = 0; index < parts.length; index += 1) {
        if (parts[index] === 'nodes' && parts[index + 1]) {
          id = parts[index + 1];
          field = parts.slice(index + 2);
        }
      }
      var node = null;
      if (id && doc && doc.graph) {
        (function find(graph) {
          (graph.nodes || []).forEach(function (item) {
            if (item.id === id) node = item;
            if (!node && item.body) find(item.body);
          });
        })(doc.graph);
      }
      return { kind: 'node', nodeId: id, field: field.join('/'), node: node };
    }
    if (/^\/graph\/edges/.test(text)) return { kind: 'edges', field: text };
    return { kind: 'doc', field: text };
  }

  global.FlowV4Validate = {
    local: local,
    remote: remote,
    normalizeRemote: normalizeRemote,
    locate: locate
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
