# 管理工具是 flow target

## Status

Accepted（2026-12-06，#636）。修订 [ADR-0038](0038-management-tools-are-the-control-surface.md)
“管理工具只属于控制面、不是 flow target”的边界；MCP 面的 `svcd.*` 命名空间与
控制通道分档不变。

## Context

flow 编辑器一直把内置 `svc` 的 `svc.version` / `svc.health` 当能力目录的一部分，
但维护者要求：目录里去掉内置 `svc`，把 `svcd` 的全部管理工具放进去，让 flow 能编排
安装、启停、日志、flow 管理等运维动作。

这撞上 ADR-0038 的两条结论：

1. 管理工具不是注册表能力，`registry.call` 不认 `svcd.*`；
2. 管理工具的调用由面（CLI / HTTP / MCP）翻译成控制方法，daemon 的 `tools/call`
   只表示“调一个服务能力”。

如果只把 `MANAGEMENT_TOOLS` 的行塞进 `flow.targets`，编辑器能拖出节点，但
`check_targets` 会报 `unknown service "svcd"`，运行期也没有调用路径——那是一个
撒谎的目录，不是实现。

## Decision

- **一张表**：管理工具的唯一拼写从 `face/mcp_tools.rs` 下沉到
  `wire/control/management.rs`；每条除 MCP 已有的 name / description / inputSchema /
  method / tier 外，再声明 flow 需要的 `effect`、`idempotent`、`timeout_secs`。
  MCP 面与 flow 面都从这张表投影，不再有第二份名单。
- **flow target 投影**：`flow.targets` 追加 `service: "svcd"` 的行，capability 是去掉
  `svcd.` 的短名；行带 `state: "tool"`、`kind: "core"`、`category: "builtin"`、
  `tier` 与 `inputSchema`。管理工具没有作者声明的 `outputSchema`，编辑器显示一个
  整块输出端口。
- **校验**：`check_targets` 对 `svcd.*` 查共享表；未知工具是 `flow.target`；
  `cache` 只允许 `effect: read` 的管理工具；入口 `effect` / `idempotent` 的强度检查
  与 registry 能力同一套；`stream` 在 `svcd.*` 上拒绝（它们没有事件通道）。
- **执行**：step 调用不经过 `registry.invoke`。引擎 tick 收集 `svcd.*` 调用，tick 返回
  后由 daemon 把它们作为普通控制请求交给 `Daemon::handle`；回复被投影成
  `Reply::Value`，错误按 `Problem` 映射成 `Failure`。因此控制方法解析、User/Admin
  端点、安装/启停的异步推进都只有一条路径。
- **分档**：`flow.targets` 行暴露控制面的 `tier`；实际调用走
  `Endpoint::for_method`。flow 运行在 daemon 内部，没有独立的调用方身份档位——能写
  一条 flow 定义与能让它调用 Admin 工具是同一权限级。这是本决定最重要的安全后果。
- **取消**：step 取消时完成回调给 `Cancelled`；已经交给控制面的命令允许继续跑完
  （控制通道没有通用的“撤销已受理命令”协议）。需要回滚的运维动作由 flow 自己写
  补偿步骤。
- **`svc` 不删**：内置 `svc` 仍是注册表服务，旧 flow 里的 `svc.health` 继续能加载、
  校验、运行。编辑器能力目录只是不再把它作为新节点来源（#636）。
- **编辑器**：`flowEditorRenderCatalog` 过滤 `service === "svc"`；`svcd` 组按普通
  `builtin` 行显示。节点表单与端口仍全部由 schema 生成，不为某个管理工具写特判。

## Consequences

- `wire/control` 多一份协议表，`face/mcp_tools` 与 `supervise/ops/flow_admin` 都读它；
  新增管理工具必须同时决定 flow 的 effect / idempotent / timeout，不能再只加 MCP 行。
- flow 定义可以编排 `svcd.install` / `svcd.start` / `svcd.shutdown` 这类动作。这是
  有意的能力，不是漏洞；票面与 ADR 都写明“flow 作者与 Admin 同级”。
- 控制面调用从引擎 tick 里移到 tick 之后、仍由事件循环串行执行；异步安装/启停的
  pending 表与阻塞池不变。
- 管理工具没有契约 outputSchema，`flow.targets` 的输出端口是不透明的；要字段端口，
  仍需在表里补 schema，而不是在编辑器里猜。
- ADR-0038 的 MCP 结论不变：`svc.*` 仍是内置服务的能力面，`svcd.*` 仍是管理工具名，
  只是 flow 多了一条受控的调用路径。
