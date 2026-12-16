// P2-B：flow/2.0 编辑器的 DOM 外壳与事件接线。
//
// 业务状态都在 interaction.js，HTML 由 view.js 生成；这里只做三件事：
// 挂载/替换 HTML、把 DOM 事件翻译成状态方法、保存/校验的外部 transport。
(function (global) {
  'use strict';

  var EDITOR = null;
  var mcpRequests = {};

  function $(id) {
    return document.getElementById(id);
  }

  function state() {
    return EDITOR ? EDITOR.state : null;
  }

  // 画布矩形只在布局真正变化时失效（重绘、窗口尺寸变化）；滚轮/拖线期间复用。
  var canvasRectCache = null;

  // ---- 按帧合并重绘 ------------------------------------------------------
  //
  // 指针事件（pointermove / wheel）会成串到来：每个事件都重建整个编辑器 DOM
  // 会把主线程占满，表现为「卡」和「点一下没反应」。这里把重绘按帧合并，
  // 并区分粒度：平移/缩放只改视口 transform，节点拖动只重画布，选中只切换
  // 类名与检查器，只有结构变化才整页重绘。
  var PAINT_KINDS = ['canvas', 'selection', 'viewport'];
  var paint = { handle: 0, full: false, canvas: false, selection: false, viewport: false };
  var lastPaneHtml = {};
  var canvasClickSuppressedUntil = 0;
  var CLICK_SUPPRESS_MS = 400;

  function setPane(id, html) {
    var node = $(id);
    if (!node) return;
    // 外部清空过 DOM（测试/重挂载）时 childElementCount 为 0，必须重新写入。
    if ((node.childElementCount || 0) > 0 && lastPaneHtml[id] === html) return;
    node.innerHTML = html;
    lastPaneHtml[id] = html;
  }

  function viewOf() {
    return global.FlowV4View;
  }

  function clearPaint() {
    paint.full = false;
    for (var index = 0; index < PAINT_KINDS.length; index += 1) {
      paint[PAINT_KINDS[index]] = false;
    }
  }

  function paintCanvas() {
    var node = $('fv4Canvas');
    var view = viewOf();
    if (!node || !view || typeof view.canvas !== 'function') return;
    setPane('fv4Canvas', view.canvas(state()));
  }

  /// 画布内的查询一律从画布宿主出发，不依赖整页 document 里只有一份编辑器。
  function canvasQuery(selector) {
    var node = $('fv4Canvas');
    return node && typeof node.querySelector === 'function' ? node.querySelector(selector) : null;
  }

  function paintSelection() {
    if (!EDITOR || !EDITOR.state) return;
    var view = viewOf();
    // 从「选中连线」切到「选中节点」时，连线高亮与中点删除按钮只能靠重画画布清掉；
    // 选中节点到选中节点则只切类名。
    if (canvasQuery('.fv4-edge.fv4-selected')) {
      paintCanvas();
    } else if (view && typeof view.nodeSelected === 'function') {
      var canvas = $('fv4Canvas');
      if (canvas && typeof canvas.querySelectorAll === 'function') {
        var groups = canvas.querySelectorAll('.fv4-node');
        for (var index = 0; index < groups.length; index += 1) {
          var group = groups[index];
          group.classList.toggle('fv4-selected', view.nodeSelected(state(), group.getAttribute('data-node')));
        }
      }
    }
    var inspector = $('fv4Inspector');
    if (inspector && view && typeof view.inspector === 'function') {
      setPane('fv4Inspector', view.inspector(state()));
    }
  }

  function paintViewport() {
    if (!EDITOR || !EDITOR.state) return;
    var group = canvasQuery('.fv4-viewport');
    var view = viewOf();
    if (!group || !view || typeof view.viewportTransform !== 'function') return;
    group.setAttribute('transform', view.viewportTransform(state().viewport));
  }

  /// 连线预览就地更新：拖线过程中只动这一个 <line>。
  function paintConnect() {
    var line = canvasQuery('.fv4-connect-line');
    var view = viewOf();
    if (!line || !view || typeof view.connectAttrs !== 'function' || !state()) return;
    var connect = view.connectAttrs(state());
    line.classList.toggle('on', connect.on);
    line.setAttribute('x1', connect.x1);
    line.setAttribute('y1', connect.y1);
    line.setAttribute('x2', connect.x2);
    line.setAttribute('y2', connect.y2);
  }

  var PAINTERS = {
    canvas: paintCanvas,
    selection: paintSelection,
    viewport: paintViewport
  };

  function flushPaint() {
    paint.handle = 0;
    if (!EDITOR || !EDITOR.state) {
      clearPaint();
      return;
    }
    if (paint.full) {
      clearPaint();
      render();
      return;
    }
    var pending = [];
    for (var index = 0; index < PAINT_KINDS.length; index += 1) {
      var kind = PAINT_KINDS[index];
      if (paint[kind]) pending.push(kind);
    }
    clearPaint();
    for (var step = 0; step < pending.length; step += 1) {
      PAINTERS[pending[step]]();
    }
  }

  /// 只接受已登记的粒度；拼错不会静默排一个永远不画的标记。
  function schedulePaint(kind) {
    if (!EDITOR || !EDITOR.state) return;
    if (kind !== 'full' && !PAINTERS[kind]) return;
    paint[kind] = true;
    if (paint.handle) return;
    if (typeof global.requestAnimationFrame === 'function') {
      paint.handle = global.requestAnimationFrame(flushPaint);
    } else {
      // 非浏览器宿主（vm 测试）没有 rAF：同步刷一帧，行为与浏览器一致只是不合并。
      flushPaint();
    }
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
    // 失焦触发的 change 也会走这里：同步重绘会把刚被点中的按钮换掉，
    // 浏览器随后就不再派发 click（表现为「点两下才有反应」），所以推迟到下一帧。
    schedulePaint('full');
  }

  function esc(value) {
    return String(value === undefined || value === null ? '' : value)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  /// 「表达式参考」面板：算子、说明、可直接复制的示例。
  function renderExprHelp() {
    var body = $('fv4ExprBody');
    var schema = global.FlowV4Schema;
    if (!body || !schema || !schema.EXPRESSIONS) return;
    body.innerHTML =
      '<div class="fv4-expr-list">' +
      '<div class="fv4-expr-headrow"><span>算子</span><span>说明</span><span>示例（点一下复制）</span></div>' +
      schema.EXPRESSIONS.map(function (item) {
        return (
          '<div class="fv4-expr-row"><div class="fv4-expr-op"><code>' +
          esc(item.op) +
          '</code><small>' +
          esc(item.label) +
          '</small></div><div class="fv4-expr-desc">' +
          esc(item.detail) +
          '</div><div class="fv4-expr-snippet" data-expr-example="' +
          esc(item.example) +
          '" role="button" tabindex="0" title="复制示例（右下角可拖拽放大）"><code>' +
          esc(item.example) +
          '</code></div></div>'
        );
      }).join('') +
      '</div>';
  }

  function expressionHelp(force) {
    var panel = $('fv4ExprHelp');
    if (!panel) return;
    var open = force === undefined ? panel.hidden : !!force;
    panel.hidden = !open;
    if (open) renderExprHelp();
  }

  function exprTemplate(op) {
    var schema = global.FlowV4Schema;
    var found = '';
    ((schema && schema.EXPRESSIONS) || []).some(function (item) {
      if (item.op === op) {
        found = item.example;
        return true;
      }
      return false;
    });
    return found;
  }

  function replaceSelection(textarea, text) {
    if (!textarea) return;
    var start = textarea.selectionStart === undefined ? textarea.value.length : textarea.selectionStart;
    var end = textarea.selectionEnd === undefined ? start : textarea.selectionEnd;
    textarea.value = textarea.value.slice(0, start) + text + textarea.value.slice(end);
    textarea.selectionStart = textarea.selectionEnd = start + text.length;
    textarea.focus();
    if (typeof global.Event === 'function') {
      textarea.dispatchEvent(new global.Event('change', { bubbles: true }));
    }
  }

  /// 输入 `$`/`$e` 时按当前词补全算子名。
  function suggestExpr(textarea) {
    var box = $('fv4ExprSuggest');
    if (!box) return;
    var start = textarea.selectionStart === undefined ? textarea.value.length : textarea.selectionStart;
    var match = /\$[a-z_]*$/i.exec(textarea.value.slice(0, start));
    if (!match) {
      box.hidden = true;
      box.innerHTML = '';
      return;
    }
    var prefix = match[0].toLowerCase();
    var rows = ((global.FlowV4Schema && global.FlowV4Schema.EXPRESSIONS) || []).filter(function (item) {
      return item.op.toLowerCase().indexOf(prefix) === 0;
    });
    if (!rows.length) {
      box.hidden = true;
      box.innerHTML = '';
      return;
    }
    EDITOR.exprTarget = textarea;
    box.innerHTML = rows
      .map(function (item) {
        return (
          '<button type="button" data-expr-op="' +
          esc(item.op) +
          '"><code>' +
          esc(item.op) +
          '</code><small>' +
          esc(item.label) +
          '</small></button>'
        );
      })
      .join('');
    var rect = textarea.getBoundingClientRect
      ? textarea.getBoundingClientRect()
      : { left: 0, bottom: 0 };
    box.style.left = rect.left + 'px';
    box.style.top = rect.bottom + 2 + 'px';
    box.hidden = false;
  }

  function completeExpr(textarea, op) {
    if (!textarea) return;
    var start = textarea.selectionStart === undefined ? textarea.value.length : textarea.selectionStart;
    var match = /\$[a-z_]*$/i.exec(textarea.value.slice(0, start));
    if (!match) return;
    var begin = start - match[0].length;
    textarea.value = textarea.value.slice(0, begin) + op + textarea.value.slice(start);
    textarea.selectionStart = textarea.selectionEnd = begin + op.length;
    textarea.focus();
    var box = $('fv4ExprSuggest');
    if (box) {
      box.hidden = true;
      box.innerHTML = '';
    }
    if (typeof global.Event === 'function') {
      textarea.dispatchEvent(new global.Event('change', { bubbles: true }));
    }
  }

  /// 收起表达式补全面板（#866）：点面板外、输入框失焦、整页重绘都走这里。
  function hideExprSuggest() {
    var box = $('fv4ExprSuggest');
    if (!box) return;
    box.hidden = true;
    box.innerHTML = '';
    if (EDITOR) EDITOR.exprTarget = null;
  }

  /// 提交参数映射弹框里的「新增字段」草稿（#877）：字段名在草稿行的输入框里。
  function commitMapDraft() {
    var input = document.querySelector('#fv4MapDialog input[data-role="map-draft"]');
    if (!input) return false;
    var name = input.value;
    if (!state().commitMapField(name)) {
      // 被拒（空名/重名/`$` 开头）时 message 已经给了原因；把刚输入的名字保留
      // 在草稿里，光标放回去继续改。
      state().setMapDraftName(name);
      render();
      var again = document.querySelector('#fv4MapDialog input[data-role="map-draft"]');
      if (again) {
        again.focus();
        again.setSelectionRange(again.value.length, again.value.length);
      }
      return false;
    }
    state().validate();
    render();
    return true;
  }

  /// 取被点的那个改名行里的输入框（#880）：改名只在弹框里发生（#889 之后属性
  /// 表单的字段名是常驻文本框），按行取，别用全局 `querySelector`。
  function keyEditInputNear(source) {
    if (!source) return null;
    if (source.matches && source.matches('input[data-role="map-key-edit"]')) return source;
    var row = source.closest ? source.closest('.fv4-map-key-edit') : null;
    return row ? row.querySelector('input[data-role="map-key-edit"]') : null;
  }

  /// 提交行内改名字段（#879）：输入框在字段行里，失败时把输入留在框里。
  function commitKeyEdit(source) {
    var input = keyEditInputNear(source);
    if (!input) return false;
    var name = input.value;
    if (!state().commitKeyEdit(name)) {
      state().setKeyEditName(name);
      render();
      var again = document.querySelector('#fv4MapDialog input[data-role="map-key-edit"]');
      if (again) {
        again.focus();
        again.setSelectionRange(again.value.length, again.value.length);
      }
      return false;
    }
    state().validate();
    render();
    return true;
  }

  /// 提交属性表单里的字段名文本框（#889）：改名成功或失败都重绘——失败的
  /// 那次重绘把输入框还原成文档里的旧名字，并让这一行标红。
  function commitMapKeyName(input) {
    if (!input) return false;
    var ok = state().renameMapKey(
      input.getAttribute('data-node'),
      input.getAttribute('data-section'),
      input.getAttribute('data-key'),
      input.value
    );
    refresh();
    return ok;
  }

  /// 用真实 DOM 坐标画参数映射连线与断线按钮；resize 时重绘。
  function drawMapWires() {
    var dialog = $('fv4MapDialog');
    if (!dialog || dialog.hidden) return;
    var columns = dialog.querySelector('[data-role="map-columns"]');
    var svg = dialog.querySelector('[data-role="wires"]');
    var cuts = dialog.querySelector('[data-role="cuts"]');
    if (!columns || !svg || !cuts || !columns.getBoundingClientRect) return;
    var box = columns.getBoundingClientRect();
    svg.setAttribute('viewBox', '0 0 ' + box.width + ' ' + box.height);
    svg.innerHTML = '';
    cuts.innerHTML = '';
    var sources = dialog.querySelectorAll('[data-action="map-source"]');
    var targets = dialog.querySelectorAll('[data-wire]');
    // 连线的水平端点落在两列的外边框上，不落在行边缘：滚动条压在行右侧，
    // 从行边缘出发的线会被它盖住。纵向仍按行中心对齐。
    var leftSide = columns.querySelector('[data-side="left"]');
    var rightSide = columns.querySelector('[data-side="right"]');
    var leftBox = leftSide && leftSide.getBoundingClientRect ? leftSide.getBoundingClientRect() : null;
    var rightBox = rightSide && rightSide.getBoundingClientRect ? rightSide.getBoundingClientRect() : null;
    for (var ti = 0; ti < targets.length; ti += 1) {
      var target = targets[ti];
      var from = target.getAttribute('data-wire');
      if (!from) continue;
      var source = null;
      for (var si = 0; si < sources.length; si += 1) {
        if (sources[si].getAttribute('data-pointer') === from) {
          source = sources[si];
          break;
        }
      }
      if (!source) continue;
      var a = source.getBoundingClientRect();
      var b = target.getBoundingClientRect();
      var x1 = (leftBox ? leftBox.right : a.right) - box.left;
      var y1 = a.top - box.top + a.height / 2;
      var x2 = (rightBox ? rightBox.left : b.left) - box.left;
      var y2 = b.top - box.top + b.height / 2;
      var mid = (x1 + x2) / 2;
      var path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
      path.setAttribute(
        'd',
        'M' + x1 + ',' + y1 + ' C' + mid + ',' + y1 + ' ' + mid + ',' + y2 + ' ' + x2 + ',' + y2
      );
      path.setAttribute('class', 'fv4-map-wire');
      svg.appendChild(path);
      var cut = document.createElement('button');
      cut.type = 'button';
      cut.className = 'fv4-map-cut';
      cut.setAttribute('data-action', 'disconnect-map');
      cut.setAttribute('data-key', target.getAttribute('data-key'));
      cut.setAttribute('aria-label', '断开 ' + target.getAttribute('data-key'));
      cut.title = '断开映射';
      cut.textContent = '×';
      cut.style.left = mid + 'px';
      cut.style.top = (y1 + y2) / 2 + 'px';
      cuts.appendChild(cut);
    }
  }

  // ---- 在线校验（#873） ---------------------------------------------------
  //
  // 文档内容指纹一变就 debounce 调一次 `options.validate`；成功用后端 issue
  // 替换本地列表（validationSource='remote'），失败保留本地结果并标
  // 'offline'。用递增 seq + 指纹双保险丢弃过期响应。
  var REMOTE_DEBOUNCE_MS = 400;

  function remoteTransport() {
    return EDITOR && EDITOR.options ? EDITOR.options.validate || null : null;
  }

  function clearRemoteTimer() {
    if (!EDITOR || !EDITOR.remoteTimer) return;
    if (typeof global.clearTimeout === 'function') global.clearTimeout(EDITOR.remoteTimer);
    EDITOR.remoteTimer = null;
  }

  function scheduleRemoteValidation(instance) {
    if (!EDITOR || EDITOR.state !== instance) return;
    if (!remoteTransport()) {
      instance.setValidationLocal();
      return;
    }
    var fingerprint = instance.doc.contentText();
    if (fingerprint === EDITOR.remoteFingerprint) return;
    clearRemoteTimer();
    // 没有定时器的宿主（Node guardrail）直接跑：Promise 仍保证异步回填。
    if (typeof global.setTimeout !== 'function') {
      runRemoteValidation(instance, fingerprint);
      return;
    }
    EDITOR.remoteTimer = global.setTimeout(function () {
      if (!EDITOR) return;
      EDITOR.remoteTimer = null;
      runRemoteValidation(instance, fingerprint);
    }, REMOTE_DEBOUNCE_MS);
  }

  function runRemoteValidation(instance, fingerprint) {
    if (!EDITOR || EDITOR.state !== instance) return;
    var transport = remoteTransport();
    if (!transport) return;
    // debounce 期间内容又变了：让下一次调度带着新指纹来。
    if (instance.doc.contentText() !== fingerprint) {
      scheduleRemoteValidation(instance);
      return;
    }
    EDITOR.remoteFingerprint = fingerprint;
    var seq = ++EDITOR.validateSeq;
    Promise.resolve()
      .then(function () {
        return transport(instance.doc.toJSON());
      })
      .then(function (issues) {
        if (!EDITOR || EDITOR.state !== instance || seq !== EDITOR.validateSeq) return;
        // 迟到的响应不能盖在新内容上。
        if (instance.doc.contentText() !== fingerprint) return;
        instance.setRemoteIssues(issues || []);
        render();
        // 后台校验不抢标签页：用户正在属性面板填参数，画布一改就往「问题」
        // 跳会把正在编辑的字段甩掉。列表照样刷新，标签上的数字负责提示；
        // 只有点「校验」和保存被拦下时才切过去。
      })
      .catch(function () {
        if (!EDITOR || EDITOR.state !== instance || seq !== EDITOR.validateSeq) return;
        instance.setValidationOffline();
        render();
      });
  }

  function render() {
    if (!EDITOR) return;
    scheduleRemoteValidation(EDITOR.state);
    hideExprSuggest();
    canvasRectCache = null;
    // 整页重绘已经覆盖所有待画的局部，同时丢掉还在排队的合并请求。
    clearPaint();
    // 小地图的视口框要知道画布像素尺寸：量一次写回状态，量不到就用缺省值。
    var measured = canvasRect();
    state().setCanvasSize(measured.width, measured.height);
    var view = state().render();
    setPane('fv4Head', view.head);
    setPane('fv4Catalog', view.catalog || '');
    setPane('fv4Canvas', view.canvas);
    setPane('fv4Inspector', view.inspector);
    setPane('fv4Issues', view.issues);
    // 不切标签页就得让数字说话：后台校验每轮都会刷新这里，0 个问题时
    // 还原成裸标题，免得面板看着像常驻告警。
    var issuesTab = document.querySelector('.fv4-tabs [data-tab="issues"]');
    if (issuesTab) {
      var issueCount = state().issues ? state().issues.length : 0;
      issuesTab.textContent = issueCount ? '问题 ' + issueCount : '问题';
    }
    var mapDialog = $('fv4MapDialog');
    if (mapDialog) {
      setPane('fv4MapDialog', view.mapDialog || '');
      mapDialog.hidden = !view.mapDialog;
    }
    var exprDialog = $('fv4ExprDialog');
    if (exprDialog) {
      setPane('fv4ExprDialog', view.exprDialog || '');
      exprDialog.hidden = !view.exprDialog;
    }
    // 映射连线和算子参考面板只在可见时才碰 DOM：每次重绘都强制排版很贵。
    if (mapDialog && !mapDialog.hidden) drawMapWires();
    var exprHelp = $('fv4ExprHelp');
    if (exprHelp && !exprHelp.hidden) renderExprHelp();
    var shell = $('fv4Editor');
    if (shell) shell.setAttribute('data-mobile-tab', state().mobileTab || 'canvas');
    Array.prototype.forEach.call(
      document.querySelectorAll('.fv4-mobile-tabs [data-mobile]'),
      function (button) {
        var on = button.getAttribute('data-mobile') === (state().mobileTab || 'canvas');
        button.classList.toggle('on', on);
        button.setAttribute('aria-selected', on ? 'true' : 'false');
      }
    );
    error(state().error ? state().message : '');
  }

  function tab(name) {
    var mapping = {
      inspector: 'fv4Inspector',
      issues: 'fv4Issues'
    };
    Object.keys(mapping).forEach(function (key) {
      var pane = $(mapping[key]);
      if (pane) pane.hidden = key !== name;
    });
    Array.prototype.forEach.call(document.querySelectorAll('.fv4-tabs [data-tab]'), function (button) {
      button.classList.toggle('on', button.getAttribute('data-tab') === name);
    });
  }

  /// 小地图点击 → 内容坐标。svg 用 `preserveAspectRatio="xMidYMid meet"`，先把
  /// 缩放取小的一侧，再扣掉居中留下的偏移。
  function minimapWorld(event) {
    var svg = document.querySelector('#fv4Canvas .fv4-minimap svg');
    if (!svg || typeof svg.getBoundingClientRect !== 'function') return null;
    var rect = svg.getBoundingClientRect();
    if (!rect.width || !rect.height) return null;
    var viewBox = String(svg.getAttribute('viewBox') || '')
      .split(/\s+/)
      .map(Number);
    if (viewBox.length !== 4 || !(viewBox[2] > 0) || !(viewBox[3] > 0)) return null;
    var scale = Math.min(rect.width / viewBox[2], rect.height / viewBox[3]);
    if (!(scale > 0)) return null;
    var offsetX = (rect.width - viewBox[2] * scale) / 2;
    var offsetY = (rect.height - viewBox[3] * scale) / 2;
    return {
      x: viewBox[0] + (event.clientX - rect.left - offsetX) / scale,
      y: viewBox[1] + (event.clientY - rect.top - offsetY) / scale
    };
  }

  function canvasRect() {
    var svg = document.querySelector('#fv4Canvas .fv4-canvas');
    return svg ? svg.getBoundingClientRect() : { left: 0, top: 0, width: 0, height: 0 };
  }

  function cachedCanvasRect() {
    if (!canvasRectCache) canvasRectCache = canvasRect();
    return canvasRectCache;
  }

  function worldPoint(event) {
    var rect = canvasRect();
    return state().toWorld(event.clientX - rect.left, event.clientY - rect.top);
  }

  /// 拖动期间画布矩形不会变：开始拖时取一次，避免每个 pointermove 都强制排版。
  function worldPointIn(event, rect) {
    return state().toWorld(event.clientX - rect.left, event.clientY - rect.top);
  }

  // 表达式/默认值模式必须是 JSON；常量模式允许直接输入纯文本。
  function parseJsonField(target, mode) {
    if (target.value === '') return { ok: true, value: undefined };
    try {
      return { ok: true, value: JSON.parse(target.value) };
    } catch (parseError) {
      if (mode === 'constant') return { ok: true, value: String(target.value) };
      state().setMessage('JSON 不合法：' + parseError.message, true);
      schedulePaint('full');
      return { ok: false };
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
    var lastMapCut = 0;
    // 映射弹框的两列各自滚动；连线按元素坐标画，滚动后要重画一次（#877）。
    var mapShell = $('fv4MapDialog');
    if (mapShell) mapShell.addEventListener('scroll', drawMapWires, true);
    // 断线按钮是动态重绘出来的：在 pointerdown 阶段就处理，避免失焦 change 先重绘导致 click 丢失。
    root.addEventListener(
      'pointerdown',
      function (event) {
        var cut = event.target.closest('[data-action="disconnect-map"]');
        if (!cut) return;
        event.preventDefault();
        event.stopPropagation();
        lastMapCut = Date.now();
        state().disconnectMap(cut.getAttribute('data-key'));
        state().validate();
        render();
      },
      true
    );
    root.addEventListener('click', function (event) {
      var exprOp = event.target.closest('[data-expr-op]');
      if (exprOp) {
        completeExpr(EDITOR && EDITOR.exprTarget, exprOp.getAttribute('data-expr-op'));
        return;
      }
      var example = event.target.closest('[data-expr-example]');
      if (example) {
        var text = example.getAttribute('data-expr-example') || '';
        if (global.navigator && global.navigator.clipboard) {
          global.navigator.clipboard.writeText(text).catch(function () {});
        }
        return;
      }
      var suggestBox = $('fv4ExprSuggest');
      if (suggestBox && !suggestBox.hidden && !event.target.closest('.fv4-expr-suggest')) {
        hideExprSuggest();
      }
      var mobileButton = event.target.closest('[data-mobile]');
      if (mobileButton) {
        state().setMobileTab(mobileButton.getAttribute('data-mobile'));
        render();
        return;
      }
      var tabButton = event.target.closest('[data-tab]');
      if (tabButton) {
        tab('' + tabButton.getAttribute('data-tab'));
        return;
      }
      var target = event.target.closest('[data-action]');
      if (!target) {
        var row = event.target.closest('[data-row]');
        if (row) {
          var rowKind = row.getAttribute('data-row');
          var rowValue =
            rowKind === 'mcp'
              ? row.getAttribute('data-server') + '/' + row.getAttribute('data-tool')
              : rowKind === 'flow'
                ? row.getAttribute('data-flow')
                : row.getAttribute('data-uses') || row.getAttribute('data-kind');
          state().selectRow(rowKind, rowValue);
          setPane('fv4Catalog', viewOf().catalog(state()));
        }
        return;
      }
      var action = target.getAttribute('data-action');
      if (action === 'canvas') {
        // 拖动/连线结束后的那一次 click 会落在画布上：它不该清掉刚刚的选中。
        if (
          canvasClickSuppressedUntil &&
          Date.now() - canvasClickSuppressedUntil < CLICK_SUPPRESS_MS
        ) {
          canvasClickSuppressedUntil = 0;
          return;
        }
      }
      if (action === 'toggle-group') {
        state().toggleGroup(target.getAttribute('data-group'));
        render();
      } else if (action === 'set-kind') {
        state().setKind(target.getAttribute('data-kind'));
        render();
      } else if (action === 'open-map-dialog') {
        state().openMapDialog(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key')
        );
        render();
      } else if (action === 'close-map-dialog') {
        state().closeMapDialog();
        render();
      } else if (action === 'open-expr-dialog') {
        state().openExprDialog(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key')
        );
        render();
      } else if (action === 'close-expr-dialog') {
        state().closeExprDialog();
        render();
      } else if (action === 'save-expr-dialog') {
        var exprArea = document.querySelector('#fv4ExprDialog textarea[data-role="expr-text"]');
        state().saveExprDialog(exprArea ? exprArea.value : '');
        render();
      } else if (action === 'human-schema-add') {
        var humanId = target.getAttribute('data-node');
        var keyBox = target.parentElement ? target.parentElement.querySelector('input[data-role="human-schema-key"]') : null;
        var keyName = keyBox ? keyBox.value.trim() : '';
        var human = state().node(humanId);
        var humanProps = human && human.form && human.form.schema && human.form.schema.properties;
        if (!keyName) {
          state().setMessage('字段名不能为空', true);
        } else if (humanProps && typeof humanProps === 'object' && humanProps[keyName]) {
          state().setMessage('字段 ' + keyName + ' 已存在', true);
        } else {
          state().updateHumanSchema(humanId, function (schema) {
            schema.properties[keyName] = { type: 'string' };
          });
        }
        refresh();
      } else if (action === 'human-schema-remove') {
        var removeNode = target.getAttribute('data-node');
        var removeKey = target.getAttribute('data-key');
        state().updateHumanSchema(removeNode, function (schema) {
          delete schema.properties[removeKey];
          schema.required = schema.required.filter(function (item) {
            return item !== removeKey;
          });
        });
        refresh();
      } else if (action === 'input-schema-add') {
        var inputKeyBox = target.parentElement
          ? target.parentElement.querySelector('input[data-role="input-schema-key"]')
          : null;
        var inputTypeBox = target.parentElement
          ? target.parentElement.querySelector('select[data-role="input-schema-new-type"]')
          : null;
        var inputKeyName = inputKeyBox ? inputKeyBox.value.trim() : '';
        var inputKind = inputTypeBox ? inputTypeBox.value : 'text';
        var inputProps =
          state().doc.doc.contract &&
          state().doc.doc.contract.input &&
          state().doc.doc.contract.input.properties;
        if (!inputKeyName) {
          state().setMessage('字段名不能为空', true);
        } else if (inputProps && typeof inputProps === 'object' && inputProps[inputKeyName]) {
          state().setMessage('字段 ' + inputKeyName + ' 已存在', true);
        } else {
          state().updateInputSchema(function (schema) {
            schema.properties[inputKeyName] = global.FlowV4Schema.inputFieldSchema(inputKind, null, null);
          });
        }
        refresh();
      } else if (action === 'input-schema-remove') {
        var inputRemoveKey = target.getAttribute('data-key');
        state().updateInputSchema(function (schema) {
          delete schema.properties[inputRemoveKey];
          schema.required = schema.required.filter(function (item) {
            return item !== inputRemoveKey;
          });
        });
        refresh();
      } else if (action === 'map-source') {
        state().pickMapSource(target.getAttribute('data-pointer'));
        render();
      } else if (action === 'map-target') {
        var targetKey = target.getAttribute('data-key');
        if (state().mapPending) {
          state().connectMap(targetKey, state().mapPending);
          state().validate();
          render();
        } else {
          // 没选源字段时点击字段行 = 改字段名（#879）。
          state().editMapKey(
            target.getAttribute('data-node'),
            target.getAttribute('data-section'),
            targetKey
          );
          render();
        }
      } else if (action === 'map-key-edit') {
        state().editMapKey(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key')
        );
        render();
      } else if (action === 'map-key-commit') {
        commitKeyEdit(target);
      } else if (action === 'map-key-cancel') {
        state().cancelKeyEdit();
        render();
      } else if (action === 'disconnect-map') {
        if (Date.now() - lastMapCut < 500) return;
        state().disconnectMap(target.getAttribute('data-key'));
        state().validate();
        render();
      } else if (action === 'map-field-add') {
        state().beginMapField('');
        render();
      } else if (action === 'map-field-from') {
        state().beginMapField(target.getAttribute('data-pointer'));
        render();
      } else if (action === 'map-field-cancel') {
        state().cancelMapField();
        render();
      } else if (action === 'map-field-commit') {
        commitMapDraft();
      } else if (action === 'show-catalog') {
        if (typeof global.innerWidth === 'number' && global.innerWidth <= 900) {
          state().setMobileTab('left');
          render();
        } else {
          var search = $('fv4Search');
          if (search) search.focus();
        }
      } else if (action === 'canvas') {
        if (state().connect) state().cancelConnect();
        else state().clearSelection();
        render();
      } else if (action === 'minimap') {
        var minimapPoint = minimapWorld(event);
        if (minimapPoint) {
          state().centerOn(minimapPoint);
          render();
        }
      } else if (action === 'fold-node') {
        state().toggleFold(target.getAttribute('data-node'));
        render();
      } else if (action === 'node') {
        var clickedNode = target.getAttribute('data-node');
        if (state().connect) {
          state().connectTo(clickedNode);
          state().validate();
          render();
        } else {
          // pointerdown 已经选中过；这里只补检查器与选中类，不重建画布，
          // 否则双击的第二次 click 会落到被换掉的元素上。
          var selection = state().selection;
          if (!selection || selection.kind !== 'node' || selection.id !== clickedNode) {
            state().selectNode(clickedNode);
          }
          schedulePaint('selection');
        }
      } else if (action === 'edge') {
        state().selectEdge(Number(target.getAttribute('data-edge')));
        render();
      } else if (action === 'add-trigger') {
        state().addTrigger();
        refresh();
      } else if (action === 'remove-trigger') {
        state().removeTrigger(Number(target.getAttribute('data-index')));
        refresh();
      } else if (action === 'add-row') {
        if (target.getAttribute('data-add-subflow')) {
          state().addSubflowNode(target.getAttribute('data-add-subflow'));
        } else if (target.getAttribute('data-add-mcp')) {
          state().addMcpTool(target.getAttribute('data-add-server'), target.getAttribute('data-add-tool'));
        } else if (target.getAttribute('data-add-uses')) {
          state().addFromRow({ uses: target.getAttribute('data-add-uses') });
        } else {
          state().addNode(target.getAttribute('data-add-kind'));
        }
        refresh();
      } else if (action === 'duplicate-node') {
        if (state().duplicateSelection()) refresh();
      } else if (action === 'delete-selection') {
        state().removeSelection();
        refresh();
      } else if (action === 'delete-edge') {
        state().removeEdge(Number(target.getAttribute('data-edge')));
        state().validate();
        render();
      } else if (action === 'enter-subflow') {
        enterSubflow(target.getAttribute('data-flow'));
      } else if (action === 'back') {
        if (state().subflowStack.length) state().leaveSubflow();
        else if (state().graphPath.length) state().leaveGraph(state().graphPath.length - 1);
        render();
      } else if (action === 'arrange-graph') {
        var arrangeRect = canvasRect();
        state().arrangeGraph({ width: arrangeRect.width, height: arrangeRect.height });
        state().fitViewport(arrangeRect.width, arrangeRect.height);
        render();
      } else if (action === 'center-graph') {
        var centerRect = canvasRect();
        state().fitViewport(centerRect.width, centerRect.height);
        state().setMessage('已定位到节点');
        render();
      } else if (action === 'reload-flow') {
        reloadCurrentFlow();
      } else if (action === 'leave-subflow') {
        leaveSubflowTo(Number(target.getAttribute('data-depth')));
      } else if (action === 'leave-all') {
        leaveSubflowTo(0);
      } else if (action === 'toggle-mcp') {
        toggleMcp(target.getAttribute('data-server'));
      } else if (action === 'add-mcp') {
        state().addMcpTool(target.getAttribute('data-server'), target.getAttribute('data-tool'));
        refresh();
      } else if (action === 'enter-body') {
        state().enterGraph(target.getAttribute('data-node'));
        render();
      } else if (action === 'leave-graph') {
        state().leaveGraph(Number(target.getAttribute('data-depth')));
        render();
      } else if (action === 'issue') {
        state().jumpToIssue(Number(target.getAttribute('data-index')));
        tab('inspector');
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

    // 双击节点：分组/递归展开 body，子流打开它引用的那份定义（没有可展开的
    // 东西时保持双击前的作用，不报错）。只认画布里节点本体上的双击：节点操作条
    // （复制/展开/删除）和检查器里的「选中 X」按钮也带 data-action，点它们不该
    // 把画布导航走。
    root.addEventListener('dblclick', function (event) {
      var node = event.target.closest('.fv4-canvas [data-action="node"]');
      if (!node) return;
      if (event.target.closest('[data-action]') !== node) return;
      var id = node.getAttribute('data-node');
      var target = state().doubleClickTarget(id);
      if (!target) return;
      if (target.kind === 'graph') {
        if (state().enterGraph(id)) render();
        return;
      }
      enterSubflow(target.flow);
    });

    root.addEventListener('change', function (event) {
      var target = event.target;
      var action = target.getAttribute('data-action');
      var type = target.getAttribute('data-type');
      if (action === 'insert-expr') {
        var template = exprTemplate(target.value);
        target.value = '';
        var wrap = target.parentElement;
        var textarea = wrap
          ? wrap.querySelector(
              'textarea[data-action="map-value"], textarea[data-action="edge-when"], textarea[data-role="expr-text"]'
            )
          : null;
        if (textarea && template) replaceSelection(textarea, template);
        return;
      }
      if (action === 'set-wait-kind') {
        state().setNodeValue(
          target.getAttribute('data-node'),
          JSON.parse(target.getAttribute('data-path') || '[]'),
          'json',
          target.value === 'duration_ms' ? { duration_ms: 1000 } : { signal: '' }
        );
        refresh();
      } else if (action === 'set-node-id') {
        // 改名失败只提示；refresh 会把输入框还原成当前 id（#871）。
        state().renameNode(target.getAttribute('data-node'), target.value);
        refresh();
      } else if (action === 'set-node') {
        var path = JSON.parse(target.getAttribute('data-path') || '[]');
        var nodeValue = type === 'boolean' ? target.checked : target.value;
        setNode(target.getAttribute('data-node'), path, type, nodeValue);
      } else if (action === 'code-input') {
        state().applyCode(target.value);
        refresh();
      } else if (action === 'set-doc') {
        var raw = target.type === 'checkbox' ? (target.checked ? 'true' : 'false') : target.value;
        state().setDocValue(JSON.parse(target.getAttribute('data-path') || '[]'), type, raw);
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
      } else if (action === 'map-key-name') {
        // 字段名常驻文本框（#889）：回车或失焦提交，走与弹框改名同一条模型路径。
        commitMapKeyName(target);
      } else if (action === 'map-value') {
        var mapParsed = parseJsonField(target, target.getAttribute('data-mode') || 'expression');
        if (!mapParsed.ok) return;
        state().setMappingWhole(
          target.getAttribute('data-node'),
          target.getAttribute('data-section'),
          target.getAttribute('data-key'),
          mapParsed.value
        );
        refresh();
      } else if (action === 'human-schema-type') {
        var typeNode = target.getAttribute('data-node');
        var typeKey = target.getAttribute('data-key');
        state().updateHumanSchema(typeNode, function (schema) {
          var prop = schema.properties[typeKey];
          if (prop) prop.type = target.value;
        });
        refresh();
      } else if (action === 'human-schema-title') {
        var titleNode = target.getAttribute('data-node');
        var titleKey = target.getAttribute('data-key');
        var title = target.value.trim();
        state().updateHumanSchema(titleNode, function (schema) {
          var prop = schema.properties[titleKey];
          if (!prop) return;
          if (title) prop.title = title;
          else delete prop.title;
        });
        refresh();
      } else if (action === 'human-schema-required') {
        var requiredNode = target.getAttribute('data-node');
        var requiredKey = target.getAttribute('data-key');
        var checked = target.checked;
        state().updateHumanSchema(requiredNode, function (schema) {
          if (!schema.properties[requiredKey]) return;
          if (checked) {
            if (schema.required.indexOf(requiredKey) < 0) schema.required.push(requiredKey);
          } else {
            schema.required = schema.required.filter(function (item) {
              return item !== requiredKey;
            });
          }
        });
        refresh();
      } else if (action === 'human-schema-additional') {
        var additionalNode = target.getAttribute('data-node');
        var allowed = target.checked;
        state().updateHumanSchema(additionalNode, function (schema) {
          schema.additionalProperties = allowed;
        });
        refresh();
      } else if (action === 'human-schema-key') {
        var renameNode = target.getAttribute('data-node');
        var oldKey = target.getAttribute('data-old');
        var nextKey = target.value.trim();
        var renameTarget = state().node(renameNode);
        var renameProps =
          renameTarget && renameTarget.form && renameTarget.form.schema && renameTarget.form.schema.properties;
        if (!nextKey || nextKey === oldKey) {
          refresh();
        } else if (renameProps && typeof renameProps === 'object' && renameProps[nextKey]) {
          state().setMessage('字段 ' + nextKey + ' 已存在', true);
          refresh();
        } else {
          state().updateHumanSchema(renameNode, function (schema) {
            var prop = schema.properties[oldKey];
            var rebuilt = {};
            Object.keys(schema.properties).forEach(function (name) {
              if (name === oldKey) rebuilt[nextKey] = prop;
              else rebuilt[name] = schema.properties[name];
            });
            schema.properties = rebuilt;
            schema.required = schema.required.map(function (name) {
              return name === oldKey ? nextKey : name;
            });
          });
          refresh();
        }
      } else if (action === 'input-schema-type') {
        var inputTypeKey = target.getAttribute('data-key');
        var inputTypeKind = target.value;
        state().updateInputSchema(function (schema) {
          var prop = schema.properties[inputTypeKey];
          if (!prop || inputTypeKind === 'custom') return;
          schema.properties[inputTypeKey] = global.FlowV4Schema.inputFieldSchema(inputTypeKind, null, prop);
        });
        refresh();
      } else if (action === 'input-schema-file-source') {
        var inputSourceKey = target.getAttribute('data-key');
        var inputSource = target.value;
        state().updateInputSchema(function (schema) {
          var prop = schema.properties[inputSourceKey];
          if (!prop) return;
          schema.properties[inputSourceKey] = global.FlowV4Schema.inputFieldSchema('file', inputSource, prop);
        });
        refresh();
      } else if (action === 'input-schema-options') {
        var inputOptionsKey = target.getAttribute('data-key');
        var parsedOptions = [];
        String(target.value || '')
          .split(/[,，\n]/)
          .map(function (item) {
            return item.trim();
          })
          .forEach(function (item) {
            if (item && parsedOptions.indexOf(item) < 0) parsedOptions.push(item);
          });
        state().updateInputSchema(function (schema) {
          var prop = schema.properties[inputOptionsKey];
          if (!prop) return;
          var kind = global.FlowV4Schema.inputFieldKind(prop);
          if (kind === 'select') {
            prop.enum = parsedOptions.slice();
          } else if (kind === 'multiselect') {
            if (!prop.items || typeof prop.items !== 'object' || Array.isArray(prop.items)) {
              prop.items = { type: 'string' };
            }
            prop.items.type = 'string';
            prop.items.enum = parsedOptions.slice();
          }
        });
        refresh();
      } else if (action === 'input-schema-title') {
        var inputTitleKey = target.getAttribute('data-key');
        var inputTitle = target.value.trim();
        state().updateInputSchema(function (schema) {
          var prop = schema.properties[inputTitleKey];
          if (!prop || typeof prop !== 'object' || Array.isArray(prop)) return;
          if (inputTitle) prop.title = inputTitle;
          else delete prop.title;
        });
        refresh();
      } else if (action === 'input-schema-required') {
        var inputRequiredKey = target.getAttribute('data-key');
        var inputRequired = target.checked;
        state().updateInputSchema(function (schema) {
          if (!schema.properties[inputRequiredKey]) return;
          if (inputRequired) {
            if (schema.required.indexOf(inputRequiredKey) < 0) schema.required.push(inputRequiredKey);
          } else {
            schema.required = schema.required.filter(function (item) {
              return item !== inputRequiredKey;
            });
          }
        });
        refresh();
      } else if (action === 'input-schema-additional') {
        var inputAdditional = target.checked;
        state().updateInputSchema(function (schema) {
          schema.additionalProperties = inputAdditional;
        });
        refresh();
      } else if (action === 'input-schema-key') {
        var inputOldKey = target.getAttribute('data-old');
        var inputNextKey = target.value.trim();
        var currentInputProps =
          state().doc.doc.contract &&
          state().doc.doc.contract.input &&
          state().doc.doc.contract.input.properties;
        if (!inputNextKey || inputNextKey === inputOldKey) {
          refresh();
        } else if (
          currentInputProps &&
          typeof currentInputProps === 'object' &&
          currentInputProps[inputNextKey]
        ) {
          state().setMessage('字段 ' + inputNextKey + ' 已存在', true);
          refresh();
        } else {
          state().updateInputSchema(function (schema) {
            var prop = schema.properties[inputOldKey];
            var rebuilt = {};
            Object.keys(schema.properties).forEach(function (name) {
              if (name === inputOldKey) rebuilt[inputNextKey] = prop;
              else rebuilt[name] = schema.properties[name];
            });
            schema.properties = rebuilt;
            schema.required = schema.required.map(function (name) {
              return name === inputOldKey ? inputNextKey : name;
            });
          });
          refresh();
        }
      } else if (action === 'edge-when') {
        var whenParsed = parseJsonField(target, 'expression');
        if (!whenParsed.ok) return;
        state().setEdgeMapping(Number(target.getAttribute('data-edge')), 'when', whenParsed.value);
        refresh();
      }
    });

    // 画布：节点拖动、端口连线、空白平移、滚轮缩放。
    // 所有指针路径都只改必要的 DOM 节点并按帧合并；不整块重画 SVG。
    var canvas = $('fv4Canvas');
    var drag = null;
    canvas.addEventListener('pointerdown', function (event) {
      if (event.button !== undefined && event.button !== 0) return;
      // 新的手势开始：上一轮拖动留下的 click 抑制到这里失效。
      canvasClickSuppressedUntil = 0;
      // 工具条、面包屑和按钮都由 click 委托处理。若在这里顺手启动平移，
      // 手抖 1px 就会重绘画布，把按钮从指针下面换掉，click 永远到不了。
      if (event.target.closest('.fv4-canvas-head, button, .fv4-tool, .fv4-edge-delete, [data-action="edge"]')) {
        return;
      }
      var port = event.target.closest('[data-port="out"]');
      if (port) {
        var rect = cachedCanvasRect();
        var point = worldPointIn(event, rect);
        state().beginConnect(port.getAttribute('data-node'), point.x, point.y);
        paintConnect();
        drag = { kind: 'connect', rect: rect };
        event.preventDefault();
        return;
      }
      var node = event.target.closest('[data-action="node"]');
      if (node) {
        // 已有一条待连的线：这次点击由 click 委托完成连线，不启动节点拖动。
        if (state().connect) return;
        var rect = canvasRect();
        var world = worldPointIn(event, rect);
        var id = node.getAttribute('data-node');
        var position = state().nodePosition(id);
        state().selectNode(id);
        // 选中只切换类名和检查器，画布 DOM 不动：指针下面的节点得以保留，
        // 后续 click 才能派发到同一个元素上。
        schedulePaint('selection');
        drag = {
          kind: 'node',
          id: id,
          startX: world.x,
          startY: world.y,
          clientX: event.clientX,
          clientY: event.clientY,
          moved: false,
          originX: position.x,
          originY: position.y,
          rect: rect
        };
        return;
      }
      drag = { kind: 'pan', startX: event.clientX, startY: event.clientY };
    });
    document.addEventListener('pointermove', function (event) {
      if (!drag || !EDITOR || !EDITOR.state) return;
      if (drag.kind === 'node') {
        // 点击不拖动不写 layout；只有超过 3px 才进入拖动，避免点节点就跳位。
        if (!drag.moved) {
          if (
            Math.abs(event.clientX - drag.clientX) < 3 &&
            Math.abs(event.clientY - drag.clientY) < 3
          ) {
            return;
          }
          drag.moved = true;
        }
        var world = worldPointIn(event, drag.rect);
        state().moveNode(
          drag.id,
          drag.originX + (world.x - drag.startX),
          drag.originY + (world.y - drag.startY)
        );
        schedulePaint('canvas');
      } else if (drag.kind === 'connect') {
        var point = worldPointIn(event, drag.rect);
        state().updateConnect(point.x, point.y);
        paintConnect();
      } else if (drag.kind === 'pan') {
        state().panBy(event.clientX - drag.startX, event.clientY - drag.startY);
        drag.startX = event.clientX;
        drag.startY = event.clientY;
        schedulePaint('viewport');
      }
    });
    document.addEventListener('pointerup', function (event) {
      if (!drag || !EDITOR || !EDITOR.state) return;
      var current = drag;
      drag = null;
      if (current.kind === 'connect') {
        var target = event.target.closest('[data-node]');
        if (target) {
          state().connectTo(target.getAttribute('data-node'));
          state().validate();
        }
        canvasClickSuppressedUntil = Date.now();
        render();
      } else if (current.kind === 'node') {
        if (!current.moved) return;
        canvasClickSuppressedUntil = Date.now();
        state().validate();
        render();
      }
    });
    canvas.addEventListener('wheel', function (event) {
      event.preventDefault();
      if (event.ctrlKey || event.metaKey) {
        var rect = cachedCanvasRect();
        state().zoomAt(event.deltaY < 0 ? 1.08 : 0.93, {
          x: event.clientX - rect.left,
          y: event.clientY - rect.top
        });
      } else if (event.shiftKey) {
        state().panBy(-event.deltaY, 0);
      } else {
        state().panBy(-event.deltaX, -event.deltaY);
      }
      // 滚轮只改视口 transform：逐个事件重建 SVG 是卡顿的主因。
      schedulePaint('viewport');
    }, { passive: false });

    root.addEventListener('input', function (event) {
      var input = event.target;
      // 参数映射弹框的新字段名存进草稿（#877）：被拒后重绘还能看见刚输的名字。
      if (input && input.matches && input.matches('input[data-role="map-draft"]')) {
        state().setMapDraftName(input.value);
      }
      if (input && input.matches && input.matches('input[data-role="map-key-edit"]')) {
        state().setKeyEditName(input.value);
      }
      if (input && input.getAttribute) {
        var inputAction = input.getAttribute('data-action');
        var inputMode = input.getAttribute('data-mode');
        if (inputAction === 'edge-when' || (inputAction === 'map-value' && inputMode === 'expression')) {
          suggestExpr(input);
        }
      }
      if (event.target && event.target.id === 'fv4Search') {
        var value = event.target.value;
        state().setQuery(value);
        setPane('fv4Catalog', viewOf().catalog(state()));
        // 重绘包含搜索框自身，恢复焦点与光标才能连续输入。
        var search = $('fv4Search');
        if (search) {
          search.focus();
          try {
            search.setSelectionRange(value.length, value.length);
          } catch (ignored) {
            // 非 text 输入在旧浏览器上不支持 selection，忽略。
          }
        }
      }
    });

    root.addEventListener('dragstart', function (event) {
      var mcpRow = event.target.closest('[data-row="mcp"]');
      var flowRow = event.target.closest('[data-row="flow"]');
      var row = mcpRow || flowRow || event.target.closest('[data-uses],[data-kind]');
      if (!row || !event.dataTransfer) return;
      var payload;
      if (mcpRow) {
        payload = {
          mcp: true,
          server: mcpRow.getAttribute('data-server') || '',
          tool: mcpRow.getAttribute('data-tool') || ''
        };
      } else if (flowRow) {
        payload = { subflow: flowRow.getAttribute('data-flow') || '' };
      } else {
        payload = {
          uses: row.getAttribute('data-uses') || '',
          kind: row.getAttribute('data-kind') || 'task'
        };
      }
      event.dataTransfer.setData('text/plain', JSON.stringify(payload));
      event.dataTransfer.effectAllowed = 'copy';
    });

    canvas.addEventListener('dragover', function (event) {
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
    });

    canvas.addEventListener('drop', function (event) {
      event.preventDefault();
      var raw = event.dataTransfer ? event.dataTransfer.getData('text/plain') : '';
      var payload;
      try {
        payload = JSON.parse(raw || '{}');
      } catch (parseError) {
        return;
      }
      var rect = canvasRect();
      var point = state().toWorld(event.clientX - rect.left, event.clientY - rect.top);
      if (payload.mcp) state().addMcpTool(payload.server, payload.tool, point.x, point.y);
      else if (payload.subflow) state().addSubflowNode(payload.subflow, point.x, point.y);
      else state().addFromRow(payload, point.x, point.y);
      refresh();
    });

    // 参数映射：把「可引用字段」拖到字段行上，直接写成 $from。左列字段行与
    // 目录里的可引用字段走同一条拖放路径（#877）。
    root.addEventListener('dragstart', function (event) {
      var source = event.target.closest ? event.target.closest('[data-action="map-source"]') : null;
      if (!source || !event.dataTransfer) return;
      event.dataTransfer.setData(
        'text/plain',
        JSON.stringify({ pointer: source.getAttribute('data-pointer') })
      );
      event.dataTransfer.effectAllowed = 'copy';
      source.classList.add('fv4-map-dragging');
    });
    root.addEventListener('dragend', function (event) {
      var source = event.target.closest ? event.target.closest('[data-action="map-source"]') : null;
      if (source) source.classList.remove('fv4-map-dragging');
    });
    root.addEventListener('dragover', function (event) {
      var target = event.target.closest('[data-map-target]');
      if (!target) return;
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
      target.classList.add('fv4-map-over');
    });
    root.addEventListener('dragleave', function (event) {
      var target = event.target.closest ? event.target.closest('[data-map-target]') : null;
      if (target) target.classList.remove('fv4-map-over');
    });
    root.addEventListener('drop', function (event) {
      var target = event.target.closest('[data-map-target]');
      if (!target) return;
      event.preventDefault();
      target.classList.remove('fv4-map-over');
      var raw = event.dataTransfer ? event.dataTransfer.getData('text/plain') : '';
      var payload;
      try {
        payload = JSON.parse(raw || '{}');
      } catch (parseError) {
        return;
      }
      if (!payload.pointer) return;
      state().setMappingField(
        target.getAttribute('data-node'),
        target.getAttribute('data-section'),
        target.getAttribute('data-key'),
        payload.pointer
      );
      refresh();
    });

    root.addEventListener('keydown', function (event) {
      // 弹框里的新增字段草稿：Enter 提交，Esc 取消（#877）。
      var draftInput =
        event.target && event.target.matches
          ? event.target.matches('input[data-role="map-draft"]')
          : false;
      if (draftInput && event.key === 'Enter') {
        event.preventDefault();
        commitMapDraft();
        return;
      }
      if (draftInput && event.key === 'Escape') {
        event.preventDefault();
        state().cancelMapField();
        render();
        return;
      }
      var keyName =
        event.target && event.target.matches
          ? event.target.matches('input[data-role="map-key-name"]')
          : false;
      if (keyName && event.key === 'Enter') {
        // 回车只负责离开输入框：change 由失焦（或回车本身）派发一次，别在这里
        // 再提交一遍——旧元素还带着旧 data-key，二次改名会报「字段不存在」。
        event.preventDefault();
        event.target.blur();
        return;
      }
      if (keyName && event.key === 'Escape') {
        // 放弃这次输入：还原成文档里的旧名字再离开，不写文档。
        event.preventDefault();
        event.target.value = event.target.getAttribute('data-key');
        event.target.blur();
        return;
      }
      var keyInput =
        event.target && event.target.matches
          ? event.target.matches('input[data-role="map-key-edit"]')
          : false;
      if (keyInput && event.key === 'Enter') {
        event.preventDefault();
        commitKeyEdit(event.target);
        return;
      }
      if (keyInput && event.key === 'Escape') {
        event.preventDefault();
        state().cancelKeyEdit();
        render();
        return;
      }
      // 映射弹框的行现在是 div + role=button：补上 Enter/Space 与按钮等价。
      // 只在事件目标就是行本身时转 click；行里嵌套的「＋」「×」按钮与
      // input/select/textarea 有自己的键盘语义，不能被整行点击劫持（#886）。
      var mapRow =
        event.target && event.target.closest
          ? event.target.closest('[data-action="map-source"],[data-action="map-target"]')
          : null;
      if (mapRow && mapRow === event.target && (event.key === 'Enter' || event.key === ' ')) {
        event.preventDefault();
        mapRow.click();
        return;
      }
      if (event.key !== 'Enter' && event.key !== ' ') return;
      var addButton = event.target.closest
        ? event.target.closest('[data-action="add-row"]')
        : null;
      if (addButton) {
        event.preventDefault();
        if (addButton.getAttribute('data-add-subflow')) {
          state().addSubflowNode(addButton.getAttribute('data-add-subflow'));
        } else if (addButton.getAttribute('data-add-mcp')) {
          state().addMcpTool(
            addButton.getAttribute('data-add-server'),
            addButton.getAttribute('data-add-tool')
          );
        } else if (addButton.getAttribute('data-add-uses')) {
          state().addFromRow({ uses: addButton.getAttribute('data-add-uses') });
        } else {
          state().addNode(addButton.getAttribute('data-add-kind'));
        }
        refresh();
        return;
      }
      var row = event.target.closest ? event.target.closest('[data-row]') : null;
      if (!row) return;
      event.preventDefault();
      var rowKind = row.getAttribute('data-row');
      state().selectRow(
        rowKind,
        rowKind === 'mcp'
          ? row.getAttribute('data-server') + '/' + row.getAttribute('data-tool')
          : row.getAttribute('data-uses') || row.getAttribute('data-kind')
      );
      setPane('fv4Catalog', viewOf().catalog(state()));
    });

    document.addEventListener('focusout', function (event) {
      var target = event.target;
      if (!target || !target.matches || !target.matches('input,textarea')) return;
      var next = event.relatedTarget;
      if (next && next.closest && next.closest('.fv4-expr-suggest')) return;
      global.setTimeout(hideExprSuggest, 120);
    });

    document.addEventListener('keydown', function (event) {
      // 补全面板可能飘在编辑器关掉之后，Esc 先收它（#866）。
      if (event.key === 'Escape') {
        var openSuggest = $('fv4ExprSuggest');
        if (openSuggest && !openSuggest.hidden) {
          hideExprSuggest();
          return;
        }
      }
      if (!EDITOR || !EDITOR.state || $('fv4Editor').classList.contains('hidden')) return;
      if (event.key === 'Escape') {
        var helpPanel = $('fv4ExprHelp');
        if (helpPanel && !helpPanel.hidden) {
          helpPanel.hidden = true;
          return;
        }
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
          error('导入失败：' + parseError.message);
        }
      };
      reader.readAsText(file);
      event.target.value = '';
    });
    if (typeof global.addEventListener === 'function') {
      global.addEventListener('resize', function () {
        canvasRectCache = null;
        if (EDITOR && EDITOR.state && EDITOR.state.mapDialog) drawMapWires();
      });
    }
  }

  function leaveSubflowTo(depth) {
    var instance = state();
    if (!instance) return;
    var keep = Math.max(0, Math.floor(Number(depth) || 0));
    var popped = instance.subflowStack.slice(keep);
    var dirty = popped.some(function (frame) {
      return frame.doc.dirty;
    });
    if (dirty) {
      if (typeof global.confirmAction === 'function') {
        global
          .confirmAction({
            title: '放弃未保存的改动？',
            message: '当前子流有未保存的修改，返回会丢掉这些改动。',
            confirmLabel: '放弃并返回'
          })
          .then(function (ok) {
            if (ok) {
              instance.leaveSubflowTo(keep);
              refresh();
            }
          });
        return;
      }
      if (!global.confirm('当前子流有未保存修改，仍要返回？')) return;
    }
    instance.leaveSubflowTo(keep);
    refresh();
  }

  function enterSubflow(flow) {
    var instance = state();
    if (!instance) return;
    if (!flow) {
      instance.setMessage('请先在属性面板选择子流', true);
      render();
      return;
    }
    if (typeof global.api !== 'function') {
      instance.setMessage('子流定义需要控制面 API', true);
      render();
      return;
    }
    global
      .api('/api/v1/flows/' + encodeURIComponent(flow) + '/definition')
      .then(function (record) {
        if (!EDITOR || EDITOR.state !== instance) return;
        var revision = record && record.revision ? record.revision : null;
        instance.enterSubflowDoc(flow, record && (record.definition || record), revision);
        instance.validate();
        render();
      })
      .catch(function (failure) {
        instance.setMessage(
          '子流加载失败：' + (failure && failure.message ? failure.message : failure),
          true
        );
        render();
      });
  }

  function toggleMcp(server) {
    var instance = state();
    if (!instance) return;
    if (instance.mcpOpen[server] || instance.mcpTools[server]) {
      instance.toggleMcpServer(server);
      render();
      return;
    }
    if (typeof global.api !== 'function' || mcpRequests[server]) return;
    mcpRequests[server] = true;
    global
      .api('/api/v1/mcp/tools', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ server: server })
      })
      .then(function (body) {
        if (!EDITOR || EDITOR.state !== instance) return;
        instance.setMcpTools(server, body && Array.isArray(body.tools) ? body.tools : []);
        instance.toggleMcpServer(server);
        render();
      })
      .catch(function (failure) {
        instance.setMessage(
          'MCP 工具加载失败：' + (failure && failure.message ? failure.message : failure),
          true
        );
        render();
      })
      .then(function () {
        mcpRequests[server] = false;
      });
  }

  function loadMcp(instance) {
    if (typeof global.api !== 'function') return;
    global
      .api('/api/v1/mcp/servers')
      .then(function (body) {
        if (!EDITOR || EDITOR.state !== instance) return;
        instance.setMcpServers(body && Array.isArray(body.servers) ? body.servers : []);
        render();
      })
      .catch(function () {
        // MCP 是可选目录：拉不到就只保留能力目录，不阻塞编辑器。
      });
  }

  function loadCatalog(instance) {
    if (typeof global.api !== 'function') return;
    global
      .api('/api/v1/flows/targets')
      .then(function (body) {
        if (!EDITOR || EDITOR.state !== instance) return;
        instance.setCatalog(body && Array.isArray(body.targets) ? body.targets : []);
        render();
      })
      .catch(function (failure) {
        if (!EDITOR || EDITOR.state !== instance) return;
        instance.setMessage(
          '能力目录加载失败：' + (failure && failure.message ? failure.message : failure),
          true
        );
        render();
      });
  }

  function loadFlows(instance) {
    if (typeof global.api !== 'function') return;
    global
      .api('/api/v1/flows')
      .then(function (body) {
        if (!EDITOR || EDITOR.state !== instance) return;
        // /api/v1/flows 直接返回数组；兼容旧投影的 {flows: []} 形状。
        instance.setFlows(
          Array.isArray(body) ? body : body && Array.isArray(body.flows) ? body.flows : []
        );
        render();
      })
      .catch(function () {
        // 流列表加载失败不阻塞编辑；仍可手动填 flow id。
      });
  }

  /// 画布「刷新」：从控制面重新载入当前文档，丢弃本地改动；子流与根文档共用。
  function reloadCurrentFlow() {
    var instance = state();
    if (!instance) return;
    var id = String(instance.doc.doc.id || '').trim();
    if (!id) {
      instance.setMessage('当前文档没有流 id，无法刷新', true);
      render();
      return;
    }
    function load() {
      global
        .api('/api/v1/flows/' + encodeURIComponent(id) + '/definition')
        .then(function (record) {
          if (!EDITOR || EDITOR.state !== instance) return;
          var definition = record && record.definition !== undefined ? record.definition : record;
          var revision = record && record.revision ? record.revision : null;
          instance.doc = new global.FlowV4Model.FlowV4Doc(definition, { revision: revision });
          instance.graphPath = [];
          instance.selection = null;
          instance.connect = null;
          instance.issues = [];
          instance.remoteIssues = [];
          instance.remoteFor = '';
          instance.validationSource = 'local';
          instance.validate();
          instance.setMessage('已刷新 ' + id);
          render();
        })
        .catch(function (failure) {
          if (!EDITOR || EDITOR.state !== instance) return;
          instance.setMessage(
            '刷新失败：' + (failure && failure.message ? failure.message : failure),
            true
          );
          render();
        });
    }
    if (instance.docDirty()) {
      var message = '刷新会丢弃当前文档未保存的改动。';
      if (typeof global.confirmAction === 'function') {
        global
          .confirmAction({ title: '刷新并丢弃改动？', message: message, confirmLabel: '刷新' })
          .then(function (ok) {
            if (ok) load();
          });
        return;
      }
      if (!global.confirm(message)) return;
    }
    load();
  }

  function open(input, options) {
    var shell = $('fv4Editor');
    if (!shell) return null;
    bind();
    var previous = EDITOR && EDITOR.options ? EDITOR.options : null;
    var activeOptions = options || previous || {};
    if (!activeOptions.validate && typeof global.api === 'function') {
      activeOptions.validate = function (doc) {
        return global
          .api('/api/v1/flows/validate', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify(doc)
          })
          .then(function (result) {
            return ((result && result.issues) || []).map(function (issue) {
              return {
                code: issue.code || 'flow.validate',
                path: issue.path || '',
                detail: issue.detail || issue.message || ''
              };
            });
          });
      };
    }
    // revision 只属于这一次打开：不能从上一份文档的 options 继承，否则导入/新建
    // 会把别人的版本号当成自己的 If-Match 发出去。
    var stateOptions = Object.assign({}, activeOptions, {
      revision: options && options.revision ? options.revision : null
    });
    var stateInstance = new global.FlowV4Interaction.FlowV4EditorState(
      input === undefined ? undefined : input,
      stateOptions
    );
    // 窄屏默认先给列表，避免一进来是一片空白画布。
    if (typeof global.innerWidth === 'number' && global.innerWidth <= 900) {
      stateInstance.setMobileTab('left');
    }
    if (EDITOR && EDITOR.remoteTimer) clearRemoteTimer();
    EDITOR = {
      state: stateInstance,
      options: activeOptions,
      validateSeq: 0,
      remoteFingerprint: '',
      remoteTimer: null
    };
    if (!stateInstance.catalog || !stateInstance.catalog.length) loadCatalog(stateInstance);
    if (!stateInstance.flows || !stateInstance.flows.length) loadFlows(stateInstance);
    loadMcp(stateInstance);
    shell.classList.remove('hidden');
    document.documentElement.classList.add('fe-open');
    render();
    return stateInstance;
  }


  function close(force) {
    var shell = $('fv4Editor');
    if (!shell || shell.classList.contains('hidden')) return;
    if (EDITOR && EDITOR.remoteTimer) {
      clearRemoteTimer();
    }
    if (!force && state() && state().docDirty()) {
      var instance = state();
      var dirtyCount =
        (instance.doc.dirty ? 1 : 0) +
        instance.subflowStack.filter(function (frame) {
          return frame.doc.dirty;
        }).length;
      var message = '有 ' + dirtyCount + ' 份流定义还没保存，关闭编辑器会丢掉这些改动。';
      if (typeof global.confirmAction === 'function') {
        global
          .confirmAction({
            title: '放弃未保存的改动？',
            message: message,
            confirmLabel: '放弃并关闭'
          })
          .then(function (ok) {
            if (ok) close(true);
          });
        return;
      }
      if (!global.confirm(message)) return;
    }
    shell.classList.add('hidden');
    document.documentElement.classList.remove('fe-open');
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
    instance.setMessage(
      instance.subflowStack.length ? '已导出子流 JSON（根图需返回后导出）' : '已导出 JSON'
    );
    render();
  }

  function saveToServer() {
    var instance = state();
    if (!instance) return Promise.resolve(false);
    var document = instance.doc.doc || {};
    var id = String(document.id || '').trim();
    if (!id) {
      error('文档 id 为空，无法保存');
      return Promise.resolve(false);
    }
    if (typeof global.api !== 'function') {
      error('保存需要控制面 API');
      return Promise.resolve(false);
    }
    // 保存路径仍用当前 issues 拦截：先校验再 PUT，不把已知坏文档发出去。
    instance.validate();
    if (instance.issues.length) {
      instance.setMessage(
        '保存前校验未通过：先修 ' + instance.issues.length + ' 个问题',
        true
      );
      render();
      tab('issues');
      return Promise.resolve(false);
    }
    var headers = { 'content-type': 'application/json' };
    // 改了文档 id 就是原地改名：旧 revision 属于旧 id，不能拿去比新 id 的
    // 版本；新的定义与 id 一次提交给 rename，服务端写成功后才删旧文件。
    var from = instance.doc.loadedId || '';
    var renaming = !!from && from !== id;
    if (renaming && instance.subflowStack.length) {
      instance.setMessage('子流改名请在根图里做：父节点还引用着旧 id', true);
      render();
      return Promise.resolve(false);
    }
    var ifMatch = instance.doc.ifMatch(renaming ? from : id);
    if (ifMatch) headers['if-match'] = ifMatch;
    error('');
    instance.setMessage(renaming ? '改名中…' : '保存中…');
    render();
    instance.doc.normalizeLayout();
    var endpoint = renaming
      ? '/api/v1/flows/' + encodeURIComponent(from) + '/rename'
      : '/api/v1/flows/' + encodeURIComponent(id) + '/definition';
    var body = renaming
      ? '{"to":' + JSON.stringify(id) + ',"definition":' + instance.doc.toText() + '}'
      : instance.doc.toText();
    return global
      .api(endpoint, {
        method: renaming ? 'POST' : 'PUT',
        headers: headers,
        body: body
      })
      .then(function (saved) {
        var revision = saved && (saved.revision || saved.etag);
        if (revision !== undefined) {
          instance.doc.markSaved(revision);
          instance.setMessage(renaming ? '已改名 ' + from + ' → ' + id : '已保存 ' + id);
          if (renaming) loadFlows(instance);
          render();
          return true;
        }
        return global
          .api('/api/v1/flows/' + encodeURIComponent(id) + '/definition')
          .then(function (found) {
            instance.doc.markSaved(found && found.revision);
            instance.setMessage(renaming ? '已改名 ' + from + ' → ' + id : '已保存 ' + id);
            if (renaming) loadFlows(instance);
            render();
            return true;
          })
          .catch(function () {
            instance.doc.markSaved();
            instance.setMessage(
              (renaming ? '已改名 ' + from + ' → ' + id : '已保存 ' + id) + '（revision 未刷新）'
            );
            if (renaming) loadFlows(instance);
            render();
            return true;
          });
      })
      .catch(function (failure) {
        var detail =
          (failure && failure.data && failure.data.message) ||
          (failure && failure.message) ||
          String(failure);
        if (String(detail).indexOf('missing field `schema`') >= 0) {
          detail += '（当前控制面仍按旧定义格式校验；v4 控制面接线前请先导出 JSON）';
        }
        instance.setMessage('保存失败：' + detail, true);
        render();
        return false;
      });
  }

  function openFile() {
    $('fv4File').click();
  }

  function validate() {
    var instance = state();
    if (!instance) return Promise.resolve([]);
    instance.validate();
    render();
    if (instance.issues.length) tab('issues');
    var transport = remoteTransport();
    if (!transport) {
      instance.setValidationLocal();
      render();
      return Promise.resolve(instance.issues);
    }
    var fingerprint = instance.doc.contentText();
    EDITOR.remoteFingerprint = fingerprint;
    var seq = ++EDITOR.validateSeq;
    return Promise.resolve(transport(instance.doc.toJSON()))
      .then(function (issues) {
        if (EDITOR && EDITOR.state === instance && seq === EDITOR.validateSeq) {
          if (instance.doc.contentText() === fingerprint) instance.setRemoteIssues(issues || []);
          render();
          if (instance.issues.length) tab('issues');
        }
        return instance.issues;
      })
      .catch(function () {
        if (EDITOR && EDITOR.state === instance && seq === EDITOR.validateSeq) {
          instance.setValidationOffline();
          render();
          tab('issues');
        }
        return instance.issues;
      });
  }

  global.FlowV4Editor = {
    open: open
  };

  // 页面把「要打开的文档 + revision」从这里传进来；参数必须转交，否则
  // 编排页打开已有流会得到空 demo 文档。
  global.openFlowV4Editor = function (input, options) {
    return open(input, options);
  };
  global.FlowV4EditorClose = close;
  global.FlowV4EditorExpressionHelp = expressionHelp;
  global.FlowV4EditorToggleCode = function () {
    if (!EDITOR || !EDITOR.state) return;
    EDITOR.state.toggleCode();
    render();
  };

  global.FlowV4EditorSave = save;
  global.FlowV4EditorSaveToServer = saveToServer;
  global.FlowV4EditorOpenFile = openFile;
  global.FlowV4EditorValidate = validate;
})(typeof globalThis !== 'undefined' ? globalThis : this);
