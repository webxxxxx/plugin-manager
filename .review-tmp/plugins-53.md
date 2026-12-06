## 目的

把 `plugins/plugin-store` 拆成两个包（B 方案，维护者 2026-12-06 选定）：

- `store`：**kind=core**，宿主托管的后端，提供 `search` / `detail` / `changelog` / `refresh` / `download` / `download_status` / `download_cancel`，无 UI、无页面；配置（目录源、镜像、token）留在它这里。
- `store-ui`：**kind=plugin**，复用现在的商店页面（`payload/web/` 原样），后端是一个很薄的代理：同名能力经 SDK 的 `svcd.call` 转给 `store.*`；没有自己的网络、缓存和安装逻辑。

控制台不再依赖 `plugin-store`：catalog/settings 走宿主的 `POST /api/v1/call`（plugin-manager 另票），商店页面打开 `store-ui`，安装/自更新指向 `store` core。旧 id `plugin-store` 直接退役，不保留别名（ADR-0037 的约定，项目未上线）。

## 现状 / 决策

```mermaid
flowchart LR
  C["控制台"]:::actor -->|现状 /plugin-ui/plugin-store/.../rpc| P["plugin-store<br/>UI + 后端 + 网络"]:::old
  P --> NET["GitHub/Gitee/Qiniu"]:::ext
  U["商店页面"]:::actor -->|现状| P
  C -.->|目标 POST /api/v1/call| S["store core<br/>后端 + 网络"]:::core
  U -.->|目标 /rpc| SU["store-ui<br/>UI + 代理"]:::plugin
  SU -.->|svcd.call| S
  S --> NET
```

## 要做

### store（core）

- 从 `plugins/plugin-store` 移出后端源码（`src/*.rs` 的 catalog/net/release/download/settings），目录改 `plugins/store`，id 改 `store`。
- manifest：去掉 `ui`，保留 `capabilities`、`config`、`configSchema`、`configCheck`、`icons`；`build.json` 加 `"kind": "core"`。
- 包内不留 `payload/web/`；`build.sh` 不再拷页面。
- 配置模板/键名保持现有语义；`data/cores` 的升级路径沿用 #617/#621。
- 发布：进 `docs/core.json`（以及 `index.json` 的 kind=core 行），发布包 `core/` 目录由 #639/#640 的流程带出。

### store-ui（plugin）

- 新目录 `plugins/store-ui`；`payload/web/` 从现在的商店页原样搬过来（`index.html`、`detail.mjs`、`plugin-ui.mjs`、图标）。
- 后端（Rust，`svcd-plugin`）：实现与 `store` 同名的 7 个能力，参数原样校验（inputSchema 与 `store` 一致），每个都 `Peer::call("store", "<cap>", args)`；结果按原样返回（text / blob / error 都要保持商店页现在看到的形状）。
- `store` core 缺失/未运行/拒绝时，回可读错误（如「系统组件 store 未安装，去设置 → 系统组件安装」），商店页照常显示错误，不白屏。
- manifest：`ui` 指向现有页面；`exec` 指向代理二进制；无 `config`；`minSvcd` 取带 `svcd.call` 桥的版本。
- 发布：进 `docs/index.json`（kind=plugin，ui=true），正常插件安装/升级；不依赖宿主预装（但没 core 时能力报错）。

### 退役与测试

- 删除 `plugins/plugin-store` 的构建/目录行；旧版本包留在历史 release，不做别名。
- 测试：
  - 两个包都能 `plugin-tools check` / 构建；
  - `store` 与 `store-ui` 的 capability 名称/inputSchema 对齐（脚本或 `plugin-tools check` 的断言），防止代理漂移；
  - 代理对 text / blob / 错误的透传；core 缺失时的错误文案；
  - 商店页在预览里仍能搜索/详情/安装/升级。
- 文档：`README.md` 插件表、`docs/release.md` 的 core 清单说明、`SKILL.md` 的代理示例。

## 依赖

- #52（SDK outbound `svcd.call`）先落地；本票的代理后端直接用它。
- plugin-manager 的控制台/宿主切换在另一票；本票合入后两仓库同批发版。

## 验收

- [ ] `store` 与 `store-ui` 两个包构建成功，`core.json`/`index.json` 的生成规则覆盖两者。
- [ ] `store-ui` 的 UI 文件与现在的商店页一致（除取数路径不变，页面不用改）。
- [ ] 代理把 7 个能力全部转发，核心错误类别与文案可读。
- [ ] 旧 `plugin-store` 不再出现在构建/目录里。
- [ ] 两个平台的测试/构建（Windows + WSL）按仓库惯例跑过。
