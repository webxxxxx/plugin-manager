# 插件声明宿主最低版本（minSvcd）

## Status

Accepted（2026-12-02），落地 #462。

## Context

- 新 meow 的 `tray` 用了 `items`（svcd 0.1.76 才引入）。装到 ≤ 0.1.75 的宿主上时，`Tray` 的 `deny_unknown_fields` 只报 `unknown field items`；用户看不出“要先升级 svcd”。
- `deny_unknown_fields` 本意是抓清单错别字，但代价是旧宿主对新特征的错误不可读。
- 清单顶层没有 `deny_unknown_fields`，新字段可以被旧宿主**忽略**；但 `Tray` 这类子结构的未知字段会在反序列化时直接失败。

## Decision

- 清单新增可选字段 `minSvcd`（`x.y.z`）。插件用到某版本才有的清单特征时，必须把 `minSvcd` 提到引入该特征的版本；同时尽量 bump `schema`。
- `parse_manifest` 先把原始 JSON 解析成 `Value` 做 **preflight**，再反序列化：
  - `schema > MAX_SCHEMA` → “needs a newer svcd”；
  - `minSvcd > 当前 svcd 版本` → “plugin requires svcd >= X; this daemon is Y — upgrade svcd first”；
  - `minSvcd` 格式非法 → 明确报错。
  版本不够时不再进入字段反序列化，避免先撞上 `unknown field`。
- 反序列化因数据错误（未知字段/形状不对）失败时，错误追加 “if this package was built for a newer svcd, upgrade svcd first”，保留原始 serde 细节在前。
- `validate_manifest` 校验 `minSvcd` 格式；`plugin verify` / `bundle` 走同一规则。

## Considered options

- **把 `Tray` 的 `deny_unknown_fields` 去掉**：旧宿主会静默忽略 `items`，插件能装上但托盘不显示，用户更难判断；也放过真正的错别字。
- **只 bump `schema`**：旧宿主先反序列化字段，仍然会报 `unknown field items`，到不了 schema 检查；必须配合 raw preflight 才有可读错误。
- **商店按 `minSvcd` 过滤**：唯一能保护“没有 preflight 的旧宿主”的手段，但属于 plugins 仓库的商店侧，本次先记录为跟进。

## Consequences

- 新宿主（含本 preflight 的版本）会先给可操作的升级提示；旧宿主仍会看到未知字段，需要商店过滤或手动升级 svcd。
- `minSvcd` 是**作者声明**，不验证插件实际用到哪个特征；写低了仍可能运行期撞未知字段（到时也会得到升级提示）。
- 顶层未知字段继续被忽略（沿用现状）；子结构的未知字段走升级提示。
- 包在旧宿主上被拒绝的产品行为不变，只是错误信息可操作。
