# 配置 schema v2：树、复用与数组

## Status

Accepted（2026-11-29）。实现 #358；取代 ADR-0034 里「v1 是一个扁平字段清单」的模型，
其余决定（包内文件、安装期校验、回退原文、`configCheck` 权威）继续有效。

## Context

- v1 的 `key` 里带实例下标（`provider.0.zone`），把「有几个」固化进 schema：配置里有三个
  provider 就表达不了，增删还得改 schema。#357 的重复组/自由数组正是这个问题的表现。
- 宿主要支持 JSON、TOML、YAML、INI、text 五种格式，不能为了表单把所有插件改成 JSON。
- 单二进制不能引入新的 YAML/TOML/Schema 库；适配器继续手写。

## Decision

- **节点三种**：标量、`object`（`fields`）、`array`（`items`），可任意嵌套。`key` 是单段名，
  嵌套由结构表达；数组下标不再出现在键里。
- **约束**：`required` 只对标量；`minLength`/`maxLength`（string/text）、`min`/`max`（数字）、
  `minItems`/`maxItems`（数组）、`default`（标量或标量数组，不物化）。`required` 与
  `minItems` 正交：元素的必填只在元素存在时判断。
- **复用**：顶层 `definitions` + 字段上的 `ref`（短名或 `#/definitions/<name>`）；只允许 DAG，
  环在解析时报错。引用点不能再叠 `type`/`default`，避免出现第三种合并规则。`ref` 只替换该节点，
  不额外占一层嵌套；同一 definition 在不同深度引用时分别按该处实际深度做深度与格式校验。
- **格式能力在解析期校验**：json/toml/yaml 支持 object/array（YAML 用 `- ` 块序列）；ini 只允许
  一层 `[section]`；text 只允许标量。不支持的形状直接拒绝，不等到运行时猜。
- **v1 仍可读**：扁平点路径机械归一化成树（`a.b` → object，`a.0.b` → 对象数组，下标必须连续、
  元素形状必须一致）。
- **表单值改嵌套**：`GET /form` 的 `values` 是嵌套对象，且不再返回明文 `raw`；控制台的「原文」
  和 `available:false` 回退按需拉 `GET /config/{id}`。`PUT` 接受嵌套补丁，也继续接受旧的扁平点
  路径。对象/标量局部合并，对象数组整组替换。
- **数组元素个数来自配置本身**：适配器先数（JSON 数组长度、TOML `[[array]]` 块），表单再按
  实际长度展开成可寻址路径；元素内部的嵌套数组反复发现，直到稳定。上限 256 元素/512 字段。
- **写回**：JSON 直接替换数组；TOML 按 `[[array]]` 块区间删除后重写、YAML 按 `- ` 序列块重写，
  块外注释保留；非 JSON 的嵌套数组、INI/text 的数组回退原文，不静默丢字段。
- **`secret` 只是 UI 防误看**：它不让表单自动把值塞进 DOM/JSON，但不是机密性边界；
  `GET /config/{id}`、`editconfig --print`、export/backup 仍是明文。

## Considered options

- **保留扁平实例路径 + 重复模板**：增删时前端仍要发明 `provider.2.*` 的键，服务端要做模式匹配，
  等于半个树模型，收益不成立。
- **直接采用 JSON Schema 子集**：`required` 是对象级数组，和我们的元素级判断语义不同；UI 元数据
  要一堆扩展。自描述但借用同名关键字更小、错误消息更可控。
- **引入 toml_edit / YAML 库**：TOML 保格式需要约 1.6 万行第三方代码（含 winnow），二进制约
  +142 KiB；YAML 没有既小又保注释的库。继续手写适配器。

## Consequences

- 插件作者写 v2 后，重复对象只写一次；ddns 从 42 个字段降到 19 个，数组不再有槽位上限。
- 控制台要递归渲染：对象成节、数组成卡片（增删、`titleKey`/`itemLabel`），改数组元素会整组提交。
- TOML 数组整组替换会丢掉块内注释；块外注释保留。需要保留块内注释的场景继续用原文编辑器。
- v1 schema 归一会把元素形状不一致的配置判为不可用，回退原文，不猜。
- 条件必填（`kind=aliyun` 才需要 access_key）仍留给 `configCheck`，schema 不做条件语义。
