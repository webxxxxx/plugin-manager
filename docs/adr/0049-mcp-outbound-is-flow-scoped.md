# MCP 出站是 flow 作用域的客户端

## Status

**Superseded by [ADR-0050](0050-core-capabilities-are-host-managed-packages.md)（2026-12-05）**：MCP 改为宿主托管的 core 包、配置归插件、工具清单走缓存。原文保留作历史。flow 存储位置也已由 ADR-0050 / #619 改为 `<data>/flows/`；下文的 `services.d/` 只是当时的布局。

Accepted（2026-12-05）。落地 #611 的决议，实现见 #615（服务端）与 #616（编辑器）。

## Context

svcd 今天只是 MCP **服务端**（`src/server/mcp/`），没有任何出站客户端。要让 flow 把外部/网络上的 MCP 工具当成节点，需要一条出站 seam。三条约束把设计空间压得很窄：

- **契约是静态的**：`check_targets` 在加载期就要求 step 的 target 能力存在（`src/orchestrate/check/resolve.rs`）。把每个 MCP server 的工具注册成能力，会让「加载一条 flow」依赖网络发现。
- **体积**：嵌入式 ≤ 2,000,000 B（`docs/specs/2026-11-12-核心层需求最终版.md`）；官方 `rmcp` 光 crate 677 KB 且硬依赖 tokio，与目标量级不符（`docs/research/2026-11-12-mcp-sdk-and-aggregation.md` 第 6 条）。
- **凭据要能分发**：flow 定义会随 bundle 分发（#514 的分发模型），而远程 MCP server 基本都要 token/header。

维护者的硬约束：**MCP 调用不得把本机的 plugin / flow 当作目标而产生回环。**

## Decision

**MCP 出站是一个内置能力对 + flow 专属的节点配置；工具目录在编辑期发现，运行期只做调用。**

- **能力形状固定为两个**（按 ADR-0048 的一处声明写）：`mcp.tools { config }`（Read、幂等，返回该 profile 的工具清单与 `inputSchema`）与 `mcp.call { config, tool, arguments }`（Write、非幂等，`arguments` 是自由 JSON）。契约里只有这两行，工具不注册成能力。
- **配置跟着 flow 走**：flow 定义里用 `config: "<profile>"` 引用；profile 的 url/headers/token 放在**与定义同目录的 `<id>.config.json`**（root 流在 `services.d/`，导入流在 `<data>/flows/`），形状 `{ "mcp": { "<profile>": { "url": …, "headers": {…} } } }`。
- **凭据不随包分发**：`<id>.config.json` 不属于 bundle，打包时排除（与 #514 的打包测试对齐）；文件权限按 0600 档位。flow 定义里永远不出现 token。
- **加载期只校验引用，不联网**：target 是 `mcp.*` 的 step，其 `input.config` 必须是字面量字符串，且在配置文件里存在对应 profile；缺失或不可读 → 加载失败（`flow.schema`），detail 点名文件与 profile。**加载与 `flow.validate` 都不发起网络调用。**
- **传输**：Streamable HTTP（`POST` + 可选 per-request SSE）是主路径；stdio（子进程 + 换行分帧）是第二种传输，共用同一个客户端核心。自研最小层，不引官方 SDK。
- **发现接口在编辑期**：`POST /api/v1/flows/mcp/tools`，body 是 server 配置（url/headers），返回 `{ tools: [{ name, desc, inputSchema }] }`；结果按 `(url, 鉴权指纹)` 进有界缓存，TTL 可配。失败（超时、鉴权、体积、非法 URL）回可操作的错误。
- **回环判定落在目标上**：server 的 url 指向 svcd 自己的监听（本机端口 + `/api/v1` 或 `/plugin-ui` 前缀）或使用保留 profile 名时拒绝。外部 server 恰好暴露同名 `flow.*` 工具**不判回环**——那是外部执行，与本机 registry 无关。
- **失败语义**：未知工具 → 点名工具与 profile 的 `Invalid`；鉴权失败、超时、体积超限各自映射到既有失败类别；一次 `mcp.call` 的结果上限与其它能力一致（1 MiB 内联、超了 `$blob`）。

## Consequences

- 新增一条**出站**网络 seam（此前 svcd 的出站只有 `url.*` 内置与插件子进程）：信任边界要写清——TLS 校验、重定向跟随、私网地址策略都在这条 seam 上，按 ADR-0003 的配置目录与 ADR-0019 的组合根约定取配置。
- flow 多了第二个产物（`<id>.config.json`）：创建、重命名、删除 flow 时要跟着处理；编辑器保存 flow 时要能写它；`flow.delete` 是否连带删除配置文件要在实现票里定（倾向连带删除并记日志）。
- bundle 的打包与导入各多一条规则（排除、缺失告警），与 #514 的实现票交叉。
- 编辑器需要**第二个 schema 源**（MCP 工具），但仍是「表单只从 schema 生成」：不许为某个工具写特判（#608 的规则不变）。
- 工具目录**不落 registry**：`flow.targets` 里只有 `mcp.tools` / `mcp.call` 两行，编辑器要把工具清单单独取。这是「契约静态、工具动态」的代价，换来加载期零网络。
- 不做的：每个 server 一个虚拟服务、全局 `mcp_servers` 配置表、加载期发现、把凭据写进 flow 定义。

## 备选（未采纳）

- **每个 MCP server 一个 `mcp-*` 虚拟服务，工具注册成能力**：编辑器只认 `flow.targets` 一条数据源，但加载期必须联网（或维护发现缓存并定失效语义），离线/冷启动会坏。
- **全局 `mcp_servers` 配置表**：flow 不再自包含，换机器就少半条流；凭据与 flow 的生命周期也对不上。
- **凭据内联在 flow 定义里**：会随 bundle 分发，等于把 token 写进分发包。
- **只给 JSON 文本域不做表单**：维护者明确要表单；工具 schema 是现成的，没有理由不做。
