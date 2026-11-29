# 插件配置 schema：表单是加法，原文是底线

## Status

Accepted（2026-11-29）。落地 #355；#356 补 TOML、数组下标、YAML 嵌套路径与 `group`/`secret`。
v2 见 ADR-0035：扁平字段清单被树模型取代，其余决定继续有效。

## Context

- 插件配置在 svcd 眼里是不透明字节：`GET/PUT /api/v1/config/{id}` 走 `text/plain`，控制台只有一个 `<textarea>`，字段拼错、漏填、类型写错都要等插件自己的 `configCheck` 才报。
- 配置格式由插件自定。现有插件里有 JSON、INI、YAML、TOML 和 `key = value` 纯文本；为了表单把所有插件改成 JSON 会制造一次没有收益的迁移。
- svcd 是一个 2 MiB 级的单二进制，不能为了 YAML/INI 引入完整解析库；仓库的自有约束是「能明确回退的路径优先于聪明的猜测」。
- 旧规格（§5.3）明确写过 svcd「不解析、不做 schema」。这条要改，但不能把 `configCheck` 的权威地位改掉：schema 只负责表单能安全编辑的那部分，插件自己的校验仍然是最后一道。

## Decision

- **schema 是包内的可选文件**，和配置模板一起签名。manifest 用 `configSchema` 指路；没写时按约定找 `<config>.schema.json`，再找 `config.schema.json`。声明了 schema 却没有配置模板、schema 不在 `files[]`、schema 本身不合法，都在安装时拒绝。
- **schema v1 是一个字段清单**：`format`（`json` / `ini` / `yaml` / `text` / `toml`）加 `fields[]`。每个字段有 `key`、`label`、`type`、`required`、`editable`、`options`、`default`、`description`、`group`、`secret`；`type` 决定控件：`string` 文本框、`text` 多行文本、`enum` 下拉、`multi` 复选框组、`bool` 开关、`integer` / `number` 数字框。`group` 只影响表单分节，`secret` 让控制台用密码框并在只读时打码。
- **服务端是校验权威**：`GET /api/v1/config/{id}/form` 返回字段值、schema 和原文；`PUT` 只接受 `{"values": {...}}`，按类型/必填/options/editable 校验，再交给既有 `replace_config` 跑 `configCheck`、写 last-good、原子替换。原有 `text/plain` 的 GET/PUT 和 `svc editconfig` 一行不变。
- **格式适配器只做明确子集**：
  - JSON：完整对象，点路径可带数组下标（`inbounds.0.listen_port`），未知键保留；
  - INI：根键 + `[section]`，保留注释、未知行、CRLF；
  - YAML：块映射的标量叶子（`dns.listen`）和内联标量数组；数组、块标量、锚点/标签、多文档一律报错；未知的嵌套块原样保留；
  - TOML：标量、内联数组和表/数组表路径（`scheduler.cron`、`detect.0.url`、`provider.0.zone`），保留注释和未知表；多行数组、内联表、带引号的键不支持；缺失的表按字段写入创建；
  - text：`key = value` 行，保留注释和未知行。
- **解析不了就回退原文**：`available: false` 附带原因和当前原文，控制台切回 textarea。适配器不猜、不重建整个文件、不丢掉它看不懂的行。
- 不引入新 crate；schema 文件上限 64 KiB，字段上限 256，配置仍受 1 MiB 上限约束。

## Considered options

- **统一 JSON**：实现最稳，零格式歧义；但 C/INI 插件必须改配置格式才能用表单，迁移成本和兼容性都不划算。
- **引入完整 YAML/INI 解析 crate**：能覆盖更多结构，但会改变单二进制的体积与依赖面，而且插件配置的语义仍只有 `configCheck` 知道；收益与风险不对称。
- **在浏览器里解析并重建配置**：服务端只收字符串，省掉适配器；但 CLI/API 拿不到同样的校验，且把「怎么改文件」交给不受信的页面，违背配置写入的单点。
- **让 schema 直接使用 JSON Schema**：标准、工具多，但要实现 `$ref` / `oneOf` / 嵌套对象才能生成表单；当前需求是一张扁平字段表，自描述格式更小、更容易在安装时报错。

## Consequences

- 旧 svcd 忽略 `configSchema` 字段，带 schema 的新包仍可安装；新 svcd 对没有 schema 的包保持完全旧行为。
- 插件作者加表单只需要多一个 schema 文件（或一个 manifest 字段），不需要改配置格式；不能安全寻址的结构（YAML 数组、TOML 多行数组等）仍用原文编辑器。
- 表单 PUT 的请求体受 `max_json_body_bytes` 限制（默认 64 KiB）；大段多行文本应提高该配置或继续用原文 PUT。
- schema 不合并升级字段、不做默认值物化：缺省且带 `default` 的字段只用于必填判断和占位提示，保存时没填就保持缺省。
