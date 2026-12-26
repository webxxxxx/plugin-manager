# 表达式算子

flow 的输入/输出映射、`when`、region/recursion 的终止条件、`$reduce.each` 都走
同一套值文法：`{"$from": "<JSON Pointer>"}` 引用，其余 JSON 是字面量。**算子集是
封闭的**，求值严格（不做隐式类型转换）；这里列出当前全部算子，新增算子要先改
`src/flow/expr.rs` 的清单与本文档。

## 算子表

| 算子 | 形状 | 语义 | 加载期 | 运行期失败 |
|---|---|---|---|---|
| `$from` | `{"$from": "/input/x"}` | 取指针处的值 | 根/名字/栈帧校验，`flow.map` | — |
| `$exists` | `{"$exists": "/input/x"}` | 指针是否存在 | 同上 | — |
| `$eq/$ne/$lt/$le/$gt/$ge` | `[a, b]` | 比较；`lt/gt` 只接受同为 number 或同为 string | 字面量类型，`flow.expr` | `TypeMismatch` |
| `$len` | `x` | 数组项数或字符串字符数 | `flow.expr` | `TypeMismatch` |
| `$flatten` | `x` | 拍平一层（元素必须是数组） | 字面量元素类型与项数，`flow.expr` | `TypeMismatch`；结果超集合上限 → `Limit` |
| `$concat` | `[a, b, ...]`（≥2） | 全部 string，按序拼接 | 元数与字面量类型，`flow.expr` | `TypeMismatch` |
| `$join` | `[array, sep]` | 全 string 数组按 `sep` 连接；空数组 → `""` | 形状、字面量类型 | `TypeMismatch`；数组超集合上限 → `Limit` |
| `$split` | `[text, sep]` | 按非空 `sep` 切分字符串，返回字符串数组 | 元数，`flow.expr` | `TypeMismatch`（非字符串）；空分隔符 → `Evaluation`；结果超集合上限 → `Limit`（边切边计数） |
| `$number` | `value` | JSON number 原样返回；数字字符串 trim 后先 i64、再 f64 解析 | 形状，`flow.expr` | `TypeMismatch`（非数字/字符串）；非法文本、非有限数 → `Evaluation` |
| `$reduce` | `[over, init, each]` | 对数组折叠；`each` 可见 `/acc`、`/item`、`/index`（以及 `/input`/`/const`/`/nodes`） | 元数、`over` 字面量类型 | `TypeMismatch`（`over` 非数组）；item 出错 → `Evaluation`（节点 `eval_failed`）；acc 超限 → `Limit`（节点 `limit`） |
| `$and/$or/$not` | `[a, b, ...]` / `x` | 布尔 | `flow.expr` | `TypeMismatch` |
| `$add/$sub/$mul/$div/$mod` | `[a, b]` | 数值 | `flow.expr` | `TypeMismatch`/除零 |
| `$if` | `[condition, then, else]` | 惰性 | `flow.expr` | 条件非布尔 |
| `$default` | `[value, fallback]` | `value` 缺席（`Missing`）时用 fallback | `flow.expr` | — |
| `$map` | `[over, each]` | 逐项映射，`/item`/`/index` 可见；受集合上限约束 | `flow.expr` | `TypeMismatch`；超集合上限 → `Limit` |
| `$filter` | `[over, predicate]` | 逐项过滤；受集合上限约束 | `flow.expr` | `TypeMismatch`；超集合上限 → `Limit` |

`/run_id` 是当前 run 的 id（字符串），在所有根作用域映射里可见（`on_pause.in`、
`display`、`out`、`when` 等）；没有子路径。`/item`、`/index` 只在逐项表达式里可见；`/acc` 只在 `$reduce.each` 与
`stream.fold` 的表达式里可见；`/reply` 只在 human 节点的 `out` 映射里可见；
`/frame`、`/result`、`/child` 只在 recursion 的对应位置可见。嵌套时内层遮蔽
外层。作用域总表见 [docs/flow-semantics.md](flow-semantics.md) §4.4。

## 求值上限

三个上限是 daemon 配置项（`svcd.conf`，改完重启）：

| 配置键 | 默认 | 管什么 |
|---|---|---|
| `flow_eval_max_ops` | 100000 | 一次求值的表达式节点步数；集合算子的逐项求值也计入 |
| `flow_eval_max_collection_items` | 1000 | `$split`/`$map`/`$filter`/`$reduce`/`$flatten`/`$join` 一次处理的项数；`$split` 的结果项数也受它约束 |
| `flow_eval_max_reduce_bytes` | 1048576 | `$reduce` 初始值与每轮累加值的序列化字节上限 |

默认值与历史上写死的常量一致。1 MiB 文本（约 13 万行）的聚合样例把前两个键
调高（见 `samples/flows/aggregate.flow.json` 与 `samples/flows/README.md`）。
`stream.fold` 始终用默认值，不读 daemon 配置。三类预算超限在表达式层是
`Limit`；引擎把节点失败类映射为 `limit`（不可重试），其它求值错误仍是
`eval_failed`。

## `$reduce` 的边界

- `over` 的项数受 `flow_eval_max_collection_items` 约束（默认 1000），超限在运行期
  判 `Limit`，节点以 `limit` 失败、不重试。
- 每一轮的新 `acc`（包括 `init`）序列化后不得超过 `flow_eval_max_reduce_bytes`
  （默认 1 MiB，与 `stream.fold` 的 acc 上限默认值相同）；超限让节点以
  `limit`/`Never` 失败，不重试。
- `each` 出错时 detail 带 `item <index>`，便于定位是哪一项炸的。
- 与 `stream.fold` 的分工：`$reduce` 折叠**值**（数组 → 值），`stream.fold` 折叠
  **事件流**（data 事件 → 值）；两者共享 `/acc` 语义，但作用域互不相同。

## 示例

```json
{"$concat": ["v", {"$from": "/const/version"}]}
```
→ 拼接版本前缀。

```json
{"$join": [{"$from": "/nodes/scenes/out"}, "\n"]}
```
→ 把场景数组拼成一段文本。

```json
{"$reduce": [{"$from": "/const/numbers"}, 0,
  {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}
```
→ 求和；`$reduce` 里也能用 `$flatten` 追加数组（结果仍受集合上限约束）：

```json
{"$reduce": [{"$from": "/nodes/scenes/out"}, [],
  {"$flatten": [{"$from": "/acc"}, [{"$from": "/item"}]]}]}
```

```json
{"$reduce": [
  {"$map": [
    {"$split": [{"$from": "/nodes/file/out/text"}, "\n"]},
    {"$number": {"$from": "/item"}}
  ]},
  0,
  {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}
]}
```
→ 一行一个数字的文本按行求和（`aggregate` 样例的核心）。
