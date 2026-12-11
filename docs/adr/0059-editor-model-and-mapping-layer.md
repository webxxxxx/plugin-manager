# 编辑器模型层：单一 flow/2.0 文档 + 映射数据层

## Status

Accepted（2026-12-08），实施于 #723（P2-A）。补充
[ADR-0057](0057-flow-v4-is-a-clean-rewrite.md) 的编辑器范围：v4 编辑器的
模型层只认 `flow/2.0`，不引入第二套 `flow.steps`。

## Context

v1 编辑器（`src/assets/console/modules/editor/`）的 `FlowDoc` 绑定 `flow.steps`
与 `<service>.<capability>` 目标；v4 的文档是 `graph.nodes/edges` + `uses`
+ `layout`。P2-B 要画布/属性/交互，P2-A 先要有可测试的数据层，否则画布会把
字段表、映射语法和校验规则各写一遍。

P2-A 的约束：

- ED-2：8 种节点都有属性表单——需要一份字段/类型/必填的单一来源；
- ED-4：参数映射要能选字段、写常量/表达式/默认值，并做类型/必填校验；
- ED-5：issue 能定位到节点/字段，错误不静默；
- ED-6：`layout` 持久化但不进内容哈希；
- ED-8：编辑器不再读写 `flow.steps`。

后端 `flow validate` 已经是权威（`src/flow/validate.rs`，issue 形状
`{path, code, detail}`），v4 的 HTTP 投影在 P4 才接。

## Decision

### 1. 纯 JS 数据层，放在控制台模块里

新增 `src/assets/console/modules/editor-v4/`，四个不碰 DOM 的模块：

| 文件 | 职责 |
|---|---|
| `util.js` | 共用的小工具（对象判断、深拷贝、issue 形状、节点遍历），最先加载 |
| `schema.js` | 8 种节点、边、策略字段的类型/必填/枚举表；节点默认值 |
| `model.js` | `FlowV4Doc`：加载/编辑/序列化文档、layout 读写、内容视图 |
| `mapping.js` | 参数映射构造器、分类、类型推断与校验 |
| `validate.js` | 本地校验（图/字段/映射）与后端 validate 适配 |

它们按 `console.manifest.json` 顺序加载，P2-B 的画布/检查器直接消费；P2-A
不做 DOM、不做画布、不做 undo/redo（交互层归 P2-B）。不新增 Rust 模块：
P4 接 `/api/v1/flows` 时再把 `validate` 的 HTTP transport 注入进来。

### 2. 单一模型就是磁盘上的 IR

- 编辑器持有的文档对象就是可保存的 `flow/2.0` JSON；没有第二套内部结构，
  也没有 `flow.steps` 兼容层。
- `toJSON()` 返回整份文档（含 `layout`/`meta`/`extensions`）；
  `contentJSON()` 去掉 `layout`/`meta`/`extensions`，用来验证「移动节点不改
  内容哈希」——与 `compile.rs` 的排除项一致。
- `layout.nodes.<id> = {x, y}` 是编辑器约定；它的其它键原样保留，不进内容视图。
  读取 layout 不标脏，只有移动节点才改写。
- 节点/边编辑是原地改写并保留未识别字段：加载 → 只改触摸到的字段 → 保存，
  不会丢未知/扩展字段；不认识的字段由校验报 `flow.schema`，而不是静默丢。

### 3. schema 表是字段的唯一来源

`FlowV4Schema.KIND_FIELDS` 与 `src/flow/doc.rs` 的 serde 字段名一一对应。
检查器渲染、必填/类型校验都读这张表；新增字段只改一处。枚举值（join、on、
region/recursion mode、on_timeout）与数值范围也在这里，不在 UI 里散落。

### 4. 映射层：构造器 + 分类 + 校验

- 映射值就是 IR 里的 JSON：`{"$from": ...}`、字面量、或算子树；不引入第二种
  序列化。
- 构造器：`field(pointer)` / `exists(pointer)` / `constant(value)` /
  `withDefault(value, fallback)`；任意表达式直接作为 IR 对象传入。
- `classify()` 给检查器判断「字段/常量/表达式/默认值」；`validate()` 按目标
  schema 做类型与必填校验。
- 类型系统是 JSON Schema 的编辑器子集：`type` / `enum` / `properties` /
  `required` / `items` / `additionalProperties` / `oneOf` / `anyOf`。
- 指针作用域：`/input`、`/params`、`/const`、`/nodes/<id>/out`；只有 task 的
  输出映射有 `/reply`。输入映射或 value/region 的 out 里出现 `/reply` 直接报
  作用域错误。
- `$if` / `$default` 的每个值分支都单独按目标 schema 查类型，不能只看联合
  类型放过一个非法分支；`$len` 只接受数组/字符串（与 `expr.rs` 一致）。
- 校验按 v4 算子表（`$from`/`$exists`/`$len`/`$if`/`$default`、比较、逻辑、
  算术）推断类型；issue 路径精确到字段，例如
  `/graph/nodes/fetch/in/url/$add/0`。

### 5. 本地校验是提示，后端 validate 是权威

- `FlowV4Validate.local()` 只做编辑器能在保存前发现的事：节点/边字段的
  必填/类型/枚举、映射类型与必填、图引用、self-edge、环、入口节点存在，
  以及 policy 的组合/stream 形状（`gate`+`stream`、`cache`+`stream`、
  stream 字段与上限）。边的 `on` 枚举也在这里查。能对齐的规则 code/path 与 `src/flow/validate.rs`
  相同（`flow.edge.*`、`flow.uses`、`flow.recursion.*`、`flow.policy.*` 等），
  映射问题与后端同 code（`flow.mapping.*`，见 #873）：后端是权威，本地规则
  是它的离线回退；布局这类纯编辑器状态仍用 `editor.layout`。
  预算、深度、能力存在性等需要运行期 catalog/bindings 的规则不复制。
- `FlowV4Validate.remote(doc, transport)` 把整份文档交给注入的 transport
  （P4 的 HTTP），把后端 issue 原样带回；`locate(path)` 把
  `/graph/nodes/<id>/...` 映射回节点与字段，供检查器高亮。
- 不复制后端的预算/深度/能力存在性等规则：那需要 capability/bindings 的
  运行期事实，P4/P5 再接。
- 两套校验没有机械的 code 对照检查，所以这里只承诺「常见规则同 code/path」，
  不声称覆盖全部后端规则；P4 接上 `remote()` 后以后端为准。

### 6. 测试

`tools/check-flow-editor-v4.mjs` 用 vm 按 manifest 顺序跑五个模块，覆盖票面
三条验收（不手写 JSON 配完线性图、映射错误定位字段、保存/校验/加载往返）、
8 种节点默认值、layout 不进内容视图、remote 适配、policy 组合、未知字段拒绝。
脚本进 `node tools/check.mjs guardrail`，并自带注入测试：把 mapping 的必填检查
改写为 `if (false)` 复制到临时文件，子进程用 `FLOW_V4_MAPPING_PATH` 加载坏副本，
必须以非零退出。
- `tests/fixtures/editor-v4-linear.json` 是 JS 侧 API 配出来的线性图；guardrail
  断言它与 API 结果一致，`src/flow/validate.rs` 的
  `the_editor_fixture_is_a_valid_flow_2_document` 再用 Rust 的
  parse/validate/compile 接受同一份文档——跨语言往返不靠两套手写 JSON。

### 7. P2-B 的接口面

模块里有些导出当前没有产品调用方，是给 P2-B（#724）的检查器/画布用的：
`schema.KIND_LABELS` / `fieldOf`、`model.nodes` / `graph` / `graphOf` /
`setNodeField` / `removeEdge` / `markSaved` / `revision`、`validate.locate` /
`normalizeRemote`。它们都有 guardrail 用例覆盖，P2-B 接线前不算死代码；P2-B
若不使用，随接线一起删除。

## Consequences

- P2-B 只需要消费 `FlowV4Schema` / `FlowV4Model` / `FlowV4Mapping` /
  `FlowV4Validate`，不再自己维护字段表或映射语法。
- P4 把 `/api/v1/flows/validate` 接成 `remote()` 的 transport；在那之前编辑器
  的保存前校验只依赖本地规则。
- 旧 v1 编辑器在 P4 前保持原样；两套模型并存是迁移期事实，P4 删除旧路径。
- 控制台静态产物（`src/assets/static/legacy.html`）随 manifest 变化重新生成，
  guardrail 的 `minify-static --check` 守住源码与产物同步。
