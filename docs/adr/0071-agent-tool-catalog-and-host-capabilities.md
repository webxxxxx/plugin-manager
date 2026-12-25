# Agent 工具目录与宿主能力直连

## Status

Accepted（2026-12-25）。实施跟踪 #1170。本文确定 Agent 如何发现、加载和调用宿主能力与外部 MCP 工具，接管 [ADR-0070](0070-call-jobs-and-wait-budget.md) 列为旁支的「Agent host_tools 依赖 mcp 的 `local` 自调用桥」，并补充调用作业的内部可见性。ADR-0050 的 MCP 出站、ADR-0070 的调用作业与 MCP 会话语义不变。

## Context

当前 Agent 用两条不同的路径拿工具：

- **宿主工具**经 mcp core 配置的 `local` stdio server 拉取。Agent 本来就运行在 svcd 的插件环境里，宿主能力却要先经 mcp core、`mcp.exe` 控制通道和 MCP 会话绕一圈；mcp 组件故障或配置缺失会连带宿主工具。
- **外部 MCP 工具**在项目分配后全部注册为顶层工具。`rea` 约 170 个工具曾把空会话的固定上下文推到约 151K，超过默认 `deepseek-chat` 的 128K 窗口，新会话直接报红。

[ADR-0070](0070-call-jobs-and-wait-budget.md) 已经让 mcp core 支持按 server 并发、同一 server 串行、超时/取消不丢会话，并让宿主调用作业可以承载任意耗时能力调用。问题不在这些能力不够，而在工具选择的层次：宿主被当成外部 MCP server，外部 MCP 工具又被当成必须常驻的顶层工具。

## Decision

### 1. 宿主是工具源，不是 MCP server

- Agent 的 `HostProvider` 通过插件桥直接读取 svcd 的能力目录；目录查询与宿主 `registry.tools` 使用同一份工具元数据和版本，但不作为模型工具暴露。
- mcp core 只管理外部 MCP server。删除宿主 MCP 配置里的 `local` server、Agent 的 local 自调用桥及其列表/诊断/文案。宿主自己的 MCP 面（`mcp.exe` / HTTP）继续向外部 MCP 客户端提供，不再作为 Agent 内部的调用路径。
- 宿主能力目录的排除规则沿用现有口径：Agent 自身能力、`*.start` 生命周期、svcd 生命周期操作、`mcp.*`，以及被原生文件/Web 工具替代的能力。
- 外部 MCP server 的连接、凭据和 `tools/list` 事实仍归 mcp core；Agent 的项目分配、`allow_tools`/`deny_tools` 和工具可见性仍归 Agent；宿主不引入 Agent 的项目概念。

### 2. 统一工具目录与模型接口

- Agent 维护来源无关的**工具目录**：`HostProvider` 提供宿主能力目录，`McpProvider` 提供外部 MCP 工具清单。内置工具不在此目录，仍按 Agent 内置工具直接暴露。
- 模型侧只保留三个发现元工具：`tools_search` / `tools_describe` / `tools_call`，取代 `host_tools_*`。三者统一覆盖工具目录；调用按来源分发，宿主走插件桥、外部走 mcp core。
- 搜索不要求查询词必填：支持精确 canonical 名、可读名、别名，以及来源/server/plugin 过滤和分页列举；无命中返回候选和下一步提示。搜索结果的 schema 预算与 `tools_describe` 的完整 schema 分工沿用现有机制。
- 顶层工具仍在工具目录里，可被搜索、描述、调用；**顶层只是加载方式，不是另一种工具**。
- 项目决定目录里有哪些工具：未分配的外部 MCP server 连搜索结果都不出现。会话决定当前模型上下文注入哪些。
- 原生 deferred 仍由目录语义统一覆盖：支持 `defer_loading` / `tool_reference` / client `tool_search` 的 provider 保留这条优化，顶层勾选项始终按普通工具发送；不支持原生 deferred 的 provider（例如当前 DeepSeek Chat Completions）回落工具目录的搜索/描述/调用。

### 3. 顶层工具与会话

- **宿主工具**保留 `host_tool_loading`（`search` / `upfront` / `auto`）、`tool_groups`、`resident_host_tools`、`host_tool_projects` 的现行职责；其中 `tool_groups` 按现行职责同时控制内置 `core`/`web` 与宿主工具组，但不作用于外部 MCP 工具，其余宿主加载设置只作用于宿主来源。`auto` 的可用预算扣除已经强制顶层的工具（MCP 顶层勾选、顶层宿主工具、内置工具）；`upfront` 只前置宿主工具。
- **外部 MCP 工具**在每条 MCP 项目分配记录上增加布尔 `top_level`，默认 `false`，UI 标签「作为顶层工具」。勾上后，该记录经 `allow_tools`/`deny_tools` 过滤后的全部工具作为顶层工具；未勾仍可从工具目录搜索/描述/调用。字段是记录级的，一条记录选中的多个项目（或所有项目）共享该值。
- 外部 MCP 工具**不受**宿主 `tool_groups` 或预设 `host_tools` 白名单过滤；只受项目分配、server `enabled`、`allow_tools`/`deny_tools`、`top_level` 和读写权限约束。
- 顶层工具集合在会话首轮请求时固定，不在中途增删。勾选的顶层 server 若元数据在首轮尚未就绪或失败，本会话不等待、不把它加入顶层；后台刷新完成后它的工具可经工具目录按需发现，下一会话才会进入顶层。
- 宿主工具项目的过滤仍是 `host_tool_projects`（按项目分配宿主工具组/插件/服务），与 MCP 项目分配不合并。

### 4. 缓存、预取与长调用

- mcp core 仍是外部 `tools/list` 的权威缓存（TTL、凭据指纹、同一 server 串行）；宿主保留宿主能力目录的版本化缓存；Agent 只保留可从这些来源重建的搜索快照，不持久化外部元数据，也不在宿主再缓存一份。
- 预取只在当前活动项目需要时异步触发：项目/会话打开、索引缺失或过期，且只针对该项目已分配的 server；不在 mcp core 启动时预热所有配置 server，也不让宿主决定预取范围。
- 耗时的 `tools/list` 用宿主调用作业执行。内部预取 job 带内部/用途标记，`svcd.job_list` 与模型侧后台任务默认不展示，operator 仍可查询；内部作业不落盘，结果交付后释放（ADR-0070 #1177 修订）。预取 job 仍走 mcp core 的 server 队列，不能抢占同一 server 的交互调用。
- 取消/超时不丢 MCP 会话的语义沿用 ADR-0070；预取失败要在目录状态里可见，不静默丢失。

### 5. 配置与命名

- 宿主工具设置保留 `host_tools` / `host_tool_loading` / `tool_groups` / `resident_host_tools` / `host_tool_projects`。UI 文案：「常驻宿主工具」→「顶层宿主工具」；「启用宿主工具组」→「启用工具组」；「项目级宿主工具分配」保留，其内「工具组」→「宿主工具组」、「插件」→「插件/服务」。
- `host_tools=false` 只关闭宿主来源，不再连带注销工具目录的 `tools_*` 元工具。
- MCP 项目分配新增 `top_level`；其余字段不变。系统组件 MCP 配置删除 `local`。
- 模型侧元工具和审批键使用新名（`tools_call:<目标>`）；按本仓规则不保留旧别名。
- 宿主工具的新加载策略说明仍由 `host_tool_loading` 维护；MCP 的顶层开关由项目分配的 `top_level` 维护，两者不互相覆盖。

## Consequences

- 空会话固定上下文回到内置工具 + 顶层宿主工具 + 元工具的量级（现状约 7–10K），默认 128K 会话可用；`rea` 的 170 个工具不再默认占满窗口。
- 首次使用某个 MCP 或宿主工具可能多出搜索、描述调用；顶层勾选是显式的成本选择。
- 宿主工具不再依赖 mcp core 进程、local 桥和 MCP 会话；Agent 启动/重载不再因拉取宿主目录而多绕一层 MCP。
- 需要新的插件桥只读目录查询、内部调用作业可见性，以及 Agent 侧来源无关目录和两个 provider 的实现。
- 外部 MCP 的原始缓存、Agent 的搜索快照和宿主目录缓存各自只有一份失效语义；预取 job 不出现在模型可见的 job 列表里。
- 术语「工具目录」不再指 MCP 出站的原始工具清单；后者改称「MCP 工具清单」。

## 备选（未采纳）

- **保留 local MCP（哪怕做成隐式默认）**：宿主工具仍绕 mcp core、`mcp.exe` 和 MCP 会话；mcp 组件故障会连带宿主工具，mcp core 也被耦合到 svcd。
- **宿主聚合全部工具元数据**：宿主需要理解 Agent 项目、模型上下文和搜索策略，还会与 mcp core 产生两套缓存和失效规则。
- **mcp core 拥有统一目录与搜索**：把 Agent 的项目/上下文策略塞进通用 core 包，flow 和编辑器也不该为 Agent 的工具发现付费。
- **每个来源一套搜索元工具**：模型需要先知道来源分类，多入口、多套策略；外部 MCP 也仍然依赖搜索。
- **启动时全量预热所有 MCP server**：连接未使用的 server，慢 server 占用自己的串行队列，也不符合按项目可见。
- **暴露 `svcd.tools` 给模型做列举兜底**：只覆盖宿主来源，还会形成第二次发现入口、自列举和上下文风险；列举改用统一搜索的空查询/过滤/分页。
- **删除原生 deferred**：丢掉已达成的 provider 级优化；本决定只把它挂到同一目录语义下。
- **去掉外部 MCP 顶层勾选、一律搜索**：剥夺用户的显式选择；默认不勾已能解决默认膨胀，保留勾选作为成本/便利的权衡。
