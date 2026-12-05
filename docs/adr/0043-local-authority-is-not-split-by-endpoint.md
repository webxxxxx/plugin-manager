# 本地权限不按端点分档

## Status

Accepted（2026-12-02）。落地 #464。修订 [ADR-0041](0041-control-channel-user-endpoint-is-local-user-visible.md) 的「Admin 档只接受 Admin 端点、管理员之外不可用」。

## Context

ADR-0041 让 User 端点对本地用户开放，Admin 端点仍只给管理员/root；ADR-0010 让回环 HTTP 免登录。两条规则各自成立，但放在一起就出现了同一台机器上的三种答案：

- `svc` / MCP stdio 桥走控制通道：Admin 方法只能连 Admin 端点，system 安装（服务以 SYSTEM 运行）下普通用户被拒（Windows `os error 5`，Unix 连不上 0600 的 socket）；
- HTTP `/api/v1`：回环免认证，普通用户可以直接装插件；
- HTTP `/mcp`：#463 之前无条件要 Bearer，#463 之后与 `/api/v1` 相同。

结果：同一个本地用户、同一台机器，换个传输方式就少 12 条 MCP 工具；而且限制住的那两条路旁边，还有一条已经给出同等权限的路。这个分档不构成安全边界，只制造困惑——它没有阻止任何事情，只是让 stdio 与命令行看起来更严格。

## Decision

**本地权限不再按端点分档：两个控制端点对本地用户同样开放。**

- Windows 系统模式：User 与 Admin 端点都拿 `Acl::shared`（SYSTEM / Administrators / `Users` / `svcd` 组）；删除 `AclKind::AdminOnly` 与 `Acl::admin_only`。
- Unix：两个 socket 都是 `0666`（Admin 原来 `0600`）。
- user 模式：两条端点仍是 `private`，只有 daemon 的所有者能连；多用户机器上 user mode 实例天然互不可见。
- 端点的作用收窄为**分派**：方法该走哪条端点、daemon 拒绝「Admin 方法走 User 端点」的检查都保留，但它们不再是授权闸门。
- 远程 HTTP（`bind` 非回环）仍要 `auth_passwd` 的 Bearer；这条没有变化。

副作用（也是需求的一部分）：`svc lan passwd`、`plugin install` 等 Admin 方法在 system 安装下不再需要提升的终端，普通用户开箱可用；stdio、回环 HTTP、`svc` 命令行三条路对本地用户给出同一份工具面。

## Considered options

- **只给 MCP 开一条旁路**（stdio 桥在 `PermissionDenied` 时改走回环 HTTP）：能少动 CLI 的 ACL，但需要两套到同一个方法的路径，而且它授予的权限与放开端点完全相同——只是把同一个决定藏在桥里，更难审计。
- **保持分档，要求管理员代设密码后远程/HTTP 用 Bearer**：这就是本次改动之前的现状，普通用户仍然要在「装不了」和「让管理员配一个共享密码」之间选，和「本地可信」的既有定位冲突。
- **按用户签发 admin token**：更细、可撤销、可审计，但要新增凭据机制与存储；它不与本决定互斥，属于后续加固方向。

## Consequences

- **system 安装下，本机任何用户都能安装插件、写配置、关 daemon —— 也就是以 daemon 的身份（SYSTEM / root）执行代码。** 这不是新增面：`/api/v1` 与 `/mcp` 在回环上早已如此（ADR-0010 / #463），本决定只是让控制通道与它们一致，并把这个结论写成产品决定而不是实现漏洞。
- `svcd` 组与「用管理员终端」不再是本地使用的前提；保留组是兼容已部署的 ACL。
- 多用户或需要真实边界的部署：用 user mode 安装（每个用户自己的 daemon），或者等后续的 admin token 机制；在那之前不要把 system 安装的 daemon 暴露给不受信任的本地用户。
- `Endpoint::for_method` 的分档表仍是方法分类的唯一来源，`tier` 字段与它的一致性测试继续有效；只是它不再解释为「谁能调」。

## 修订（2026-12-02, #463 关联）

`#463` 先把 HTTP `/mcp` 归位到 bind 推导的 S9 准入（回环免登录）。本 ADR 继续把同一条原则推到控制通道，两者合起来才是「本地一个权限」。

## 修订（2026-12-06, #627）

「组不再是前提」落到实现：`Acl::shared` / `Acl::shared_read_only` 在宿主没有 `svcd`
本地组时省略该 ACE，而不是让端点绑定失败。`Users`（端点）与 SYSTEM / Administrators
（目录）本来就覆盖了所有相关主体，组只服务已部署的旧 ACL；安装计划仍在 `sc create`
之前建组并验证（#152）。这样未装服务的 elevated 宿主（CI runner）也能起 daemon。
