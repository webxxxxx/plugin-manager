# 商店/分发与审核的现状（#933，父地图 #927）

调查日期：2026-12-13。范围：`webxxxxx/plugins` 的 `plugins/store`、`plugins/store-ui`、`.github/scripts`、`docs/release.md`；`webxxxxx/plugin-manager` 的 `face/install*`、`face/api/installs.rs`、`manage/ops/install_plugin*`、`manage/check/verify/*`、ADR-0042/0050。只读调查，不含实现方案。

## 结论摘要

- **目录是一份静态 JSON 文件，没有目录服务。** `index.json` 由 GitHub Actions 从仓库里的清单 + GitHub Release 资产推导出来，提交回 `main`，再镜像到 Gitee 与七牛；客户端按固定顺序回退拉取。没有任何可写的目录 API，也没有「发布」「审核」端点。
- **审核协议不存在。** 能进目录等价于「清单在仓库 `main` 上 + 有 GitHub Release 资产 + 过 CI 的签名 job」。发布公钥用 environment secret，`release` environment 的 required reviewers 是唯一的「人工门」，但它是 GitHub 配置，不是代码里的协议。
- **签名只覆盖 `manifest.json` 一个文件**，装在 `.spk` 第二项 `signature.json` 里，Ed25519，host 用 `trust.d/<keyId>.pub` 验。**`index.json` 本身不签名**（无附件签名、无 catalog 摘要）。
- **`minSvcd` 只在宿主 `parse_manifest` 的 preflight 生效**；商店侧从列表到下载完全不看它（ADR-0042 明确把「商店按 `minSvcd` 过滤」记为跟进项，至今未做）。表单里唯一出现 `minSvcd` 的地方是 store-ui 自己的清单。
- **平台过滤在商店做，`minSvcd` 校验在宿主做，两者的判定时刻差着一次下载**：用户能看到、能下、能触发一个装不上去的版本，失败发生在宿主 install 阶段。
- **商店与宿主安装事务的边界很清楚：宿主拥有整个事务，商店只产字节。** 宿主 install job 调 store 的 `download` → store 把包写进 **host temp 的 `incoming/`** → 宿主复核路径在 temp 内 → 调 `plugin.install`（与 CLI 同一条路）。store 不安装、不落插件目录、不写 journal，浏览器从不接触 blob。
- **版本/回滚没有协议，只有安装策略。** 插件域允许降级（装旧版即回滚）；`keep-old` 把旧版本目录留在旁边、只切 `current`；`replace` 失败时按自身策略回滚。没有版本钉住、没有渠道（stable/beta）、没有自动回滚、没有审核状态机。
- **生成插件进商店缺的是「目录生产 + 审核」这一段**，不是安装或签名：宿主已经能装任何本地 `.spk`，签名/校验/策略/空间检查都在宿主侧；商店缺的是「谁能往目录里写一行、写之前谁批」。

## 一、目录数据从哪来

链条（全部落在 `webxxxxx/plugins` 仓库，`index.json` 是唯一契约）：

1. 每个插件有 `plugins/<id>/package/manifest.json`（展示与安装字段的权威来源）和 `build.json`（`kind` 等打包事实）。
2. `release.yml` 在 tag 上构建、**在独立的 `sign` job 用 `secrets.PLUGIN_SIGNING_KEY` 重打包并 `plugin verify`**（构建脚本拿不到私钥）；产物汇总 `.spk` + `SHA256SUMS` 后用 `gh release create/upload` 上传（`docs/release.md`「发布流程」）。
3. 发布成功后 `update-plugin-list` job 重新生成 `docs/plugins.md`、`docs/index.json`、`docs/core.json`，提交回 `main`（每份只保留每包/平台/设备的最新稳定版）。生成器是 `.github/scripts/update_plugin_list.py`：`load_sources()` 读清单，`enrich_rows()` 合并 release 资产，`build_kind()` 从 `build.json`/`CORE_LIST` 判 `kind`，`core_rows()` 产出只含 core 的那份。
4. 七牛镜像 job 把本版包推到 Kodo 空间**根目录**，被本版替换的旧文件移入 `history/<发布 tag>/`，**按空间实际列表重算根目录 `index.json`**（不是按本地目录拼），同时产出 `core.json`、`SHA256SUMS`（`.github/scripts/sync_qiniu.py`；行里带 `sha256`，`schema: 1`）。
5. 提交回 `main` 的目录文件走 `push_catalog.sh`：每次从最新 `main` 重新生成再直接 push，避免并发发布时 rebase 同一段 JSON。

客户端（store core 包）拉取顺序固定、不可配置（`plugins/store/src/main.rs:149` `catalog_sources`）：

- 七牛 `<qiniu_base>/index.json`
- Gitee `<gitee_base>/raw/main/docs/index.json`
- 一批 GitHub/jsDelivr/CDN 模板 URL（`main.rs:55-61`）

`package/config/config.json` 出厂值：`qiniu_base=http://spk.webx.xin`、`gitee_base=https://gitee.com/webxxxxx/plugins`、`github_base`、`github_raw_base`、可空 `github_token`、`release_cache_minutes=15`。

另外两条事实：

- store **编译期内置一份快照**：`build.rs` 把 `../../docs/index.json` 读进 `OUT_DIR/catalog_snapshot.json`，`main.rs:266` `include_str!`；首次启动无网也有列表可看，运行期缓存优先于快照。
- 目录只认「最新稳定版」：`update_plugin_list.py` 与 `sync_qiniu.py` 都按包/平台/设备去重，`history/` 只给被顶掉的旧文件（按发布 tag 分目录，不按版本）。

## 二、签名 / 平台 / `minSvcd` 校验在哪

| 校验 | 在哪 | 事实 |
| --- | --- | --- |
| `.spk` 结构 | 宿主 `manage/check/verify/tar.rs:26` | `manifest.json` 必须是第一项；`signature.json` 必须是第二项（`verify.rs:69`、`tar.rs:63`）；`files[]` 不得再列这两个名字（`tar.rs:321`）。 |
| 清单签名 | 宿主 `manage/check/verify/signature.rs:20` | Ed25519，`alg` 必须 `ed25519`，`keyId` 形态校验，公钥从 `trust.d/<keyId>.pub` 取；插件域 `Required`，core 域 `RequiredCore`（不安全开关到不了 core，ADR-0050）；`AllowUnsigned` 只给宿主级 insecure 模式；`Inspect`（`plugin verify`）不装也不拒。**签名对象只有 `manifest.json` 字节**。 |
| 信任根 | `docs/release.md` | 发布公钥 `docs/signing.pub`（指纹 af7c736c…），`keyId` 固定为 `signing`，所以文件名必须是 `signing.pub`；`svcd --install` 会把它写进 `<config>/trust.d/`，老机器要手动 `svc trust add`。`docs/release-key.pub` 是旧链接别名。 |
| 平台 | 商店 `catalog::select`（`plugins/store/src/catalog.rs:562`）+ 宿主 `manifest.rs` | 商店按宿主 target triple 过滤，无设备后缀视为该平台通用版；同一 `id+version+platform` 的通用版与设备版合并成一行带 `variants`（`catalog.rs:110` 注释）。宿主侧只校验 `platform` 含 `-`（是 target triple 形态），不做「包平台 == 本机平台」的硬拒。 |
| `minSvcd` | 只有宿主 `manage/check/verify/manifest.rs:58` preflight | 读原始 JSON，semver 非法 → `Problem::Invalid`；`minSvcd > CARGO_PKG_VERSION` → 「plugin requires svcd >= X; this daemon is Y — upgrade svcd first」（#462）。商店：全仓 grep 无任何 `minSvcd` 处理，`catalog::Entry` 也没有该字段。ADR-0042 第 28 行明确写「商店按 `minSvcd` 过滤…属于 plugins 仓库商店侧，本次先记录为跟进」。 |
| 包完整性（sha256） | 七牛目录行有，**商店不读** | `sync_qiniu.py:282` 给每行写 `sha256`；`catalog::Entry`（`catalog.rs:92-105`）只解析 name/version/platform/size/url/device/meta，没有 sha256。宿主下载后也不比对目录摘要：`upload.rs:224,293` 的 `Sha256` 只用于内容寻址临时 blob（`storage::release`）。即**目录与包之间没有传递性完整性绑定**。 |
| `kind` / 域 | 商店 `catalog::Kind`（`catalog.rs:20`）+ 宿主 `Domain` | `core` 包永不出现在插件列表；宿主按调用方给的 `domain` 决定落 `data/cores` 还是插件根，**从不读清单里的 `kind`**（`api/installs.rs:54` 注释，ADR-0050 修订）。 |
| 目录传输 | 商店 `main.rs:1531` | 只有 `qiniu_base` 是 https 时才要求 https 目录；出厂值是 **http**，所以默认首跳目录/下载走明文，靠签名兜底。 |

## 三、审核与版本/回滚

- **审核状态机：不存在。** store 的能力只有 `search / detail / changelog / refresh / download / download_status / download_cancel`（`plugins/store/package/manifest.json`），没有 publish/submit/review；宿主 API 也没有审核端点。当前唯一的准入控制：
  1. 清单合入 `webxxxxx/plugins` 的 `main`（仓库写权限）；
  2. 打 tag 触发 `release.yml`，`sign` job 需要 `release` environment 的 secret（发布流程文档建议给该 environment 配 required reviewers）；
  3. 包被 release 上传且目录 job 重新生成。
  → 「审核」实际上是**仓库代码评审 + GitHub environment 审批**，没有逐插件/逐版本的审核记录，也没有下架机制（下架只能从 `main` 删清单 + 重发目录；`history/` 只留旧包，不表达「已下架」）。
- **版本表达**：唯一版本事实是 `.spk` 清单里的 `version`（semver），目录按 `id/version/platform/device` 认包，`update_plugin_list.py` 只保留每身份最新稳定版；没有渠道、没有 yank 标记、没有最低宿主之外的兼容声明。
- **回滚**：只有安装策略（`manage/ops/install_plugin.rs:1` 模块注释即「暂存、校验后的提交、回滚与空间检查」）：
  - 插件域 `allows_downgrade()` 为真，**装旧版本即回滚**（`install_plugin.rs:465-484` `ensure_version_move` 的注释：插件可由装旧版回滚，core 是 upgrade-only，防止过期目录行降级宿主代码）；
  - `Strategy::KeepOld`：新版本写在旧版本旁边，只切 `current`，失败直接报错、不做事后回滚（`keep_old.rs:1-2`）；`Strategy::Replace` 失败按自身策略回滚；
  - 没有自动回滚、没有「上次可用版本」记录、没有 rollback API。
- 宿主 install job 的失败分类只到 `Cancelled` / `Failed(message)`（`face/install_job.rs`），没有「签名失败 vs 平台不符 vs minSvcd 太低」的结构化码返回给商店。

## 四、商店与宿主安装事务的边界

一次「从商店安装」的时序（两边注释都写明了契约）：

1. 前端（store-ui 页面）`POST /api/v1/installs`，body 是目录行事实：`id`、`name`、`version`、`platform`、`device`、`size`、`strategy`、`allowHooks`、`root`、`domain`。`source` 必须是 `catalog`（`face/api/installs.rs:28`）；`strategy` 只收 `replace|keep-old`（`:46`）；`domain` 只收 `plugin|core`（`:54`）。宿主先做空间/根目录预检，再起 job。
2. job 线程调 store 的 `download`（`plugin.install` 之前只有这一步跨进程）：store 在自己的 `temp_dir/incoming/`（= 宿主给的 temp）写目标文件名，回 `{job,path}`；宿主轮询 `download_status`，`phase` 到 `ready` 才继续，`error` 就失败并 `download_cancel`（`face/install_job.rs:330-430`）。
3. 宿主把 store 给的 `path` **限制在 host temp 内**（`host_temp_path`，`install_job.rs:438`）；拿到后立刻用 `TempFileGuard` 接管，之后任何退出路径（含 panic）都删文件。
4. 宿主用 `plugin.install` 控制方法装这个文件，参数 `{path, strategy, allowHooks, root, domain}` —— **与 CLI `plugin install <file.spk>` 完全同一条路**（`install_job.rs` 模块注释；`src/cli/plugin.rs` 的 `install` 子命令）。签名、`minSvcd`、空间、暂存、提交、回滚全在这一段宿主代码里。
5. `face/install.rs` 另有两条本地入口：`POST /api/v1/plugins`（直传 `.spk` 安装）与 `POST /api/v1/import`（`.spkb` 备份/配置导入），都走同一个 `StagingInstaller`。

边界结论：

- **商店没有安装权，宿主没有目录。** store 只回答「目录里有什么、字节给你放哪了」；宿主决定装不装、装到哪个 root、用哪条策略、要不要 hook opt-in。
- 因此「生成插件」只要能产出宿主可装的 `.spk`，**安装路径今天就是通的**；卡点全在目录侧。
- store-ui 是**插件**，按桥约束不能调插件、只能调 core（`docs/plugin-bridge.md:79`），所以它把页面 RPC 原样代理给 core `store`（`plugins/store-ui/README.md`「为什么是代理」）。core 缺失时页面仍能打开，只是检索/下载报「系统组件 store 未安装或未运行」。

## 五、现有 store / store-ui 能复用与不能复用

可复用（无需协议改动）：

- 目录文档的形状与解析器：`schema: 1` + `packages[]`（`plugin`, `id`, `version`, `platform`, `device`, `size`, `file`, `sha256`, `url`, `kind`, `category`, `author`, `publisher`, `icon`, `detailUrl`…），strict-but-tolerant 解析（缺显示字段只丢字段、不废整张目录）。
- 多源回退 + 本地缓存 + 编译期快照（首启离线可用），以及 `is_older` 的「旧目录不覆盖新目录」判断。
- 平台/设备过滤、按 `id` 合并 variants 的「一个安装位一行」模型、分页与分类计数。
- store-ui 的整个页面与深链/分类/详情/已安装过滤（15 个 `tests/*.mjs`），以及它对 core 的代理模式。
- `.spk` 打包/签名/校验/安装/keep-old/replace/备份导入这几段宿主能力。

不能复用：

- **没有任何「写目录」的入口**：目录是 CI 生成物 + git 提交，不是服务。要收生成插件就得先回答「目录权威是谁」，否则只能走「PR 到 plugins 仓库」这一条。
- **没有审核/准入状态**：现有模型只有「在不在目录里」，没有 pending/approved/rejected/revoked，也没有发布者身份（目录里的 `publisher.vendor_id`/`key_id` 只是展示字段，没有任何授权链）。
- **没有目录签名 / 摘要校验**：`index.json` 可被镜像或中间人改写；host 只验包内清单签名，所以伪造目录行最多做到「装一个签名有效的旧版本 / 别的插件」，但**不能伪造包内容**。若要「目录本身可信」，需要新东西。
- **没有 `minSvcd` 视角**：列表接口不返回宿主兼容性，用户看不到「这个版本要更高 svcd」。ADR-0042 的跟进项仍是空的。
- **没有发布者/租户模型**：store 是单厂商目录（`Publisher` 注释：「Today there is one vendor; the shape is already the one a multi-vendor catalog uses」）。生成插件若要「某个作者发布」，缺身份与授权。
- **没有版本 pin/渠道/yank**：目录只保留最新稳定版，回退只能靠 `history/` 手工找旧包，商店里点不到。

## 六、与「生成插件」链的接口（事实，不含方案）

今天已存在的接点：

1. **产物接口 = `.spk`**：宿主只认这个容器；生成器必须产出 `manifest.json`（第一项）+ `signature.json`（第二项）+ `files[]` 的 tar。清单必填/校验字段见 `manage/model/manifest.rs` 与 `manage/check/verify/manifest.rs`（`id`、`name`、`version`、`desc`、`platform`、`protocol`、`exec`、`schema`、`kind`、`minSvcd`、`category`、`capabilities`、`ui`、`icons`、`tray`、`modes`…）。
2. **签名接口 = `trust.d` 里的 keyId**：宿主安装要求清单签名能对上一把信任公钥；发布链的 keyId 是 `signing`。生成插件要想「装得上」，要么复用同一把发布密钥（等于给它发布权），要么让宿主先信任生成器自己的 key（`svc trust add` / 控制台上传）。这是安全边界上的一个事实选择点，不是实现细节。
3. **安装接口 = `plugin.install`（控制方法）或 `POST /api/v1/plugins`（直传）**：都不依赖商店，路径/root/domain/strategy 由调用方给。所以「本地目录可发现 + 本地安装」今天就能做到，不需要目录服务。
4. **目录接口 = `index.json` 的一行**：生成插件要出现在商店，必须有 `name/version/platform/size/url`（`url` 必须是 http(s) `.spk`），可选 `device/kind/category/author/publisher/icon/detailUrl`。没有字段可以表达「生成」「草稿」「待审」「需更高宿主」。
5. **宿主 install job 接口**：`POST /api/v1/installs` 的 body 是目录行事实，且 `source` 只接受 `catalog`。换言之**宿主只从「目录」这个抽象装东西**；要支持非目录来源，得动这个入口（今天是硬拒）。

缺口（「生成物进入商店」还缺什么）：

- 目录的**权威与写入路径**：谁生成条目、条目从哪个事实源来（仓库文件？发布 API？本地目录文件？）、生成物与人工清单如何共存。
- **审核协议**：状态、审批人、留痕、下架/撤回、以及它落在目录文档里还是目录服务里。
- **目录可信**：`index.json` 的签名/摘要，或把目录改成需要鉴权的服务。
- **兼容性可见**：`minSvcd`（及 `schema`）进目录行与列表接口，让「装不上」在点击前可见，而不是下载完才失败。
- **发布者身份**：生成插件的作者/密钥与目录里的 `publisher` 字段如何对应，及宿主信任根如何扩展到多密钥而不失守。
- **版本策略**：生成物迭代快，是否需要渠道/预发布/回滚指针；现有目录只保留最新稳定版，`history/` 只是镜像产物。
- **失败可见性**：install job 目前只回一段 message，商店/UI 无法按「签名/平台/`minSvcd`/空间」分类提示。

## 未确认（本轮没查完）

- `update_plugin_list.py` 生成的行里是否**故意**不写 `minSvcd`（还是一直没人加）；同样，七牛 `index.json` 的 `sha256` 是给镜像自检用的还是有别的消费者——没找到读取方，但也没找到「明确不读」的文档。
- 生成插件若走「PR 到 plugins 仓库」的路，`CORE_LIST`/`build.json` 的 `kind` 判定与签名 job 是否要求清单里有额外字段（没逐个读 `release.yml` 的 preflight）。
- 宿主 `plugin verify`/`Inspect` 是否会在没有 `trust.d` 的机器上把 `unknown-key` 当作可通过（读了 signature.rs 的分支，但没跑）。
- CLI 二进制名是 `svc` 还是 `svcd`（`src/cli/plugin.rs` 的 `install` 子命令存在，未确认对外拼写与文档一致）。
- 商店「已安装/可升级」判断的精确来源（页面侧比较 `current_version` 还是宿主 API）——看了 store 的 `scope=device` 过滤与 store-ui 测试名，没逐行读页面比较逻辑。

## 来源

- `webxxxxx/plugins:docs/release.md`（发布/签名/镜像/`history/`/公钥指纹）
- `webxxxxx/plugins:.github/scripts/update_plugin_list.py`（`load_sources`/`enrich_rows`/`build_kind`/`core_rows`）
- `webxxxxx/plugins:.github/scripts/sync_qiniu.py`（根目录 `index.json`/`core.json`/`sha256`/`schema: 1`）
- `webxxxxx/plugins:.github/scripts/push_catalog.sh`（目录文件重新生成再 push）
- `webxxxxx/plugins:plugins/store/src/catalog.rs`（`Kind`、`Entry`、`Meta`、`Publisher`、`select`、variants）
- `webxxxxx/plugins:plugins/store/src/main.rs`（`catalog_sources`、`SNAPSHOT`、`start_download`、`download_*`、`initial_state` 的 https 规则）
- `webxxxxx/plugins:plugins/store/build.rs`（编译期快照）
- `webxxxxx/plugins:plugins/store-ui/README.md`、`plugins/store-ui/package/manifest.json`（代理模式、`minSvcd: 0.1.92`）
- `plugin-manager:src/face/install_job.rs`、`src/face/api/installs.rs`、`src/face/install/upload.rs`、`src/face/install.rs`（安装事务、入口与路径约束）
- `plugin-manager:src/manage/ops/install_plugin.rs`、`keep_old.rs`、`replace.rs`（策略、降级、回滚）
- `plugin-manager:src/manage/check/verify/{signature,manifest,tar}.rs`、`src/manage/model/manifest.rs`（签名、`minSvcd`、结构规则）
- `plugin-manager:docs/adr/0042-plugin-declares-a-minimum-host.md`、`docs/adr/0050-core-capabilities-are-host-managed-packages.md`、`docs/plugin-bridge.md`
