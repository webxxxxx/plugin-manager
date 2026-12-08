// P2-B：flow/2.0 编辑器的 DOM 外壳与事件接线。
//
// 业务状态都在 interaction.js，HTML 由 view.js 生成；这里只做三件事：
// 挂载/替换 HTML、把 DOM 事件翻译成状态方法、保存/校验/试运行的外部 transport。
(function (global) {
  'use strict';

  var EDITOR = null;

  function $(id) {
    return document.getElementById(id);
  }

  function state() {
    return EDITOR ? EDITOR.state : null;
  }

  function error(message) {
    var node = $('fv4Error');
    if (!node) return;
    node.hidden = !message;
    node.textContent = message || '';
  }

  function refresh() {
    if (!EDITOR || !EDITOR.state) return;
    state().validate();
    render();
  }

  function render() {
    if (!EDITOR) return;
    var view = state().render();
    $('fv4Head').innerHTML = view.head;
    $('fv4Canvas').innerHTML = view.canvas;
    $('fv4Inspector').innerHTML = view.inspector;
    $('fv4Issues').innerHTML = view.issues;
    $('fv4Run').innerHTML = view.run;
    error(state().message && /不合法|错误|失败/.test(state().message) ? state().message : '');
    var stop = $('fv4Stop');
    if (stop) stop.hidden = !state().running;
  }

  function tab(name) {
    var mapping = {
      inspector: 'fv4Inspector',
      issues: 'fv4Issues',
      run: 'fv4Run'
    };
    Object.keys(mapping).forEach(function (key) {
      var pane = $(mapping[key]);
      if (pane) pane.hidden = key !== name;
    });
    Array.prototype.forEach.call(document.querySelectorAll('.fv4-tabs [data-tab]'), function (button) {
      button.classList.toggle('on', button.getAttribute('data-tab') === name);
    });
  }

  function canvasRect() {
    var svg = document.querySelector('#fv4Canvas .fv4-canvas');
    return svg ? svg.getBoundingClientRect() : { left: 0, top: 0, width: 0, height: 0 };
  }

  function worldPoint(event) {
    var rect = canvasRect();
    return state().toWorld(event.clientX - rect.left, event.clientY - rect.top);
  }

  function parseJson(raw) {
    if (raw === '' || raw === undefined) return undefined;
    try {
      return JSON.parse(raw);
    } catch (parseError) {
      return String(raw);
    }
  }

  function setNode(id, path, type, raw) {
    state().setNodeValue(id, path, type, raw);
    refresh();
  }

  var bound = false;
  function bind() {
    if (bound) return;
    bound = true;
    var root = $('fv4Editor');
    root.addEventListener('click', function (event) {
      var tabButton = event.target.closest('[data-tab]');
      if (tabButton) {
        tab('' + tabButton.getAttribute('data-tab'));
        return;
      }
      var target = event.target.closest('[data-action]');
      if (!target) return;
      var action = target.getAttribute('data-action');
      if (action === 'canvas') {
        state().clearSelection();
        render();
      } else if (action === 'node') {
        state().selectNode(target.getAttribute('data-node'));
        render();
      } else if (action === 'edge') {
        state().selectEdge(Number(target.getAttribute('data-edge')));
        render();
      } else if (action === 'add-node') {
        state().addNode(target.getAttribute('data-kind'));
        refresh();
      } else if (action === 'enter-body') {
        state().enterGraph(target.getAttribute('data-node'));
        render();
      } else if (action === 'leave-graph') {
        state().leaveGraph(Number(target.getAttribute('data-depth')));
        render();
      } else if (action === 'issue') {
        state().jumpToIssue(Number(target.getAttribute('data-index')));
        render();
      } else if (action === 'map-add') {
        var wrap = target.closest('.fv4-map-add');
        var input = wrap && wrap.querySelector('[data-role="map-key"]');
        if (input && input.value.trim()) {
          state().addMappingKey(input.getAttribute('data-node'), input.getAttribute('data-section'), input.value.trim());
          refresh();
        }
      } else if (action === 'map-remove') {
        state().removeMappingKey(target.getAttribute('data-node'), target.getAttribute('data-section'), target.getAttribute('data-key'));
        refresh();
      }
    });

    root.addEventListener('dblclick', function (event) {
      var node = event.target.closest('[data-action="node"]');
      if (!node) return;
      var id = node.getAttribute('data-node');
      var value = state().node(id);
      if (value && (value.kind === 'region' || value.kind === 'recursion') && state().enterGraph(id)) {
        render();
      }
    });

    root.addEventListener('change', function (event) {
      var target = event.target;
      var action = target.getAttribute('data-action');
      var type = target.getAttribute('data-type');
      if (action === 'set-wait-kind') {
        state().setNodeValue(
          target.getAttribute('data-node'),
          JSON.parse(target.getAttribute('data-path') || '[]'),
          'json',
          target.value === 'duration_ms' ? { duration_ms: 1000 } : { signal: '' }
        );
        refresh();
      } else if (action === 'set-node') {
        var path = JSON.parse(target.getAttribute('data-path') || '[]');
        var nodeValue = type === 'boolean' ? target.checked : target.value;
        setNode(target.getAttribute('data-node'), path, type, nodeValue);
      } else if (action === 'set-doc') {
        state().setDocValue(JSON.parse(target.getAttribute('data-path') || '[]'), type, target.value);
        refresh();
      } else if (action === 'set-edge') {
        state().setEdgeField(Number(target.getAttribute('data-edge')), target.getAttribute('data-key'), type, target.value);
        refresh();
      } else if (action === 'map-field') {
        state().setMappingField(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key') || '',
          target.value
        );
        refresh();
      } else if (action === 'map-mode') {
        state().setMappingMode(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key'),
          target.value
        );
        refresh();
      } else if (action === 'map-value') {
        state().setMappingValue(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key'),
          parseJson(target.value)
        );
        refresh();
      } else if (action === 'map-fallback') {
        state().setMappingFallback(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key'),
          parseJson(target.value)
        );
        refresh();
      } else if (action === 'edge-when') {
        state().setEdgeMapping(Number(target.getAttribute('data-edge')), 'when', parseJson(target.value));
        refresh();
      } else if (action === 'edge-when-field') {
        if (target.value && target.value !== '(不设置)') {
          state().setEdgeMapping(Number(target.getAttribute('data-edge')), 'when', { $from: target.value });
          refresh();
        }
      } else if (type === 'wait-kind') {
        var forPath = JSON.parse(target.getAttribute('data-path') || '[]');
        setNode(
          target.getAttribute('data-node'),
          forPath,
          'json',
          target.value === 'duration_ms' ? { duration_ms: 1000 } : { signal: '' }
        );
      }
    });

    // 画布：节点拖动、端口连线、空白平移、滚轮缩放。
    var canvas = $('fv4Canvas');
    var drag = null;
    canvas.addEventListener('pointerdown', function (event) {
      var port = event.target.closest('[data-port="out"]');
      if (port) {
        var point = worldPoint(event);
        state().beginConnect(port.getAttribute('data-node'), point.x, point.y);
        drag = { kind: 'connect' };
        event.preventDefault();
        return;
      }
      var node = event.target.closest('[data-action="node"]');
      if (node) {
        var world = worldPoint(event);
        var id = node.getAttribute('data-node');
        var position = state().doc.position(id);
        state().selectNode(id);
        drag = {
          kind: 'node',
          id: id,
          startX: world.x,
          startY: world.y,
          originX: position ? position.x : 0,
          originY: position ? position.y : 0
        };
        event.preventDefault();
        render();
        return;
      }
      drag = { kind: 'pan', startX: event.clientX, startY: event.clientY };
    });
    document.addEventListener('pointermove', function (event) {
      if (!drag) return;
      if (drag.kind === 'node') {
        var world = worldPoint(event);
        state().moveNode(
          drag.id,
          drag.originX + (world.x - drag.startX),
          drag.originY + (world.y - drag.startY)
        );
        $('fv4Canvas').innerHTML = state().render().canvas;
      } else if (drag.kind === 'connect') {
        var point = worldPoint(event);
        state().updateConnect(point.x, point.y);
        $('fv4Canvas').innerHTML = state().render().canvas;
      } else if (drag.kind === 'pan') {
        state().panBy(event.clientX - drag.startX, event.clientY - drag.startY);
        drag.startX = event.clientX;
        drag.startY = event.clientY;
        $('fv4Canvas').innerHTML = state().render().canvas;
      }
    });
    document.addEventListener('pointerup', function (event) {
      if (!drag) return;
      var current = drag;
      drag = null;
      if (current.kind === 'connect') {
        var target = event.target.closest('[data-node]');
        state().connectTo(target ? target.getAttribute('data-node') : '');
        state().validate();
        render();
      } else if (current.kind === 'node') {
        state().validate();
        render();
      }
    });
    canvas.addEventListener('wheel', function (event) {
      event.preventDefault();
      var rect = canvasRect();
      state().zoomAt(event.deltaY < 0 ? 1.08 : 0.93, {
        x: event.clientX - rect.left,
        y: event.clientY - rect.top
      });
      $('fv4Canvas').innerHTML = state().render().canvas;
    }, { passive: false });

    document.addEventListener('keydown', function (event) {
      if (!EDITOR || $('fv4Editor').classList.contains('hidden')) return;
      if (event.key === 'Escape') {
        var tagName = (event.target.tagName || '').toLowerCase();
        if (tagName === 'input' || tagName === 'textarea' || tagName === 'select') return;
        if (state().connect) {
          state().cancelConnect();
          render();
        } else {
          close();
        }
      } else if (event.key === 'Delete' || event.key === 'Backspace') {
        var tag = (event.target.tagName || '').toLowerCase();
        if (tag === 'input' || tag === 'textarea' || tag === 'select') return;
        event.preventDefault();
        state().removeSelection();
        state().validate();
        render();
      }
    });

    $('fv4File').addEventListener('change', function (event) {
      var file = event.target.files && event.target.files[0];
      if (!file) return;
      var reader = new FileReader();
      reader.onload = function () {
        try {
          open(JSON.parse(String(reader.result)));
        } catch (parseError) {
          error('打开失败：' + parseError.message);
        }
      };
      reader.readAsText(file);
      event.target.value = '';
    });
  }

  function open(input) {
    var shell = $('fv4Editor');
    if (!shell) return null;
    bind();
    var stateInstance = new global.FlowV4Interaction.FlowV4EditorState(
      input === undefined ? undefined : input,
      EDITOR ? EDITOR.options : {}
    );
    EDITOR = {
      state: stateInstance,
      options: EDITOR ? EDITOR.options : {},
      validateSeq: 0
    };
    shell.classList.remove('hidden');
    document.documentElement.classList.add('fe-open');
    stateInstance.validate();
    render();
    return stateInstance;
  }

  function openWith(input, options) {
    EDITOR = { state: null, options: options || {} };
    return open(input);
  }

  function close() {
    var shell = $('fv4Editor');
    if (!shell || shell.classList.contains('hidden')) return;
    if (state().doc.dirty && !global.confirm('文档有未保存修改，仍要关闭？')) return;
    shell.classList.add('hidden');
    document.documentElement.classList.remove('fe-open');
    state().stopRun();
    EDITOR = EDITOR ? { state: null, options: EDITOR.options } : null;
  }

  function save() {
    var instance = state();
    if (!instance) return;
    var text = instance.doc.toText();
    var blob = new Blob([text], { type: 'application/json' });
    var link = document.createElement('a');
    link.href = URL.createObjectURL(blob);
    link.download = (instance.doc.doc.id || 'flow') + '.json';
    document.body.appendChild(link);
    link.click();
    document.body.removeChild(link);
    URL.revokeObjectURL(link.href);
    instance.doc.markSaved();
    instance.setMessage('已下载 JSON');
    render();
  }

  function openFile() {
    $('fv4File').click();
  }

  function validate() {
    var instance = state();
    if (!instance) return Promise.resolve([]);
    instance.validate();
    render();
    var transport = EDITOR && EDITOR.options ? EDITOR.options.validate : null;
    if (!transport) return Promise.resolve(instance.issues);
    var seq = ++EDITOR.validateSeq;
    return Promise.resolve(transport(instance.doc.toJSON()))
      .then(function (issues) {
        if (EDITOR && seq === EDITOR.validateSeq) {
          instance.setRemoteIssues(issues || []);
          render();
        }
        return instance.issues;
      })
      .catch(function (failure) {
        instance.setMessage('后端校验失败：' + (failure && failure.message ? failure.message : failure));
        render();
        return instance.issues;
      });
  }

  function run() {
    var instance = state();
    if (!instance) return;
    var transport = EDITOR && EDITOR.options ? EDITOR.options.run : null;
    instance.startRun(transport, function () {
      if (EDITOR && EDITOR.state === instance) render();
    });
    render();
  }

  function stop() {
    var instance = state();
    if (!instance) return;
    instance.stopRun();
    render();
  }

  function subscribe() {
    return state();
  }

  global.FlowV4Editor = {
    open: open,
    openWith: openWith,
    close: close,
    save: save,
    openFile: openFile,
    validate: validate,
    run: run,
    stop: stop,
    state: subscribe,
    setOptions: function (options) {
      EDITOR = EDITOR || { state: null, options: {} };
      EDITOR.options = options || {};
    }
  };

  global.openFlowV4Editor = function () {
    return open();
  };
  global.FlowV4EditorClose = close;
  global.FlowV4EditorSave = save;
  global.FlowV4EditorOpenFile = openFile;
  global.FlowV4EditorValidate = validate;
  global.FlowV4EditorRun = run;
  global.FlowV4EditorStop = stop;
})(typeof globalThis !== 'undefined' ? globalThis : this);
