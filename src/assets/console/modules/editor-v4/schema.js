// flow/2.0 编辑器的节点属性 schema 表（P2-A）。
//
// 这是一份纯数据：P2-B 的检查器按它渲染表单，validate.js 按它做必填/类型
// 校验，两边没有第二套字段表。字段 key 与 src/flow/doc.rs 的 serde 名字一致；
// 这里只描述编辑器能改的部分，后端 flow validate 仍是权威。
(function (global) {
  'use strict';

  var NODE_KINDS = ['task', 'activity', 'value', 'region', 'subflow', 'recursion', 'human', 'wait', 'opaque'];

  var KIND_LABELS = {
    task: '能力调用',
    activity: '持久活动',
    value: '值',
    region: '区域',
    subflow: '子流',
    recursion: '递归',
    human: '人工',
    wait: '等待',
    opaque: '占位'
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
      key: 'desc',
      label: '描述',
      type: 'string',
      help: '节点说明，不参与执行与内容哈希'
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
      label: '扩展（注释）',
      type: 'json',
      help: '注释型元数据，不参与执行，也不是输入；传数据用输入映射或表单 schema'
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
  // activity 与后端同口径：0 先通过字段类型，再由 validate.js 报
  // flow.activity.policy；cache/gate/stream 由同一规则拒绝。
  var ACTIVITY_POLICY_FIELDS = [
    { key: 'timeout_secs', label: '超时（秒）', type: 'integer', min: 0 },
    {
      key: 'retry',
      label: '重试',
      type: 'object',
      fields: [
        { key: 'attempts', label: '总派发次数', type: 'integer', min: 0, max: 255 },
        { key: 'backoff_ms', label: '退避（ms）', type: 'integer', min: 0 }
      ]
    }
  ];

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
    activity: [
      {
        key: 'uses',
        label: '能力需求',
        type: 'uses',
        required: true,
        help: '<capability>@<major>；provider 由 run 起点 bindings 解析，Worker 领取执行'
      },
      { key: 'in', label: '输入映射', type: 'mapping', default: {} },
      { key: 'out', label: '输出映射', type: 'mapping' },
      {
        key: 'policy',
        label: '活动策略',
        type: 'object',
        // 表单只开放 timeout/retry；cache/gate/stream 由 validate.js 以
        // flow.activity.policy 拒绝，其余未知策略键与后端一样忽略。
        allowUnknown: true,
        fields: ACTIVITY_POLICY_FIELDS
      }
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
      { key: 'parallel', label: '并发数', type: 'integer', min: 1, max: 64, help: 'map/parallel 模式生效，1–64' },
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
      {
        key: 'display',
        label: '展示字段',
        type: 'mapping',
        help: '审核页只读展示；字段值是表达式，可引用上游结果'
      },
      { key: 'timeout_secs', label: '超时（秒）', type: 'integer', min: 1 },
      {
        key: 'on_timeout',
        label: '超时处理',
        type: 'enum',
        values: ['fail', 'cancel'],
        default: 'fail'
      },
      { key: 'out', label: '输出映射', type: 'mapping' },
      {
        key: 'on_pause',
        label: '暂停回调',
        type: 'object',
        help: 'run.paused 提交后注入暂停上下文调目标能力；v1 仅根 run，失败只记日志',
        fields: [
          { key: 'uses', label: '能力 uses', type: 'string', required: true },
          { key: 'in', label: '附加输入', type: 'mapping' }
        ]
      }
    ],
    wait: [
      {
        key: 'for',
        label: '等待',
        type: 'wait_for',
        required: true,
        help: '{duration_ms} 或 {signal}'
      },
      { key: 'timeout_secs', label: '等待超时（秒，仅 signal）', type: 'integer', min: 1 },
      {
        key: 'on_pause',
        label: '暂停回调',
        type: 'object',
        help: '仅 for.signal；run.paused 提交后调目标能力；v1 仅根 run',
        fields: [
          { key: 'uses', label: '能力 uses', type: 'string', required: true },
          { key: 'in', label: '附加输入', type: 'mapping' }
        ]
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

  // flow 级输入参数（contract.input）表单的常用字段类型。值映射到共享表单
  // schema 子集：文本=string，文件=string + format（path/uri/binary），数字=number，
  // 多选=array<string>（enum 即选项），单选=string（enum），布尔=boolean。
  var INPUT_FIELD_TYPES = [
    { value: 'text', label: '文本' },
    { value: 'file', label: '文件' },
    { value: 'number', label: '数字' },
    { value: 'multiselect', label: '多选' },
    { value: 'select', label: '单选' },
    { value: 'boolean', label: '布尔' }
  ];

  var INPUT_FILE_SOURCES = [
    { value: 'path', label: '路径' },
    { value: 'uri', label: 'URL' },
    { value: 'binary', label: '二进制' }
  ];

  var clone = global.FlowV4Util.clone;
  var isObject = global.FlowV4Util.isObject;

  function stringOptions(value) {
    return Array.isArray(value) &&
      value.every(function (item) {
        return typeof item === 'string';
      })
      ? value.slice()
      : null;
  }

  function inputFieldOptions(prop) {
    if (!isObject(prop)) return [];
    var direct = stringOptions(prop.enum);
    if (direct) return direct;
    if (isObject(prop.items)) {
      var nested = stringOptions(prop.items.enum);
      if (nested) return nested;
    }
    return [];
  }

  function isInputFileFormat(format) {
    return ['path', 'file-path', 'uri', 'url', 'binary'].indexOf(format) >= 0;
  }

  function inputFieldFileSource(prop) {
    var format = isObject(prop) ? prop.format : undefined;
    if (format === 'uri' || format === 'url') return 'uri';
    if (format === 'binary') return 'binary';
    return 'path';
  }

  /// 把一个字段 schema 折成表单认识的最接近类型；子集外/复杂 schema 归 custom。
  function inputFieldKind(prop) {
    if (!isObject(prop)) return 'custom';
    var type = prop.type;
    if (type === 'boolean') return 'boolean';
    if (type === 'number' || type === 'integer') return 'number';
    if (type === 'string') {
      if (prop.enum !== undefined) return stringOptions(prop.enum) ? 'select' : 'custom';
      if (prop.format !== undefined) return isInputFileFormat(prop.format) ? 'file' : 'custom';
      return 'text';
    }
    if (type === 'array') {
      if (!isObject(prop.items) || prop.items.type !== 'string') return 'custom';
      if (prop.items.enum !== undefined && !stringOptions(prop.items.enum)) return 'custom';
      return 'multiselect';
    }
    if (type === undefined) {
      var advanced = ['enum', 'const', 'items', 'properties', 'oneOf', 'anyOf', 'allOf', 'not', '$ref'];
      return advanced.some(function (key) {
        return prop[key] !== undefined;
      })
        ? 'custom'
        : 'text';
    }
    return 'custom';
  }

  /// 新建/切换字段类型时生成对应的 JSON Schema；注释字段保留，旧类型专属关键字清掉。
  function inputFieldSchema(kind, source, existing) {
    if (kind === 'custom') return clone(isObject(existing) ? existing : {});
    var next;
    if (kind === 'boolean') next = { type: 'boolean' };
    else if (kind === 'number') next = { type: 'number' };
    else if (kind === 'select') {
      var selectOptions = inputFieldOptions(existing);
      next = {
        type: 'string',
        enum: selectOptions.length ? selectOptions : ['选项1']
      };
    } else if (kind === 'multiselect') {
      var multiOptions = inputFieldOptions(existing);
      next = {
        type: 'array',
        items: { type: 'string', enum: multiOptions.length ? multiOptions : ['选项1'] }
      };
    } else if (kind === 'file') {
      next = {
        type: 'string',
        format: source || inputFieldFileSource(existing)
      };
    } else {
      next = { type: 'string' };
    }
    if (isObject(existing)) {
      ['title', 'description', 'default'].forEach(function (key) {
        if (existing[key] !== undefined) next[key] = clone(existing[key]);
      });
    }
    return next;
  }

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
    activity: { uses: '', in: {} },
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

  // 表达式参考：编辑器「表达式参考」面板与输入补全共用这一份表。
  var EXPRESSIONS = [
    { op: '$from', label: '引用字段', detail: '按 JSON Pointer 取一个值', example: '{"$from": "/input/url"}' },
    { op: '$exists', label: '存在判断', detail: '指针存在则为 true；读失败节点输出前先守卫', example: '{"$exists": "/nodes/a/out"}' },
    { op: '$len', label: '长度', detail: '数组/字符串长度，返回整数', example: '{"$len": {"$from": "/input/items"}}' },
    { op: '$if', label: '条件选择', detail: '三个操作数：条件、为真值、为假值', example: '{"$if": [{"$eq": [1, 1]}, "yes", "no"]}' },
    { op: '$default', label: '默认值', detail: '两个操作数：主值、主值缺失时的回退值', example: '{"$default": [{"$from": "/input/x"}, "fallback"]}' },
    { op: '$eq', label: '相等', detail: '比较两个操作数是否相等', example: '{"$eq": [{"$from": "/nodes/a/out"}, true]}' },
    { op: '$ne', label: '不等', detail: '比较两个操作数是否不相等', example: '{"$ne": [{"$from": "/input/x"}, 0]}' },
    { op: '$lt', label: '小于', detail: '数字/字符串比较', example: '{"$lt": [{"$from": "/input/n"}, 10]}' },
    { op: '$le', label: '小于等于', detail: '数字/字符串比较', example: '{"$le": [{"$from": "/input/n"}, 10]}' },
    { op: '$gt', label: '大于', detail: '数字/字符串比较', example: '{"$gt": [{"$from": "/input/n"}, 0]}' },
    { op: '$ge', label: '大于等于', detail: '数字/字符串比较', example: '{"$ge": [{"$from": "/input/n"}, 0]}' },
    { op: '$and', label: '逻辑与', detail: '操作数数组全为 true 才为 true', example: '{"$and": [{"$exists": "/input/a"}, {"$gt": [{"$from": "/input/a"}, 0]}]}' },
    { op: '$or', label: '逻辑或', detail: '操作数数组任一为 true 即为 true', example: '{"$or": [{"$eq": [{"$from": "/input/x"}, 1]}, {"$eq": [{"$from": "/input/x"}, 2]}]}' },
    { op: '$not', label: '逻辑非', detail: '一个布尔操作数取反', example: '{"$not": {"$exists": "/input/x"}}' },
    { op: '$add', label: '加', detail: '两个数字操作数相加', example: '{"$add": [{"$from": "/input/a"}, 1]}' },
    { op: '$sub', label: '减', detail: '两个数字操作数相减', example: '{"$sub": [{"$from": "/input/a"}, 1]}' },
    { op: '$mul', label: '乘', detail: '两个数字操作数相乘', example: '{"$mul": [{"$from": "/input/a"}, 2]}' },
    { op: '$div', label: '除', detail: '两个数字操作数相除', example: '{"$div": [{"$from": "/input/a"}, 2]}' },
    { op: '$mod', label: '取余', detail: '两个数字操作数取余', example: '{"$mod": [{"$from": "/input/a"}, 2]}' },
    { op: '$map', label: '逐项映射', detail: '两个操作数：数组、对每项求值的表达式（/item、/index）', example: '{"$map": [{"$from": "/input/items"}, {"$from": "/item/n"}]}' },
    { op: '$filter', label: '过滤', detail: '两个操作数：数组、布尔谓词（/item、/index）', example: '{"$filter": [{"$from": "/input/items"}, {"$gt": [{"$from": "/item/n"}, 1]}]}' },
    { op: '$reduce', label: '归约', detail: '三个操作数：数组、初始值、归约表达式（/acc、/item、/index）', example: '{"$reduce": [{"$from": "/input/items"}, 0, {"$add": [{"$from": "/acc"}, {"$from": "/item/n"}]}]}' },
    { op: '$flatten', label: '展平', detail: '一层展平数组的数组', example: '{"$flatten": [[1, 2], [3]]}' },
    { op: '$join', label: '连接字符串', detail: '两个操作数：字符串数组、分隔符', example: '{"$join": [["a", "b"], "-"]}' },
    { op: '$concat', label: '拼接字符串', detail: '多个字符串操作数按顺序拼接', example: '{"$concat": ["a", "-", "b"]}' },
    { op: '$split', label: '切分字符串', detail: '两个操作数：文本、非空分隔符；返回字符串数组，项数受求值集合上限约束', example: '{"$split": [{"$from": "/nodes/file/out/text"}, ","]}' },
    { op: '$number', label: '转数字', detail: 'JSON number 原样返回；数字字符串先按整数、再按小数解析', example: '{"$number": {"$from": "/item"}}' }
  ];

  global.FlowV4Schema = {
    NODE_KINDS: NODE_KINDS,
    KIND_LABELS: KIND_LABELS,
    COMMON_FIELDS: COMMON_FIELDS,
    KIND_FIELDS: KIND_FIELDS,
    EDGE_FIELDS: EDGE_FIELDS,
    INPUT_FIELD_TYPES: INPUT_FIELD_TYPES,
    INPUT_FILE_SOURCES: INPUT_FILE_SOURCES,
    inputFieldKind: inputFieldKind,
    inputFieldSchema: inputFieldSchema,
    inputFieldOptions: inputFieldOptions,
    inputFieldFileSource: inputFieldFileSource,
    EXPRESSIONS: EXPRESSIONS,
    fieldsOf: fieldsOf,
    fieldOf: fieldOf,
    defaultFor: defaultFor,
    emptyDoc: emptyDoc
  };
})(typeof globalThis !== 'undefined' ? globalThis : this);
