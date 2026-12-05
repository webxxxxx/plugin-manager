# 管理工具是控制面的投影，不是服务能力

## Status

Accepted（2026-12-01）。落地 #420。

## Context

- MCP 面今天只暴露插件能力加内置 `svc.version` / `svc.health`；svcd 自己的管理能力全在控制通道里（`face/control.rs` 的 `Command`），由 CLI、HTTP 管理 API 和网页控制台三家共用。规格 §5.2 与 GLOSSARY 写过 `svc.list` / `svc.describe`，代码里没有。
- README 的「AI agent ① 运维 agent：查状态、启停、读日志」因此只有一半地基。
- 最直觉的做法是把它们申报成内置 `svc` 服务的契约能力。但 `BuiltinLauncher::launch(&contract, &spec)` 没有 daemon 上下文：`svc.list` 要读 supervisor 的实时表，`install` 还要 manage 与装配点的跨域编排。让一个服务「列出并管理它的兄弟」在语义上也不成立——管理是 daemon 的职责，不是某个服务能做什么。
- 另一个直觉做法是在 `Daemon::handle_tool_call` 里认 `svcd.*` 名字。但 `tools/call` 到达 daemon 时只剩方法名，不带调用方权限：stdio 桥、HTTP 面、只读档的 `svcd` 组用户发来的是同一条请求。daemon 若照做，Read-only tier 就能靠 `tools/call` 安装插件，绕过 Admin 端点 ACL。

## Decision

- **命名空间 `svcd.*`**，`svc.*` 继续只表示内置服务的契约能力。`svcd` 与 `svc` 一起成为保留 id（插件清单与 `services.d` 定义都拒绝），否则一个叫 `svcd` 的服务会撞 `svcd.start`。
- **一张表**：`face/mcp_tools.rs` 的 `ADMIN_TOOLS` 是管理工具的唯一拼写，每条记录 name / description / inputSchema / 控制方法。daemon 把它投影进 `tools/list`（与注册表工具同页、按名字稳定排序），MCP 面用它把调用翻回控制方法。
- **调用在面里翻译，不在 daemon 里**：`face/mcp.rs` 认出 `svcd.*` 后，用工具参数直接请求对应的控制方法。daemon 的 `tools/call` 仍然只表示「调一个服务能力」，`registry.call` 不认 `svcd.*`。
- **权限就是端点权限**：控制通道已有的 `Endpoint::for_method` 分档继续生效。stdio 桥按方法选端点，只读档用户连 Admin 端点都连不上（`PermissionDenied`），得到一个可自纠的工具错误；HTTP `/mcp` 在 daemon 进程内请求，天然拥有 daemon 的权限，这与 `/api/v1` 用密码得到的管理权一致。
- **新增只读方法 `svc.logs`**：`id` 可选（省略 = 合并全部日志）、`lines` 1..=1000（默认 200）、`level`。合并视图的投影从 `cli/svc/logs.rs` 下沉到 `platform/log.rs`，CLI、MCP 与 `GET /api/v1/logs/{id}` 共用一份实现。
- **错误投影**：管理失败是工具执行失败（`isError: true` + 文本），模型可以自纠；连接被拒也是工具错误且不杀桥；daemon 不可达沿用原来的致命路径。SSE 进度流不接管理工具——它们不产生插件进度，`prebody` 把这类调用交还给非流式 MCP 路径。
- **不暴露内部管线**：`tools/list`、`tools/call`、`registry.version`、`plugin.install_staged`、`svcd.ping` 不是「能力」，不进工具表。

## Considered options

- **申报成 `svc` 的契约能力**（ADR-0013 的字面路线）：三处投影自动带上，但需要给 `Launcher::launch` 加状态源参数，并让一个服务读全表；改动 SEAM S1 换来一个语义错误的模型。
- **在 daemon 的 `handle_tool_call` 里路由**：少一层翻译，但 `tools/call` 不带权限，daemon 只能要么全场放行（只读档可安装），要么编一个调用方档位字段（控制通道反而不该相信这种字段）。
- **只先做只读三件**：安全面最小，但用户明确要求开放全部管理能力；只读三件只是同一张表的子集，晚做不如一次做完。
- **把每一条管理命令写成一个独立 MCP 方法**：那等于在 MCP 层再造一套控制协议，CLI/HTTP/MCP 三份实现会漂移。

## Consequences

- `tools/list` 变成「固定的 17 条 `svcd.*` + 动态的插件工具」，连接内稳定；分页与 catalog 版本语义不变。
- 管理工具返回控制通道的原始 payload（`svc.list` 的 `{services:[…]}`、`svc.status` 的 `{summary,details}`），MCP 面只把它序列化成 `content[0].text`，不另造字段。
- 任何能看到 `tools/list` 的 MCP 客户端都看得到安装/卸载/关停；能不能执行取决于控制端点 ACL。这是有意的「列全表、按档拒绝」，不是按连接裁剪（MCP 规范禁止 `tools/list` 随连接变化）。
- `registry.call` 对 `svcd.*` 仍是未知工具；需要管理能力的客户端走 MCP 面（或直接调控制方法）。
- 规格 §5.2 与 GLOSSARY 里旧的 `svc.list` / `svc.describe` 工具名改成 `svcd.services` / `svcd.describe`。
- 管理工具把 CLI 已有的权限原样交给 LLM 客户端：prompt injection 能删插件、停服务、关 daemon。端点分档是唯一闸门，写操作没有额外的确认层——需要时再加只读开关或确认层，属于后续产品决定。

## 修订（2026-12-01, #430）

两处实现层面的决定，原文不动：

- **一个日志上限**：`svc.logs`、CLI `--lines` 与 HTTP `lines` 统一为 `platform::log::MAX_TAIL_LINES = 2000`（原文写的 1..=1000 作废）。原文说「合并视图的投影从 CLI 下沉到 `platform/log`」，但 HTTP 面仍自己拼文件名、自己 tail；本次把 `face/api/logs.rs` 也切到共享的 `log::tail_log`，三处读同一份实现。`platform` 只保留 `log_file(dir, base)` / `tail_log(dir, base, …)` 这类按 base 名命名的纯函数，不再出现「服务」这个领域词。
- **类型名与词表对齐**：工具表的类型从 `AdminTool` / `ADMIN_TOOLS` 改成 `ManagementTool` / `MANAGEMENT_TOOLS`——表里有 User 档工具，叫「admin」既不准确，也不符合 GLOSSARY 的「管理工具（Management tool）」。
- **分档以 `Endpoint::for_method` 为准**：#420 票面把 `svcd.reload` / `svcd.compat` 标成 Admin，但这两个控制方法（`svc.reload` / `svcd.compat`）本来就在 User 档。原文写的是「控制通道已有的 `Endpoint::for_method` 分档继续生效」，所以以代码为准，票面那两行作废；工具表每条显式带 `tier`，并由测试断言它等于 `Endpoint::for_method(method)`，表与通道不能再悄悄分叉。

## 修订（2026-12-02, #463）

- **HTTP `/mcp` 的准入与 `/api/v1` 是同一条**：原文说「HTTP `/mcp` 在 daemon 进程内请求，天然拥有 daemon 的权限，这与 `/api/v1` 用密码得到的管理权一致」。但 `/api/v1` 按 ADR-0010 在回环监听上免登录，`/mcp` 却无条件要 Bearer，两者并不一致。现在 `/mcp` 用同一个 `Lan::require_auth`：回环免登录，非回环要密码。因此 system 安装下普通用户也能用回环 HTTP 拿到全量 23 条；stdio 桥仍按控制端点分档（ADR-0041）。

## 修订（2026-12-02, #464）

- **「权限就是端点权限」收窄为分派**：原文说「stdio 桥按方法选端点，只读档用户连 Admin 端点都连不上」。`#463` 之后 `/mcp` 与 `/api/v1` 在回环上免登录、直接拥有 daemon 权限，控制通道却仍按端点拒绝本地用户，造成同一台机器上「换个传输方式少 12 条工具」。现在两个控制端点对本地用户同样开放（[ADR-0043](0043-local-authority-is-not-split-by-endpoint.md)），`Endpoint::for_method` 只决定方法走哪条端点；daemon 仍拒绝「Admin 方法走 User 端点」，那是分派正确性。工具表的 `tier` 字段与一致性测试不变。

## 修订（2026-12-06, #636）

- **管理工具新增一条 flow 调用路径，MCP/控制面结论不变**：原文说管理工具“不进
  `registry.call`”，仍然成立；flow 不再绕成虚拟服务，而是由 daemon 把 `svcd.*` step
  调用当作普通控制请求交给同一个 `handle`。工具表下沉到
  `wire/control/management.rs`，每条补 flow 需要的 effect/idempotent/timeout；见
  [ADR-0054](0054-management-tools-are-flow-targets.md)。
