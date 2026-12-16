# 部署档：flow 预算的档位上限

## Status

Accepted（2026-12-08，#727 / P5-A）。新配置键 `profile`；不改内存预算（ADR-0026）与调用信封的调用预算。

## Context

- [flow IR 与 runtime 规格](../specs/2026-12-07-flow-ir-and-runtime.md) §23.1 定了 `profile`（`edge` / `pc` / `server`）× `mode`（`standalone` / `federated` / `hosted`）两个正交轴，§23.3 给了三档的资源预算表；产品需求 FR-12.6 要求「编译期检查 requirements，不支持则拒绝」。
- 实现现状：三层预算（定义期 / run 期 / 准入背压）已经落在 `flow_*` 配置键与引擎里（`docs/flow-semantics.md` §8），但**所有值都是 operator 配置**，没有部署上限；§23.3 的表孤立地留在规格里；`contract.requirements` 在 `src/flow/doc.rs` 只有字段，全仓没有一处检查。
- 派生链已经有两个「上限」概念：内存预算（进程峰值，ADR-0026）与调用信封的调用预算（单次调用）。再引入一个不说明边界的名词会让人分不清哪一个是物理事实。

## Decision

- **`profile` 是运行时配置键**：`edge` / `pc` / `server` / `auto`（默认）。`auto` 由内存预算推导：<256 MiB → `edge`，<2 GiB → `pc`，否则 `server`。编译期能力（feature 裁剪）仍决定「这个二进制能不能提供某能力」，档位不替代它。
- **档位给出 `Caps`**：展开节点、单 run 调用、并行 step、图深度、journal 事件与字节、缓存条目。§23.3 里还有两个维度没有接线，如实记为欠账：`loop items`——v4 规格 §5 有 `loop` 节点，但当前 `src/flow/doc.rs` 的 `Node` 枚举还没有它（规格与实现先于本 ADR 就漂移），等节点落地后再接；`事件缓冲`——引擎仍用常量（每 step 256 条 / 64 KiB、每 run 256 KiB），未按档位下发。两项都进入 #747 的校准范围，不在本 ADR 里伪造没有消费方的字段。数值取自 §23.3，标 provisional。
- **内存预算是硬天花板**：预算低于档位预期时 `Caps` 线性缩小并保留下限；预算高于预期时档位表不放大——档位是部署承诺，调大预算不会把 edge 变成 server。
- **默认值被压低不记改写，显式值被夹取要记改写**：未写的键取 `min(文档默认, 档位上限)`；写进文档且超上限的值被夹取，启动报告里记一条 `profile-cap`（`svc status --resources` 可读，日志逐条输出）。夹取面是五个键：`flow_parallel_steps`、`flow_max_steps_per_run`、`flow_journal_max_events`、`flow_journal_max_bytes`、`flow_cache_max`。
- **加载期检查**：`contract.limits` 超过档位上限 → `flow.limit.nodes` / `flow.limit.depth`；`contract.requirements` 按 §2 的五个字段检查，能判定的四条各给一个错误码：`ui: required` 在 edge 拒绝（§23.4 edge 允许 API-only），`event_ingress: required` 只在 server 被承认（§23.2），`network: inbound` 在 edge 拒绝（§23.2 edge 的 HTTP API 是「可选（LAN）」），`storage: shared` 一律拒绝（平台存储只在 hosted 形态）。`memory` 是文档自述的档位（默认 `normal`），不是对宿主的要求，不拒绝。
- **入口**：`flow validate`（v4 本地路径）先过档位检查再编译；v4 loader 的 `validate_with_catalog` 接收 `DeploymentCaps`，P4 接控制面时由组合根传入。

## Considered options

- **编译期 feature 决定档位**：同一二进制不能跨档，发布多份产物；feature 已经用于「有没有 flow/http/gui」，再用它承载资源承诺会让构建组合爆炸。
- **只从内存预算推导、取消 profile 轴**：物理上够用，但 §23.2 的 UI/功能差异与「同一 IR 跨档可移植」需要一个显式的部署声明；而且预算相同的两台机器可能一个是 PC 一个是服务器。
- **不设档位，只保留文档自校验**：DEP-1 的「静态上限 + 默认并发」落不了地，edge 设备仍按 server 量级的默认值跑。

## Consequences

- edge 设备上默认并发与预算自动降到档位量级（并行 2、单 run 256 次调用、journal 1 MiB、缓存 100）；server/pc 的现有默认值不变（默认值只会被压低，不会被抬高）。
- 新键出现在 `README.md` 的配置表、`svcd.conf.example`、`config_doc`（设置页）与 `svc status --resources`；改档位需要重启 daemon。
- 术语要分开：`DeploymentProfile`（部署承诺）vs `platform::resources::ResourceProfile`（本机探测）vs 内存预算 vs 调用预算，已写进 `GLOSSARY.md`「部署档」。
- 档位表是 provisional：实测校准（#747）可能调整数值，改表不需要改代码结构。
- v4 引擎接控制面（P4）之前，加载期检查只经 `flow validate` 的本地路径生效；P4 接线时必须把 `DeploymentCaps` 传给 loader，否则这道检查在 daemon 路径上不生效。

## 修订（2026-12-11，[ADR-0066](0066-capacity-mode-for-pc-and-server.md)）

`profile` 的职责从「只夹 flow 上限」扩大为「决定预算策略与派生表」：档位先定（显式
`profile`，或由不带 cap 的预算推导），再决定预算上限（edge 用 `MEM_LEVEL`，pc/server
用可用内存减保留）与派生口径（edge 三列形状表、pc/server 容量模式）。flow 上限仍是
它的职责之一，`profile-cap` 覆盖说明不变。

## 修订（2026-12-16）

部署档不再限制节点数：`Caps.max_nodes` 已删除，加载期不再按实际图规模（含嵌套 body）
拒绝文档，也不再把 `contract.limits.max_nodes` 与档位比较。图规模只受文档自己声明的
`contract.limits.max_nodes`（结构校验）与运行期预算约束；部署档保留递归深度等上限。
当时按 #815 补的节点数强制随之撤销。
