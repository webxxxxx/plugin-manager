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
  function eachNode(graph, visit) {
    if (!isObject(graph) || !Array.isArray(graph.nodes)) return;
    graph.nodes.forEach(function (node) {
      visit(node);
      if (node && isObject(node.body)) eachNode(node.body, visit);
    });
  }

  global.FlowV4Util = {
    isObject: isObject,
    clone: clone,
    issue: issue,
    eachNode: eachNode
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
