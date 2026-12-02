# 托盘菜单项是能力调用

## Status

Accepted（2026-12-02）。落地 #449；扩展 [ADR-0036](0036-desktop-shell-is-wry-tao.md) 的桌面客户端托盘。

## Context

- 托盘条目原本只有一种动作：manifest `tray {name, command, default?}`，右键执行一条 shell 命令，双击执行 `default`。命令是新起的子进程，**碰不到已经在跑的插件进程**，所以 wireguard 这类「off / tun / tproxy」必须作用在运行中实例上的动作做不了。
- 插件能力已经有一条完整的跨进程调用链：控制通道的 `tools/call`（User 档）→ daemon `handle_tool_call` → `registry.call` → slot 把 `tools/call` 帧写进插件 stdin。`svcd upgrade` 已经用这条路从 CLI 进程调 `plugin-store`。
- 托盘还需要：多个一级项、一个双击默认、同组互斥的选中态。

## Decision

- **清单加法式扩展**：`tray.items[]`，每项 `{id, label, group?, checked?, ...}`，**恰好一种**投递：
  - `call`（+ 可选 `args` 对象）：能力名，必须在该 manifest 的 `capabilities[]` 里声明；
  - `action`：客户端内置动词 `open` / `stop`；
  - `command`：旧的 shell 行，保留为逃生口。
  没有 `items` 的旧条目行为完全不变（`command` 是唯一菜单项，`default` 是双击的 shell 行）。
- **投递**：桌面客户端把 `call` 翻译成控制通道请求
  `tools/call {name: "<id>.<cap>", arguments: args}`，与 MCP 工具 `<id>.<cap>` 是同一份实现、同一套入参 schema。服务没跑时先发 `tools/call {name: "<id>.start"}`（`start: false` 可关掉），再投递；失败、超时、call id 日志都复用既有调用路径。
- **默认**：`default` 指向 item id；省略时有 `ui` 的插件双击打开主界面，没有 `ui` 用第一项。双击走同一派发。
- **分组**：`group` 是单选组，同组互斥。客户端用 `Selection` 记住每组最后一次**成功**投递的项，重开菜单仍选中；`checked: true` 只是初始提示，每组最多一个。原生 `CheckMenuItem` 会自己翻转，客户端在点击后先用记忆的选中态 `sync_checks` 复位，成功回调里再 `set_checked` 选中新项并清掉同组其他项；失败时不改选中。
- **有界**：items ≤ 16；item id / group 限 `^[a-z][a-z0-9_-]{0,31}$`；label 1..64 字符、无控制字符；args 必须是对象且 ≤ 4 KiB；内置 `action` 不得进组。

## Considered options

- **新增控制方法 `tray.action`，daemon 只给插件发一条通知帧**：清单更短，但要新协议、插件要新实现一条通知，而且没有返回值，失败不可见；能力面已经提供了同样的表达力。
- **维持 shell 命令，只把 item id 放进环境变量**：托盘仍然碰不到运行中的进程，插件得自建 IPC，等于把问题推给每个作者。
- **选中态由插件上报**：更准确，但需要客户端周期轮询/重建菜单或新的推送通道；本次先做客户端记忆，插件在别处改模式导致的滞后另开票。

## Consequences

- 点击依赖 daemon 可达；`open` 与 `command` 仍在客户端本地执行，不受影响。
- `tools/call` 的失败（含 MCP `isError`）会回投到事件循环：主窗口在时 toast，否则写 stderr；纯托盘仍没有系统通知。
- 托盘动作与 MCP 工具是同一入口，同一能力不需要两套实现。
- 手工/CLI 改模式后托盘选中态可能滞后，直到下一次托盘点击或清单的 `checked` 初值；这是已知边界。
- 旧包不用改；新包在旧 daemon 上会因 `Tray` 的 `deny_unknown_fields` 在安装时报 `unknown field items`。

## 修订（2026-12-02, #450）

选中态不再只靠客户端记忆：`tray.state` 可选声明一条能力，客户端在 daemon ready、每次托盘动作成功后、以及每 30 秒轮询时读一次 `{"checked": {"<group>": "<item>"}}`（接受原始对象、`structuredContent.checked` 或 MCP `content[0].text`），校验 group/item 存在后覆盖 `Selection` 并重刷原生勾选。读失败（未运行、能力报错、解析失败）静默保持现状，不 toast；同一插件同一时间只有一条 in-flight 读，轮询会跳过忙的插件。

仍然不做推送：插件没有反向通道，30 秒是刷新精度的上限；`checked` 保留为首次启动、第一次轮询回来之前的初值。

## 修订（2026-12-02, #451）

`default` 省略时改为「有 `ui` 就双击打开主界面，没有 `ui` 才用第一项」（原来的「有 `open` 项用它」删除）。`open` 项仍然可以显式放进菜单，但双击不再优先找它。


## 修订（2026-12-02, #453）

插件页（跑在客户端的 WebView 里）可以发一条 `{"type":"tray.state"}`（≤ 4 KiB）给宿主：客户端收到后立刻对该插件做一次 `tray.state` 读取并重刷勾选，不用等 30 秒轮询。30 秒轮询保留为兜底，页面没实现或没发消息时仍会收敛。页面只能触发刷新，不能直接写托盘状态——状态仍以插件的 `tray.state` 能力为准。

## 修订（2026-12-02, #459）

收口 `/code-review` 时把三条已经落地、但票面没写的行为补记为决定：

- **`action: open` 需要 `manifest.ui`**：`verify/tray.rs` 在安装时拒绝没有 `ui` 的 `open` 项。显式 `open` 项没有可打开的页面，运行期只能静默失败；提前拒绝比让用户点了没反应好。`default` 省略时的回退规则（#451）不受影响。
- **分组 `call` 成功后 reload 插件窗口**：托盘改了模式，插件自己的页面通常按旧状态渲染；reload 让两个面同步（#452）。代价是页面状态丢失，所以只对分组项做。
- **`call` 的 start 请求无条件发**：daemon 的 `plugin.start` 对运行中的服务是 no-op（`start_layer` 跳过 Running），所以「先 start 再投递」与「只在没跑时 start」观察等价；服务启动失败时点击如实报 start 失败。

## 修订（2026-12-02, #461）

客户端启动时的托盘范围按启动方式收窄：`svc ui`（svcd 快捷方式）只建 svcd 图标；`svc ui --plugin <id>` 只建该插件的图标。插件窗口打开时由 `ensure_plugin_tray` 按需补建。此前启动扫描会建出所有已安装插件的托盘，导致 svcd 快捷方式带出 meow 的图标。
