// 编辑器纯逻辑层（#626）：FlowDoc 操作栈 + buildView 投影。
//
// 这个文件不碰 DOM，可以被 `tools/check-flow-model.mjs` 在 Node 里直接执行。
// layout 是 flow 定义顶层的展示字段（`definition.layout`），不是 `flow` 段的一部分：
// `flow` 段是 checkpoint 的 binding，节点位置变化不应让它失效。
(function (global) {
  'use strict';

  function isObject(value) {
    return !!value && typeof value === 'object' && !Array.isArray(value);
  }

  function clone(value) {
    return value === undefined ? undefined : JSON.parse(JSON.stringify(value));
  }

  function round(value) {
    return Math.round(Number(value) || 0);
  }

  function refStep(path) {
    var match = /^\/steps\/([^/]+)(\/|$)/.exec(String(path || ''));
    return match ? match[1] : null;
  }

  function walkRefs(node, at, root, out) {
    if (node === null || node === undefined || typeof node !== 'object') return;
    if (typeof node.$from === 'string') {
      out.push({ path: node.$from, at: at, root: root });
      return;
    }
    Object.keys(node).forEach(function (key) {
      walkRefs(node[key], at.concat([key]), root, out);
    });
  }

  function stepRefs(step) {
    var refs = [];
    walkRefs(step.input || {}, [], 'input', refs);
    walkRefs(step.output || {}, [], 'output', refs);
    if (step.when !== undefined) walkRefs(step.when, ['when'], 'when', refs);
    if (step.loop) {
      walkRefs(step.loop.over, ['loop', 'over'], 'loop', refs);
      walkRefs(step.loop.filter, ['loop', 'filter'], 'loop', refs);
    }
    if (step.repeat) walkRefs(step.repeat.until, ['repeat', 'until'], 'repeat', refs);
    return refs;
  }

  function targetIndex(targets) {
    var index = {};
    (targets || []).forEach(function (row) {
      index[row.service + '.' + row.capability] = row;
    });
    return index;
  }

  function rowFor(index, target) {
    if (typeof target !== 'string') return null;
    return index[target] || null;
  }

  function portsFromSchema(schema, wholeKey) {
    var props = schema && schema.properties;
    if (!props || !Object.keys(props).length) {
      return [{ key: wholeKey, whole: true, opaque: true }];
    }
    var required = (schema && schema.required) || [];
    return Object.keys(props).map(function (key) {
      return {
        key: key,
        whole: false,
        type: (props[key] && props[key].type) || 'value',
        required: required.indexOf(key) >= 0,
        opaque: false
      };
    });
  }

  function inputPorts(step, row) {
    return portsFromSchema(row && row.inputSchema, 'input');
  }

  function outputPorts(step, row) {
    if (step.stream) {
      return [{ key: 'output', whole: true, opaque: false, note: 'stream' }];
    }
    var mapping = step.output;
    if (isObject(mapping) && typeof mapping.$from !== 'string') {
      var keys = Object.keys(mapping);
      if (keys.length) {
        return keys.map(function (key) {
          return { key: key, whole: false, opaque: false, mapped: true };
        });
      }
    }
    return portsFromSchema(row && row.outputSchema, 'output');
  }

  function layoutOf(definition) {
    var layout = isObject(definition && definition.layout) ? definition.layout : {};
    var positions = isObject(layout.positions) ? layout.positions : {};
    return {
      schema: 1,
      positions: positions,
      // 缺失的 end 必须是 undefined，不能是 null：服务端把可选字段的 null 当
      // 非法点（`end?: {x,y}`），JSON.stringify 会省略 undefined。
      end: isObject(layout.end) ? layout.end : undefined
    };
  }

  function defaultPositions(steps) {
    var byId = {};
    steps.forEach(function (step) { byId[step.id] = step; });
    var memo = {};
    function depth(id, seen) {
      if (memo[id] !== undefined) return memo[id];
      seen = seen || {};
      if (seen[id]) return 0;
      seen[id] = true;
      var step = byId[id];
      var value = 0;
      ((step && step.needs) || []).forEach(function (need) {
        if (byId[need]) value = Math.max(value, depth(need, seen) + 1);
      });
      memo[id] = value;
      return value;
    }
    var rows = {};
    var out = {};
    steps.forEach(function (step) {
      var column = depth(step.id);
      var row = rows[column] || 0;
      rows[column] = row + 1;
      out[step.id] = { x: 16 + column * 300, y: 96 + row * 154 };
    });
    return out;
  }

  /// Build the read-only projection: nodes, ports, edges from **all** refs,
  /// entry/sinks, layout. `targets` is `flow.targets` rows (or []).
  function buildView(definition, targets) {
    var flow = (definition && definition.flow) || {};
    var steps = Array.isArray(flow.steps) ? flow.steps : [];
    var index = targetIndex(targets);
    var byId = {};
    steps.forEach(function (step) { byId[step.id] = step; });
    var layout = layoutOf(definition);
    var defaults = defaultPositions(steps);
    var issues = [];

    var nodes = steps.map(function (step) {
      var row = rowFor(index, step.target);
      return {
        id: step.id,
        target: step.target || null,
        isValue: !step.target,
        kind: row
          ? (String(row.service) === 'mcp' || String(row.service).indexOf('mcp-') === 0
            ? 'mcp'
            : (row.kind || 'builtin'))
          : (step.target ? 'unknown' : 'value'),
        position: layout.positions[step.id] || defaults[step.id] || { x: 16, y: 96 },
        input: inputPorts(step, row),
        output: outputPorts(step, row),
        needs: (step.needs || []).slice()
      };
    });

    var edges = [];
    var edgeIndex = {};
    function addEdge(from, to, kind, refs) {
      var key = from + '\u0000' + to;
      var edge = edgeIndex[key];
      if (edge) {
        edge.refs = edge.refs.concat(refs);
        if (kind === 'ref') edge.kind = 'ref';
        return;
      }
      edge = { from: from, to: to, kind: kind, refs: refs.slice() };
      edgeIndex[key] = edge;
      edges.push(edge);
    }

    steps.forEach(function (step) {
      var refs = stepRefs(step);
      var byFrom = {};
      refs.forEach(function (ref) {
        var id = refStep(ref.path);
        if (!id) return;
        if (!byId[id]) {
          issues.push({
            step: step.id,
            code: 'ref.missing',
            detail: 'step "' + step.id + '" references missing step "' + id + '"'
          });
          return;
        }
        (byFrom[id] = byFrom[id] || []).push(ref);
      });
      Object.keys(byFrom).forEach(function (from) {
        addEdge(from, step.id, 'ref', byFrom[from]);
      });
      (step.needs || []).forEach(function (need) {
        if (byId[need] && !byFrom[need]) addEdge(need, step.id, 'needs', []);
      });
    });

    var entry = flow.capability && typeof flow.capability.output === 'string'
      ? flow.capability.output
      : null;
    var sinks = steps.filter(function (step) {
      return !steps.some(function (other) {
        return (other.needs || []).indexOf(step.id) >= 0;
      });
    }).map(function (step) { return step.id; });

    return { nodes: nodes, edges: edges, entry: entry, sinks: sinks, layout: layout, defaults: defaults, issues: issues };
  }

  function FlowDoc(definition, revision) {
    this.definition = clone(definition || {
      schema: 1,
      id: '',
      version: '0.1.0',
      desc: '',
      flow: { steps: [] }
    });
    this.revision = revision || '';
    this.undoStack = [];
    this.redoStack = [];
    this.dirty = false;
  }

  FlowDoc.prototype._snapshot = function () {
    return clone(this.definition);
  };

  FlowDoc.prototype._commit = function (mutate) {
    var before = this._snapshot();
    var result = mutate(this.definition);
    this.undoStack.push(before);
    if (this.undoStack.length > 100) this.undoStack.shift();
    this.redoStack = [];
    this.dirty = true;
    return result;
  };

  FlowDoc.prototype.undo = function () {
    if (!this.undoStack.length) return false;
    this.redoStack.push(this._snapshot());
    this.definition = this.undoStack.pop();
    this.dirty = true;
    return true;
  };

  FlowDoc.prototype.redo = function () {
    if (!this.redoStack.length) return false;
    this.undoStack.push(this._snapshot());
    this.definition = this.redoStack.pop();
    this.dirty = true;
    return true;
  };

  FlowDoc.prototype.steps = function () {
    return ((this.definition.flow || {}).steps) || [];
  };

  FlowDoc.prototype.step = function (id) {
    var steps = this.steps();
    for (var i = 0; i < steps.length; i += 1) if (steps[i].id === id) return steps[i];
    return null;
  };

  FlowDoc.prototype.ensureLayout = function (definition) {
    var def = definition || this.definition;
    var layout = layoutOf(def);
    def.layout = { schema: 1, positions: layout.positions };
    if (layout.end) def.layout.end = layout.end;
    return def.layout;
  };

  FlowDoc.prototype.move = function (id, x, y) {
    var self = this;
    return this._commit(function (def) {
      self.ensureLayout(def).positions[id] = { x: round(x), y: round(y) };
      return { x: round(x), y: round(y) };
    });
  };

  FlowDoc.prototype.addStep = function (step) {
    var self = this;
    return this._commit(function (def) {
      def.flow = def.flow || {};
      def.flow.steps = def.flow.steps || [];
      def.flow.steps.push(clone(step));
      var layout = self.ensureLayout(def);
      if (!layout.positions[step.id]) {
        var defaults = defaultPositions(def.flow.steps);
        layout.positions[step.id] = defaults[step.id] || { x: 16, y: 96 };
      }
      return step.id;
    });
  };

  FlowDoc.prototype.removeStep = function (id) {
    return this._commit(function (def) {
      var flow = def.flow || {};
      flow.steps = (flow.steps || []).filter(function (step) { return step.id !== id; });
      var drop = function (node) {
        if (!node || typeof node !== 'object') return node;
        if (typeof node.$from === 'string') {
          return refStep(node.$from) === id ? undefined : node;
        }
        Object.keys(node).forEach(function (key) {
          var next = drop(node[key]);
          if (next === undefined) delete node[key];
          else node[key] = next;
        });
        return node;
      };
      flow.steps.forEach(function (step) {
        step.needs = (step.needs || []).filter(function (need) { return need !== id; });
        step.input = drop(step.input || {}) || {};
        if (step.output) {
          var nextOutput = drop(step.output);
          if (nextOutput === undefined) delete step.output;
          else step.output = nextOutput;
        }
        if (step.when !== undefined) {
          var nextWhen = drop(step.when);
          if (nextWhen === undefined) delete step.when;
          else step.when = nextWhen;
        }
        if (step.loop) {
          var nextLoop = drop(step.loop);
          if (nextLoop === undefined || !nextLoop.over) delete step.loop;
          else step.loop = nextLoop;
        }
        if (step.repeat) {
          var nextRepeat = drop(step.repeat);
          if (nextRepeat === undefined || !nextRepeat.until) delete step.repeat;
          else step.repeat = nextRepeat;
        }
      });
      if (flow.capability && flow.capability.output === id) delete flow.capability.output;
      ['on_complete', 'on_error'].forEach(function (name) {
        var notify = flow[name];
        if (!notify || !isObject(notify.input)) return;
        notify.input = drop(notify.input);
        if (notify.input && typeof notify.input === 'object' && !Object.keys(notify.input).length) delete notify.input;
      });
      var layout = layoutOf(def);
      delete layout.positions[id];
      def.layout = { schema: 1, positions: layout.positions };
      if (layout.end) def.layout.end = layout.end;
      return id;
    });
  };

  FlowDoc.prototype.setField = function (id, field, value) {
    return this._commit(function (def) {
      var steps = (def.flow || {}).steps || [];
      for (var i = 0; i < steps.length; i += 1) {
        if (steps[i].id !== id) continue;
        if (value === undefined) delete steps[i][field];
        else steps[i][field] = clone(value);
        return value;
      }
      return undefined;
    });
  };

  FlowDoc.prototype.setInput = function (id, input) {
    return this._commit(function (def) {
      var steps = (def.flow || {}).steps || [];
      for (var i = 0; i < steps.length; i += 1) {
        if (steps[i].id !== id) continue;
        steps[i].input = clone(input);
        return input;
      }
      return undefined;
    });
  };

  FlowDoc.prototype.relayout = function (positions) {
    var self = this;
    return this._commit(function (def) {
      var layout = self.ensureLayout(def);
      layout.positions = clone(positions || defaultPositions((def.flow || {}).steps || []));
      delete layout.end;
      return layout;
    });
  };

  FlowDoc.prototype.connect = function (fromId, toId, slot, refPath) {
    return this._commit(function (def) {
      var steps = (def.flow || {}).steps || [];
      var from = null;
      var to = null;
      steps.forEach(function (step) {
        if (step.id === fromId) from = step;
        if (step.id === toId) to = step;
      });
      if (!from || !to || fromId === toId || !to.target) return null;
      var path = refPath || ('/steps/' + fromId + '/output');
      if (slot && !slot.whole) {
        to.input = isObject(to.input) ? to.input : {};
        to.input[slot.key] = { $from: path };
      } else {
        to.input = { $from: path };
      }
      var needs = Array.isArray(to.needs) ? to.needs.slice() : [];
      if (needs.indexOf(fromId) < 0) needs.push(fromId);
      to.needs = needs;
      return { from: fromId, to: toId, path: path };
    });
  };

  FlowDoc.prototype.disconnect = function (fromId, toId) {
    return this._commit(function (def) {
      var steps = (def.flow || {}).steps || [];
      steps.forEach(function (step) {
        if (step.id !== toId) return;
        step.needs = (step.needs || []).filter(function (need) { return need !== fromId; });
        var drop = function (node) {
          if (!node || typeof node !== 'object') return node;
          if (typeof node.$from === 'string') {
            return refStep(node.$from) === fromId ? undefined : node;
          }
          Object.keys(node).forEach(function (key) {
            var next = drop(node[key]);
            if (next === undefined) delete node[key];
            else node[key] = next;
          });
          return node;
        };
        step.input = drop(step.input || {}) || {};
      });
      return { from: fromId, to: toId };
    });
  };

  global.FlowModel = {
    buildView: buildView,
    FlowDoc: FlowDoc,
    layoutOf: layoutOf,
    defaultPositions: defaultPositions,
    refStep: refStep,
    stepRefs: stepRefs,
    inputPorts: inputPorts,
    outputPorts: outputPorts
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
