# MCP 系统组件（宿主侧）

MCP 出站客户端是**宿主托管的 core 包**（[ADR-0050](adr/0050-core-capabilities-are-host-managed-packages.md)）：与普通插件同一种 `.spk` 格式，由宿主发布者签名，装进 `<data>/cores/<id>/`，不进插件列表，只在「设置 → 系统组件」里看到与升级。包本身是 `id = mcp` 的插件工程，构建、签名与发布在 `webxxxxx/plugins` 仓（plugins#51）；本文只描述宿主这一半。

## 装与升级

- **分发**：插件工程发布成 `kind=core` 的目录行（`webxxxxx/plugins#51`）。
- **发布包**：核心包清单在 `webxxxxx/plugins` 仓的 `docs/core.json`（生成的目录，`kind: "core"` 行按 target 各一份）。发布流水线取匹配当前 target 的行、下载 `url`，用**宿主内置的发布者公钥** `src/assets/signing.pub` 验签（目录行里的 `publisher.keyId: signing` 是同一把），成功后把 `.spk` 放进发布包的 `core/` 目录（与 `svcd` 同级）。`svcd --install` / `svcd upgrade` 在宿主安装/升级时**走与 `plugin install --core` 相同的安装事务**（`manage::verify` + `install_package(Strategy::Replace)`：验签、空间计划、配置模板、hooks、新装写 `enabled`），装进 `data/cores/<id>/`——离线设备开箱可用。二进制里不嵌包，daemon 启动也不再落盘。
- **清单外的包**：「设置 → 系统组件」列表里显示为「未安装」，点「安装」走宿主自己的 install job（`domain: "core"`）；离线也可以 `plugin install --core <file.spk>`。
- **装错入口不会装错半边**：清单里声明了 `kind: "core"` 的包，从插件页上传或直接 `plugin install <file.spk>` 也会被路由到 `data/cores`（ADR-0050 修订），不再以「这是插件」拒绝；反过来，普通插件包放进 `core/` 或装进 core 域仍被拒绝。
- **升级**：已装的行只升不降，走同一个 install job；失败回滚（#621）。
- 发布包释放与 install job / `plugin install --core` 走同一条安装事务：都查 `trust.d` 验签（发布者公钥由 `--install` 种进去），都落在 `data/cores`，装完都出现在列表里。CI 在打包时另有一道验签。

## 配置

配置归包，存在 `<data>/cores/mcp/config`，在「设置 → 系统组件 → 配置」里按 schema 表单编辑；没有 schema 时退回原文编辑器。形状（**数组**，宿主的 config schema v2 没有动态键的对象映射）：

```json
{
  "servers": [
    {
      "name": "gh",
      "transport": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer …" },
      "timeout_ms": 30000
    },
    {
      "name": "filesystem",
      "transport": "stdio",
      "command": "/usr/local/bin/some-mcp-server",
      "args": ["--stdio"],
      "env": {}
    }
  ],
  "cache_ttl_s": 300
}
```

- 凭据只存在于这份配置里，**永远不进 flow 定义**。
- 服务名 `svc`、`svcd`、`mcp` 是宿主保留 id，不能用作 server 名；`local` 不是保留名，只是普通外部 server 名。
- `servers` 只接受数组；对象形状（legacy map）会被 `configCheck` 拒绝。
- 配置字符串里的 `${secret:组.项}` 在 `configCheck` 与运行期走同一条展开路径；找不到 secret 组件时表达式保持原样，由后续形状校验或实际连接暴露问题。
- 保存时先跑包的 `configCheck`（与运行期一致展开 `${secret:...}`），通过才落盘；坏候选保留上一份（`config.last-good` 规则）。
- 保存后宿主**重启组件**让配置生效。新配置启动失败时，宿主把上一份配置放回去再启动（last-good），并把原因回报给控制台。

## 能力面

包的 manifest 声明两行能力，flow step 直接调，插件经 `svcd.call` 桥调：

| 能力 | 入参 | 出参 | effect |
| --- | --- | --- | --- |
| `mcp.servers` | `{}` | `{ servers: [{ name, transport, timeout_ms? }], cache_ttl_s }`（不含凭据） | Read |
| `mcp.tools` | `{ server, refresh? }` | `{ tools: [{ name, desc?, inputSchema? }] }` | Read |
| `mcp.call` | `{ server, tool, arguments, timeout_ms? }` | 解包后的能力值（`structuredContent` 优先，单 text JSON 次之，多块是 `{content:[…]}`） | Write |

能力的 effect 由 manifest 的 `capabilities[].effect` 声明（`read` / `write`；省略按 `write` 兼容旧包并告警）：`mcp.servers` 与 `mcp.tools` 是 `read`，`mcp.call` 是 `write`/非幂等。`mcp.tools` 只刷新本包的工具清单缓存，不做外部副作用，flow 可按 read 语义重试/缓存；`mcp.call` 不做自动重试或缓存。宿主 MCP 服务器面（stdio 与 `/mcp`）把宿主工具 effect 投影为 `tools/list` 的 `annotations.readOnlyHint`（`<id>.start` 恒为 `false`，`svcd.*` 工具按表内 effect），供客户端与 Agent 审批分类；`mcp.tools`/`mcp.call` 转发外部 server 时保留上游 `annotations`。

## 调用作业、超时与并发

- `mcp.call` / `mcp.tools` 的长调用走宿主调用作业（ADR-0070）：等待预算与执行预算分离，等待窗口到期只返回 `running + job_id`，不终止 MCP 工作；执行预算到期或显式取消才终止。Agent 以 `mcp.servers` 中该 server 的 `timeout_ms` 作为执行预算（缺省回落宿主 `default_timeout`），并通过 `svcd.job_start` / `svcd.job_wait` / `svcd.job_cancel` 驱动。
- mcp core 以 `ParallelPlugin` 按 server 独立串行：不同 server 可并行；同一 server 内 `mcp.tools` 与 `mcp.call` 共享一个串行执行队列（同一 MCP 会话不并发、stdio 单 receiver 不抢回复）；`mcp.servers` 与 `status` 不等待正在进行的调用。
- 超时/取消不丢 MCP 会话：保留 `Mcp-Session-Id` 与 stdio 子进程，只有传输/协议失效、组件停止或配置变更才重建/关闭。取消为尽力取消：向上游发 `notifications/cancelled`（HTTP 与 stdio），迟到响应丢弃；HTTP 阻塞读可能要等上游返回或读超时才释放该 server 槽位（已知限制）。关闭 HTTP 会话尽力发带认证头与 `Mcp-Session-Id` 的 `DELETE`，stdio 关闭杀子进程。
- flow step 统一走调用作业内核但保持同步语义：节点 deadline 作为执行预算，超时/失败按既有 flow 语义处理；本轮不新增 flow 异步 job handle/output 语法，也不在 run 视图增加 job 状态。`flow.validate` 不联网；`mcp.tools` 的 `read` effect 可被 flow 按 read 语义缓存/重试，`mcp.call` 为 write/非幂等。

## 工具目录（编辑器）

宿主只转发、不缓存；缓存与网络都在包里：

- `GET /api/v1/mcp/servers` —— `{ servers: [{ name, transport }] }`，**不含凭据**。404 有两种：组件未安装，或已安装但还没配置；错误文本会区分，并指向「设置 → 系统组件」。
- `POST /api/v1/mcp/tools` —— body `{ server, refresh? }`，宿主以 `tools/call` 调 `mcp.tools`，把能力值原样返回；组件没在跑是 409，包的工具错误是 502，返回的不是 MCP 工具结果也是 502，文本带原因。
- 两者沿用 `/api/v1` 的认证与 CSRF 规则。

编辑器（#616）只用这两个只读路由；server 的增删改在设置页。左侧「节点」分类里的「MCP 客户端」插入一个空的 `mcp.call` 节点，每个节点在自己的检查器里独立选 server 与该 server 下的任意工具；目录里的工具行可以点击或拖到画布，拖拽会带上 server/tool 预填（#653/#657）。顶部搜索跨分类命中 MCP server 与工具，并自动展开命中的 server；每个 server 默认显示 50 个工具，超出用「显示更多」，搜索不受这个上限限制。保存流定义前编辑器会重新取一次 server/工具目录：组件未安装、未运行、server/工具未知、超时、鉴权或回环错误都会显示在节点与检查器里并拦住保存；工具没有可渲染的 `inputSchema` 时，`arguments` 退回原始 JSON 文本域。

## 回环

包不得把 svcd 自己的 HTTP 管理/UI 面当作上游 server，否则一条 flow 会绕回宿主（带管理工具时还会带上 operator 权限）。判定分两半：

- **保存期**（宿主）：server 的 url 命中宿主自己的监听端口、本机地址（loopback / `localhost` / 未指定地址 / 绑定 IP）且路径以 `/api/v1` 或 `/plugin-ui` 开头时拒绝；server 名是保留 id（`svc`/`svcd`/`mcp`）时也拒绝。HTTP 配置保存与 `plugin editconfig` 都走这条。
- **运行期**（包）：宿主 spawn core 包时注入 `SVCD_SELF_BIND=host:port`，包在调用前重复同一条判定，防止手改配置文件绕过保存期检查。
- **`/mcp` 面不计入回环**（#1169 决定）：只拒绝 `/api/v1` 与 `/plugin-ui` 前缀；指向宿主 `/mcp` 不会被保存期或运行期拦截。保留名仍是 `svc`/`svcd`/`mcp`，`local` 已不是保留名（Agent 的 local 自调用桥见 ADR-0071）。

外部 server 恰好也暴露叫 `flow.*` 的工具**不**算回环——那是外部执行，与本机 registry 无关。

## 失败语义

未知 server、未知工具、鉴权失败（401/403）、超时、结果超过 1 MiB、JSON-RPC 协议错误由包给出明确文本；超过内联上限的结果走 `$blob`，不截断。流式/进度事件暂不接 flow 的 `events`（包按请求-响应工作），需要时另开票。

## 相关

- 客户端包：[webxxxxx/plugins#51](https://github.com/webxxxxx/plugins/issues/51)
- 宿主侧：[#615](https://github.com/webxxxxx/plugin-manager/issues/615)
- 编辑器：[#616](https://github.com/webxxxxx/plugin-manager/issues/616)
- MCP 客户端节点与入口文案：[#653](https://github.com/webxxxxx/plugin-manager/issues/653)
- 编辑器目录分类、拖拽与全局搜索：[#657](https://github.com/webxxxxx/plugin-manager/issues/657)
