# 控制通道的 User 端点对本地用户开放

## Status

Accepted（2026-12-02），落地 #455；修订 ADR-0017 的访问模型。

## Context

- 桌面客户端 `svc ui` 以普通用户运行：托盘的启停、能力调用与 `tray.state` 轮询都走控制通道的 User 端点。
- User 端点的 ACL 只给 SYSTEM / Administrators / `svcd` 组，而 `svcd` 组安装后默认是空的。普通用户启动的客户端因此全部拿到 `拒绝访问 (os error 5)`：托盘点击静默失败、状态永远不同步，看起来像同步代码坏了。
- 文档让用户“加入 `svcd` 组或用管理员终端”，但普通用户不会做，而且改组后还要重新登录。结果就是桌面托盘对非管理员不可用。

## Decision

- **Windows**：User 命名管道的 DACL 在 SYSTEM / Administrators / `svcd` 之外增加 `Users` 的读写。该 DACL（`Acl::shared`）只用于 User 管道；config 目录用的是 `shared_read_only`，不因此放宽。
- **Unix**：User socket 从 `0660` 放宽到 `0666`；Admin socket 仍 `0600`。
- **分档不变**：daemon 侧仍按端点拒绝越档方法；Admin 档（安装/卸载/配置写/导出/验签）只接受 Admin 端点，管理员之外仍不可用。
- `svcd` 组保留：已有部署与安装计划不必回滚，只是不再是普通用户使用的前提。

## Considered options

- **安装器把安装用户加入 `svcd` 组**：只覆盖那一个用户，后加用户/多用户机器仍要手工，而且组成员变更要重新登录才进令牌。
- **客户端改走 HTTP + 会话 token**：没有通用的能力调用路由，登录模型也比通道的端点分档复杂；为了托盘换一条面，不值得。
- **保持现状，客户端把“拒绝访问”显示出来**：能解释问题，但用户仍然用不了。

## Consequences

- 任何本地登录用户都能查询、启停服务、调用插件能力；停服务是本地 DoS 面，能力调用以 daemon 身份执行。Admin 档不受影响。
- 远程仍不可用：Windows 命名管道需要网络登录（`Users` 不含网络登录），Unix 只在本机。
- 安全边界从“svcd 组”变成“本地交互用户”；部署方若要收紧，仍可把 `Users` 从 DACL 去掉并继续用组（需要改代码/策略）。

## 修订（2026-12-02, #457）

- 服务的 SD（安装时 `sc sdset`）给 Interactive Users 增加 `RPWP`：普通用户可以直接 `sc start/stop svcd`，否则服务被停之后只有管理员能再拉起，客户端 bootstrap 也会失败。SYSTEM/Administrators 全权、SU 只读不变。
- 安装/升级在 `sc config/start` 之前先 `sc stop`（允许未运行）：只替换文件而不重启进程时，旧 daemon 会带着旧代码和旧管道 ACL 继续跑，本次权限变更要等下一次真正重启才生效。

## 修订（2026-12-02, #458）

- Linux：systemd 安装写 `/etc/polkit-1/rules.d/60-svcd.rules`，只对**本机活动会话**（`subject.local && subject.active`）放行 `svcd.service` 的 `start` / `stop` / `restart`；远程会话仍要管理员。卸载删除这条规则。对应 Windows 服务 SD 里的 `RPWP;;;IU`。

## 修订（2026-12-02, #460）

控制端点的 DACL 由**安装模式**决定，不再看 config 是否在 `%ProgramData%\svcd` 下：user mode（`user_mode()` 为真）→ private；system mode → User 用 shared、Admin 用 admin-only。自定义 prefix 的系统安装（例如 `d:\svcd\config`）以前会落到 private，`Users` ACE 永远不生效；现在与默认 prefix 一致。

## 修订（2026-12-02, #464）

- **Admin 端点也对本地用户开放**：原文写「Admin 档只接受 Admin 端点，管理员之外仍不可用」。实际上这没有阻止任何本地能力——回环 HTTP（ADR-0010）与 `/mcp`（#463）早就把同样的管理权限给了同一个本地用户，只是控制通道还在按要求提权，造成「换个传输方式少 12 条工具」。现在两个控制端点用同一个 DACL / socket 模式（Windows `Acl::shared`，Unix `0666`），端点的作用收窄为分派。见 [ADR-0043](0043-local-authority-is-not-split-by-endpoint.md)。
- 原文的代价清单因此更新：本地用户能做的事从「查询、启停、能力调用」扩展到「安装、卸载、配置写、导出」——在 system 安装下等于以 daemon 的身份执行代码。这条代价在 ADR-0043 的 Consequences 里写全，并作为产品决定而非实现缺陷记录。
