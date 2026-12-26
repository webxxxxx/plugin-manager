# 插件回复投影：信封在 wire，能力值在宿主

## Status

Accepted（2026-12-05）。决议 #612；投影收敛见 #620，MCP 出站按本形状见 #615。

## Context

插件的 `tools/call` 回复是 MCP 的 `result` 信封：`{content, isError}`。宿主内部的 flow step 自 #509 起已经把它投影成**能力值**：

- `structuredContent` 非 null 时优先；
- 单个 text 块能解析成 JSON 就给对象/数字/字符串，解析不了就给字符串；
- 多块 content 保留为 `{"content":[…]}`；
- 空结果给 `null`；
- `isError:true` 让 step 以 `ImplementationError` / `Never` 失败，detail 取 text。

但清单里 `Capability.output_schema` 的语义一直没写死。#607 因此让样例插件留空，理由写成“只能声明信封”——那是把 wire 当成了能力值。按信封声明会让编辑器的字段端口（#608）与运行期 step 值错位：端口画 `content` / `isError`，值却是解包后的对象。

## Decision

- **`outputSchema` 描述能力值，不描述 wire 信封。** wire 上的 MCP `result` 信封只属于插件传输与 MCP / CLI / 插件 UI 面；宿主内部消费方看到的是投影后的值。
- **投影规则固定为**：`structuredContent` 优先 → 单个 text 按 JSON 解析、否则字符串 → 多块 `{"content":[…]}` → 空 `null`。
- **`isError:true` 是工具执行失败**：flow step 记为 `ImplementationError` / `Never`；需要可重试的失败，插件用 JSON-RPC `error.data.class`，不用 `isError` 携带类别。
- **声明 `outputSchema` 的插件应返回与它一致的值**：对象值优先 `structuredContent`（MCP 面看到的也是它），标量/兼容可以走 text。宿主只声明与投影，不校验结果。
- **MCP `tools/list` 仍原样投影 `outputSchema`**；在该面上它描述 `structuredContent`，纯 text 回复不会带 `structuredContent`，文档要讲明。
- **样例插件**：六个包按 agent 的实际投影值补 `outputSchema`；对象值同时返回 `structuredContent`。没有声明 `outputSchema` 的旧包行为不变（整块输出）。

## Consequences

- 编辑器的插件节点按能力值字段画端口；插件作者第一次有了一条可遵循的声明规则。
- 不改变运行时行为：投影逻辑与单测已经在 #509 落地，本 ADR 只是把语义写死。
- 投影实现现在有多份（flow、托盘、安装 job、自升级）；收敛到一处是 #620，行为不变。
- #615 的 `mcp.call` 返回能力值（结构化内容），不是外部工具的 `content` 数组。
- 拒绝的备选：把 `outputSchema` 定义成信封（字段端口对所有插件一样，且与 step 值错位）；或在清单里再加一个 `valueSchema`（两套 schema 让作者写两遍，收益不抵成本）。

## 修订（2026-12-25，#1166）

[ADR-0070](0070-call-jobs-and-wait-budget.md) 的 job 视图把 `result` 定义为同一条投影后的
能力值（大值仍走 `$blob`），失败保留 `{class, retry, detail}`；同步调用的投影规则与
`outputSchema` 语义不变。

## 修订（2026-12-26，#1178）

`svcd.call` 的同步回复也执行同一投影：`bridge.rs` 的同步 sink 在 `fit_result` 之前
调用 `JobProjector`，非 builtin 目标的 MCP 信封转成能力值，`isError:true` 变成
`ImplementationError` 错误帧；builtin 目标仍是直接能力值。此前该路径漏投影，导致
`Peer::call` 在 builtin 与插件目标之间返回两种形状，插件侧各自写了 `peer_json` 等解包。
