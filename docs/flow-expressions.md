# 表达式算子

flow 的输入/输出映射、`when`、`loop.filter`、`repeat.until`、`$reduce.each` 都走同一套值文法：
`{"$from": "<JSON Pointer>"}` 引用，其余 JSON 是字面量。**算子集是封闭的**，
求值严格（不做隐式类型转换）；这里只列 v1 的全部算子，新增算子要先改
`src/orchestrate/check/expr.rs` 的清单与本文档。

## 算子表

| 算子 | 形状 | 语义 | 加载期 | 运行期失败 |
|---|---|---|---|---|
| `$from` | `{"$from": "/input/x"}` | 取指针处的值 | 根/名字/栈帧校验，`flow.map` | — |
| `$exists` | `{"$exists": "/input/x"}` | 指针是否存在 | 同上 | — |
| `$eq/$ne/$lt/$le/$gt/$ge` | `[a, b]` | 比较；`lt/gt` 只接受同为 number 或同为 string | 字面量类型，`flow.expr` | `TypeMismatch` |
| `$in` | `[needle, haystack]` | 数组包含或子串 | `flow.expr` | `TypeMismatch` |
| `$contains` | `[haystack, needle]` | 数组包含或子串 | `flow.expr` | `TypeMismatch` |
| `$starts_with`/`$ends_with` | `[string, prefix]` | 前缀/后缀 | `flow.expr` | `TypeMismatch` |
| `$len` | `x` | 数组项数或字符串字符数 | `flow.expr` | `TypeMismatch` |
| `$flatten` | `x` | 拍平一层（元素必须是数组） | 字面量元素类型与项数，`flow.expr` | `TypeMismatch` |
| `$concat` | `[a, b, ...]`（≥2） | 全部 string，按序拼接 | 元数与字面量类型，`flow.expr` | `TypeMismatch` |
| `$join` | `[array, sep]` | 全 string 数组按 `sep` 连接；空数组 → `""` | 形状、字面量类型、字面量数组 >1000 项，`flow.expr` | `TypeMismatch`；计算数组 >1000 → `Evaluation` |
| `$reduce` | `[over, init, each]` | 对数组折叠；`each` 可见 `/acc`、`/item`、`/index`（以及 `/input`/`/const`/`/steps`） | 元数、`over` 字面量类型/项数（>1000 → `flow.limit`） | `TypeMismatch`（`over` 非数组）；`Evaluation`（item 出错、acc 超限）→ step 以 `implementation_error` 失败 |
| `$and/$or/$not` | `[a, b, ...]` / `x` | 布尔 | `flow.expr` | `TypeMismatch` |
| `$add/$sub/$mul/$div/$mod` | `[a, b]` | 数值 | `flow.expr` | `TypeMismatch`/除零 |
| `$if` | `[condition, then, else]` | 惰性 | `flow.expr` | 条件非布尔 |
| `$default` | `[value, fallback]` | `value` 缺席（`Missing`）时用 fallback | `flow.expr` | — |
| `$map` | `[over, each]` | 逐项映射，`/item`/`/index` 可见；≤1000 项 | `flow.expr` | `TypeMismatch` |
| `$filter` | `[over, predicate]` | 逐项过滤；≤1000 项 | `flow.expr` | `TypeMismatch` |

`/item`、`/index` 只在逐项表达式里可见；`/acc` 只在 `$reduce.each` 与
`stream.fold` 的表达式里可见；`/reply` 只在步骤的 `output` 映射与 `repeat.until`
里可见；`/run` 只在完成通知的映射里可见。嵌套时内层遮蔽外层。作用域总表见
[docs/flow-semantics.md](flow-semantics.md) §4.4。

## `$reduce` 的边界

- `over` 是字面量数组且超过 1000 项 → 加载期 `flow.limit`；计算出来的数组在运行期按
  同一上限判 `Evaluation`。
- 每一轮的新 `acc`（包括 `init`）序列化后不得超过 **1 MiB**（与 `stream.fold` 的
  acc 上限一致，镜像 `MAX_REDUCE_ACC_BYTES`）；超限让 step 以
  `implementation_error`/`Never` 失败，不重试。
- `each` 出错时 detail 带 `item <index>`，便于定位是哪一项炸的。
- 与 `stream.fold` 的分工：`$reduce` 折叠**值**（数组 → 值），`stream.fold` 折叠
  **事件流**（data 事件 → 值）；两者共享 `/acc` 语义，但作用域互不相同。

## 示例

```json
{"$concat": ["v", {"$from": "/const/version"}]}
```
→ 拼接版本前缀。

```json
{"$join": [{"$from": "/steps/scenes/output"}, "\n"]}
```
→ 把场景数组拼成一段文本。

```json
{"$reduce": [{"$from": "/const/numbers"}, 0,
  {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}
```
→ 求和；`$reduce` 里也能用 `$flatten` 追加数组（结果仍受 1000 项约束）：

```json
{"$reduce": [{"$from": "/steps/scenes/output"}, [],
  {"$flatten": [{"$from": "/acc"}, [{"$from": "/item"}]]}]}
```
