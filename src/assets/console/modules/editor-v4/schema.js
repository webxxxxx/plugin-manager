// flow/2.0 编辑器的节点属性 schema 表（P2-A）。
//
// 这是一份纯数据：P2-B 的检查器按它渲染表单，validate.js 按它做必填/类型
// 校验，两边没有第二套字段表。字段 key 与 src/flow/doc.rs 的 serde 名字一致；
// 这里只描述编辑器能改的部分，后端 flow validate 仍是权威。
(function (global) {
  'use strict';

  var NODE_KINDS = ['task', 'value', 'region', 'subflow', 'recursion', 'human', 'wait', 'opaque'];

  var KIND_LABELS = {
    task: '能力调用',
    value: '值',
    region: '区域',
    subflow: '子流',
    recursion: '递归',
    human: '人工',
    wait: '等待',
    opaque: '不透明'
  };

  // 所有节点共有；顺序就是检查器里的字段顺序。
  var COMMON_FIELDS = [
    {
      key: 'id',
      label: '节点 id',
      type: 'string',
      required: true,
      help: '全图唯一；进 JSON Pointer 与事件，保存后不宜改'
    },
    {
      key: 'join',
      label: '汇合',
      type: 'join',
      default: 'all',
      help: 'all / any / quorum(n) / best_effort / no_failure'
    },
    {
      key: 'on_error',
      label: '失败处理',
      type: 'enum',
      values: ['fail', 'continue'],
      default: 'fail'
    },
    {
      key: 'extensions',
      label: '扩展',
      type: 'json',
      help: '注释型字段，不参与执行'
    }
  ];

  var POLICY_FIELDS = [
    { key: 'timeout_secs', label: '超时（秒）', type: 'integer', min: 1 },
    {
      key: 'retry',
      label: '重试',
      type: 'object',
      fields: [
        { key: 'attempts', label: '总派发次数', type: 'integer', min: 1, max: 255 },
        { key: 'backoff_ms', label: '退避（ms）', type: 'integer', min: 0 }
      ]
    },
    {
      key: 'cache',
      label: '缓存',
      type: 'object',
      fields: [{ key: 'ttl_ms', label: 'TTL（ms）', type: 'integer', min: 0 }]
    },
    { key: 'gate', label: '人工闸门', type: 'boolean' },
    {
      key: 'stream',
      label: '流策略',
      type: 'object',
      open: true,
      help: 'collect / fold；形状由后端校验，这里只要求对象'
    }
  ];

  var GRAPH_FIELD = { key: 'body', label: 'body 图', type: 'graph', required: false };

  // subflow 只执行 timeout/retry；cache/gate/stream 由加载期拒绝，不放进表单。
  var SUBFLOW_POLICY_FIELDS = POLICY_FIELDS.slice(0, 2);

  var KIND_FIELDS = {
    task: [
      {
        key: 'uses',
        label: '能力需求',
        type: 'uses',
        required: true,
        help: '<capability>@<major>，例如 http.get@1；provider 由 run 起点 bindings 解析'
      },
      { key: 'in', label: '输入映射', type: 'mapping', default: {} },
      { key: 'out', label: '输出映射', type: 'mapping' },
      { key: 'policy', label: '调用策略', type: 'object', fields: POLICY_FIELDS }
    ],
    value: [{ key: 'out', label: '输出映射', type: 'mapping', required: true }],
    region: [
      {
        key: 'mode',
        label: '模式',
        type: 'enum',
        values: ['sequence', 'parallel', 'map', 'loop'],
        required: true,
        default: 'sequence'
      },
      { key: 'over', label: '遍历映射', type: 'mapping', help: 'map 模式必填' },
      { key: 'max', label: '最大次数', type: 'integer', min: 1, max: 1000 },
      { key: 'parallel', label: '并行度', type: 'integer', min: 1, max: 64 },
      { key: 'max_failures', label: '容忍失败数', type: 'integer', min: 0 },
      GRAPH_FIELD,
      { key: 'out', label: '输出映射', type: 'mapping' },
      {
        key: 'until',
        label: '循环条件',
        type: 'mapping',
        expressionSchema: { type: 'boolean' },
        help: 'loop 模式必填'
      },
      { key: 'state', label: '循环状态', type: 'mapping' },
      { key: 'next', label: '下一轮输入', type: 'mapping' },
      { key: 'interval_ms', label: '循环间隔（ms）', type: 'integer', min: 0 }
    ],
    subflow: [
      { key: 'flow', label: '子流 id', type: 'string', required: true },
      { key: 'version', label: '版本', type: 'string' },
      { key: 'in', label: '输入映射', type: 'mapping', default: {} },
      { key: 'out', label: '输出映射', type: 'mapping' },
      { key: 'policy', label: '调用策略', type: 'object', fields: POLICY_FIELDS }
    ],
    recursion: [
      {
        key: 'mode',
        label: '模式',
        type: 'enum',
        values: ['iterate', 'recurse'],
        required: true,
        default: 'iterate'
      },
      { key: 'in', label: '首轮状态', type: 'mapping' },
      { key: 'max', label: '最大轮数', type: 'integer', min: 1 },
      { key: 'max_depth', label: '最大深度（recurse）', type: 'integer', min: 1, max: 64 },
      { key: 'max_calls', label: '总调用上限', type: 'integer', min: 1, max: 10000 },
      { key: 'base', label: '初始值', type: 'mapping' },
      { key: 'base_out', label: '初始值映射', type: 'mapping' },
      { key: 'measure', label: '度量', type: 'mapping' },
      {
        key: 'until',
        label: '结束条件',
        type: 'mapping',
        expressionSchema: { type: 'boolean' }
      },
      { key: 'next', label: '下一轮', type: 'mapping' },
      { key: 'combine', label: '合并结果', type: 'mapping' },
      GRAPH_FIELD,
      { key: 'out', label: '输出映射', type: 'mapping' }
    ],
    human: [
      {
        key: 'form',
        label: '表单',
        type: 'object',
        required: true,
        fields: [{ key: 'schema', label: '表单 schema', type: 'json', required: true }]
      },
      { key: 'timeout_secs', label: '超时（秒）', type: 'integer', min: 1 },
      {
        key: 'on_timeout',
        label: '超时处理',
        type: 'enum',
        values: ['fail', 'cancel'],
        default: 'fail'
      },
      { key: 'out', label: '输出映射', type: 'mapping' }
    ],
    wait: [
      {
        key: 'for',
        label: '等待',
        type: 'wait_for',
        required: true,
        help: '{duration_ms} 或 {signal}'
      }
    ],
    opaque: [
      {
        key: 'origin',
        label: '来源',
        type: 'object',
        required: true,
        fields: [
          { key: 'format', label: '格式', type: 'string', required: true },
          { key: 'type', label: '类型', type: 'string', required: true },
          { key: 'digest', label: '摘要', type: 'string' }
        ]
      }
    ]
  };

  var EDGE_FIELDS = [
    { key: 'from', label: '起点', type: 'string', required: true },
    { key: 'to', label: '终点', type: 'string', required: true },
    {
      key: 'on',
      label: '条件',
      type: 'enum',
      values: ['success', 'failure', 'skipped', 'settled'],
      default: 'success'
    },
    { key: 'when', label: '附加条件', type: 'mapping' },
    { key: 'port', label: '端口', type: 'string' }
  ];

  var clone = global.FlowV4Util.clone;

  function fieldsOf(kind) {
    if (NODE_KINDS.indexOf(kind) < 0) throw new Error('unknown node kind: ' + kind);
    return COMMON_FIELDS.concat(KIND_FIELDS[kind]);
  }

  function fieldOf(kind, key) {
    var fields = fieldsOf(kind);
    for (var index = 0; index < fields.length; index += 1) {
      if (fields[index].key === key) return fields[index];
    }
    return null;
  }

  // 每种节点的非字段默认值；字段自己的 default 由 KIND_FIELDS 决定。
  var KIND_DEFAULTS = {
    task: { uses: '', in: {} },
    value: { out: {} },
    region: { body: { nodes: [], edges: [] } },
    subflow: { flow: '' },
    recursion: { body: { nodes: [], edges: [] } },
    human: { form: { schema: { type: 'object', properties: {} } } },
    wait: { for: { duration_ms: 1000 } },
    opaque: { origin: { format: '', type: '' } }
  };

  function defaultFor(kind, id) {
    if (!KIND_FIELDS[kind]) throw new Error('unknown node kind: ' + kind);
    var node = { id: id, kind: kind };
    KIND_FIELDS[kind].forEach(function (field) {
      if (field.default !== undefined) node[field.key] = clone(field.default);
    });
    var extras = KIND_DEFAULTS[kind] || {};
    Object.keys(extras).forEach(function (key) {
      node[key] = clone(extras[key]);
    });
    return node;
  }

  function emptyDoc(id) {
    return {
      ir: 'flow/2.0',
      id: id || '',
      version: '0.0.1',
      contract: {},
      interface: {},
      graph: { nodes: [], edges: [] }
    };
  }

  global.FlowV4Schema = {
    NODE_KINDS: NODE_KINDS,
    KIND_LABELS: KIND_LABELS,
    COMMON_FIELDS: COMMON_FIELDS,
    KIND_FIELDS: KIND_FIELDS,
    EDGE_FIELDS: EDGE_FIELDS,
    fieldsOf: fieldsOf,
    fieldOf: fieldOf,
    defaultFor: defaultFor,
    emptyDoc: emptyDoc
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
