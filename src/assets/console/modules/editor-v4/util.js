// editor-v4 的共用小工具（P2-A）。
//
// editor-v4 的四个模块共享同一份对象判断、深拷贝、issue 形状与节点遍历；
// 各写一份会在 P2-B 接进来后漂移。按 manifest 顺序最先加载。
(function (global) {
  'use strict';

  function isObject(value) {
    return !!value && typeof value === 'object' && !Array.isArray(value);
  }

  function clone(value) {
    return value === undefined ? undefined : JSON.parse(JSON.stringify(value));
  }

  function issue(path, code, detail) {
    return { path: path, code: code, detail: detail };
  }

  // 深度优先遍历 graph 里的节点，body 是完整 graph（region / recursion）。
  // 节点 id 收集、body id 收集、四处的「id 全定义唯一」判断共用这一份（#875）。
  function eachNode(graph, visit) {
    if (!isObject(graph) || !Array.isArray(graph.nodes)) return;
    graph.nodes.forEach(function (node) {
      visit(node);
      if (node && isObject(node.body)) eachNode(node.body, visit);
    });
  }

  // 深度优先遍历任意 JSON 值里的字符串叶子：`visit(text)` 返回非 undefined
  // 时就地替换。指针改写（model.renameNode）与指针校查（validate.pointerIssues）
  // 是同一个遍历，`skip(key)` 用来跳过由别的遍历负责的子树（body，#875）。
  function eachString(value, visit, skip) {
    if (Array.isArray(value)) {
      value.forEach(function (each, index) {
        if (typeof each === 'string') {
          var next = visit(each);
          if (next !== undefined) value[index] = next;
        } else {
          eachString(each, visit, skip);
        }
      });
      return;
    }
    if (isObject(value)) {
      Object.keys(value).forEach(function (key) {
        if (skip && skip(key)) return;
        var each = value[key];
        if (typeof each === 'string') {
          var next = visit(each);
          if (next !== undefined) value[key] = next;
        } else {
          eachString(each, visit, skip);
        }
      });
    }
  }

  // 能进 body 的节点种类（region / recursion）：画布操作条、属性面板的「展开」
  // 与双击下钻共用这一份判断，别在三个地方各写一遍 `kind === 'x' || …`。
  function isNestedKind(kind) {
    return kind === 'region' || kind === 'recursion';
  }

  global.FlowV4Util = {
    isObject: isObject,
    clone: clone,
    issue: issue,
    eachNode: eachNode,
    eachString: eachString,
    isNestedKind: isNestedKind
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
