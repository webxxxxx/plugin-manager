# 公开服务的支付与余额：账本、预授权、结算与抽成

> 设计日期：2026-12-07（Asia/Shanghai）。
>
> 关联：[产品最终形态与架构](2026-12-07-product-architecture.md) §5、
> [从 IR 到应用](2026-12-07-ir-to-app-compiler-runtime.md)。
>
> 本文回答：公开 service 被别人使用能力时，免费/付费怎么控；付费怎么收；平台余额、支付、
> 结算、抽成、退款怎么设计；第 1 阶段要留哪些位。

---

## 0. 摘要与原则

### 0.1 一句话

**钱是账本，不是字段。** 付费 service 的访问 = **执行前授权 + 执行中计量 + 执行后结算**；
余额是账本的物化视图；支付通道只负责「把钱从用户银行卡搬进平台清算账户」。

### 0.2 六条原则

1. **先授权，后执行**：没有余额/权益/免费额度，就不起 run。
2. **预授权 + 捕获**：按最高价冻结，按实际用量捕获，剩余释放；不让余额变负。
3. **复式记账**：每一笔资金流动至少两条分录，和为零；账本 append-only。
4. **幂等**：订单、支付、run、退款都有幂等键；重试不重复扣。
5. **计费边界在对外发布的 service**：内部组合调用不直接向最终用户重复收费。
6. **平台费与发布者收入分开记账**：平台抽成、支付通道费、发布者应结各自一个账户。

---

## 1. 角色与资金流

| 角色 | 说明 |
|---|---|
| **调用者（caller）** | 使用公开 service 的用户/租户；付费方 |
| **发布者（publisher）** | service 的 owner；收入方 |
| **平台（platform）** | 提供运行、支付、余额、结算、抽成 |
| **支付通道** | 银行卡/支付宝/微信/Stripe 等；只做收单与提现 |
| **清算账户** | 平台在支付通道的账户；与用户余额、发布者应付分开 |

资金流：

```
用户充值：银行卡 → 支付通道 → 平台清算账户 → 用户可用余额
付费 run：用户可用余额 → 冻结 → 捕获 → 发布者应付 + 平台收入
退款：发布者应付/平台收入 → 用户可用余额（按政策）
提现：发布者应付 → 支付通道 → 发布者银行账户
```

---

## 2. 访问模型：公开不等于免费

### 2.1 可见性

| 可见性 | 目录可见 | 有链接可访问 | 谁能运行 |
|---|---|---|---|
| `private` | 否 | 否 | owner / 成员 |
| `unlisted` | 否 | 是 | 有链接且有权限的人 |
| `public` | 是 | 是 | 所有人（按访问策略） |

### 2.2 访问策略

| 策略 | 说明 | 认证 |
|---|---|---|
| `free` | 免费；可有每日/每分钟配额 | 匿名或登录 |
| `paid_per_run` | 每次 run 固定价 | 登录 + 余额/权益 |
| `paid_per_unit` | 按用量计价（token/调用/字节/秒） | 登录 + 余额/预授权 |
| `subscription` | 周期订阅，期内不限/限额 | 登录 + 订阅权益 |
| `one_time` | 一次性购买永久访问 | 登录 + 购买记录 |

第一批只做 `free` / `paid_per_run`；`per_unit` / 订阅 / 一次性购买后置。

### 2.3 公开能力

公开 service 不只暴露页面，也暴露 `exports.capabilities`：

- 页面：`/s/{slug}`，浏览器会话；
- API/MCP：`POST /s/{slug}/runs` + token/API key；
- 两条入口共用同一套 **可见性 + 权益 + 余额 + 配额** 检查。

**公开 ≠ 免费**：公开只决定「能不能被发现」，付费策略决定「能不能运行」。

---

## 3. 定价模型

### 3.1 Service 价格对象

```json
{
  "service": "nightly-report",
  "currency": "CNY",
  "model": "per_run",
  "amount_minor": 500,
  "free_quota": {"runs_per_day": 3},
  "platform_fee_bps": 1500,
  "refund_policy": "on_failure_before_effect"
}
```

- 金额用最小货币单位（分），避免浮点。
- `platform_fee_bps` 是平台抽成基点（1500 = 15%）。
- `free_quota` 是免费额度；超过才收费。
- `refund_policy` 见 §9。

### 3.2 计价单位

- `per_run`：一次 run 一个价。
- `per_unit`：由 service 声明 `unit`（如 `token`、`call`、`mb`、`second`），运行期计量。
- `subscription`：周期 + 限额。
- 先做 `per_run`；`per_unit` 需要用量事件与预授权上限。

### 3.3 报价

`POST /s/{slug}/quote` 返回：

```json
{"currency": "CNY", "amount_minor": 500, "hold_minor": 500,
 "free_quota_left": 2, "entitled": false, "balance_minor": 1200}
```

- `hold_minor` 是预授权金额；`per_unit` 时是上限。
- 报价不是扣费；只是让 UI 展示与让调用方决定。

---

## 4. 余额与账本

### 4.1 账户

| 账户 | 含义 |
|---|---|
| `user:<id>:available` | 用户可用余额 |
| `user:<id>:held` | 为进行中的 run 冻结 |
| `publisher:<id>:payable` | 发布者应结 |
| `platform:revenue` | 平台抽成收入 |
| `platform:fees` | 支付通道费/税费等 |
| `payment:clearing` | 支付通道清算中 |
| `refund:liability` | 退款负债 |

账户按 `tenant + currency` 隔离；v1 单币种。

### 4.2 复式记账

```json
{
  "transaction_id": "tx-...",
  "kind": "run.capture",
  "idempotency_key": "run:r-123",
  "entries": [
    {"account": "user:u1:held", "debit_minor": 500},
    {"account": "publisher:p1:payable", "credit_minor": 425},
    {"account": "platform:revenue", "credit_minor": 75}
  ]
}
```

- 每条分录 debit/credit 二选一；交易内 debit 和 = credit 和。
- 账本 append-only；冲正用反向交易，不删不改。
- 余额 = 账户分录的物化视图；可重算校验。
- 所有金额整数；币种随账户。

### 4.3 余额视图

```json
{"currency":"CNY","available_minor":1200,"held_minor":500,
 "pending_minor":0,"payable_minor":0}
```

- `available` 可用于新 run；`held` 冻结；`pending` 清算中；`payable` 发布者应结。
- **不允许 available 为负**；需要信用额度时单独开 `credit` 账户与风控，不混进余额。

---

## 5. 充值

```
用户点充值 → 平台创建 payment_intent → 支付通道托管页/元素
→ 用户支付 → 通道 webhook → 平台验签 → 清算账户入账
→ 用户 available 增加 → 交易记录/发票
```

- 平台**不存卡号**；用通道 tokenization，PCI 范围最小化。
- webhook 验签 + 幂等键（`payment_intent_id`）；重复回调不重复入账。
- 对账任务：通道账单 vs 平台账本；差异进 `payment:clearing` 人工处理。
- 充值手续费：平台承担/用户承担是产品策略，先记 `platform:fees`。

---

## 6. 付费 run 的生命周期

```
quote → order → hold → run → meter → capture → settle → release/refund
```

| 步骤 | 做什么 | 失败/超时 |
|---|---|---|
| **quote** | 查价格、权益、余额、配额 | 返回不可运行原因 |
| **order** | 创建订单，记录 service/version/caller/publisher/price | 幂等键防重复下单 |
| **hold** | 从 available 冻结 `hold_minor` | 余额不足 → 拒绝起 run |
| **run** | 起 run，携带 `billing_context` | 起 run 失败 → 释放 hold |
| **meter** | 记录 run/node/capability 用量 | 计量失败不影响 run，但结算延后 |
| **capture** | 按实际金额从 held 扣到 publisher/platform | 超过 hold → 用上限/停止策略 |
| **settle** | 写账本、生成应收/发票 | 失败 → 重试，幂等 |
| **release/refund** | 剩余 hold 释放；失败按政策退款 | 重复退款用幂等键拒绝 |

### 6.1 固定价

- hold = price；run 成功 → capture 全额；失败 → 按退款政策释放/退款。
- 免费额度：先扣额度，不产生 hold；额度用完再走付费。

### 6.2 按用量

- hold = 预估上限（service 必须给 `max_hold_minor`）。
- 运行中用量超过上限：停止/暂停/要求追加预授权；不允许静默透支。
- 结算 = min(actual, hold)；剩余释放。

### 6.3 幂等

- `order_id`、`run_id`、`payment_intent_id`、`refund_id` 都是幂等键。
- 同一 run 的 capture 只允许一次；重复请求返回已有结果。
- 账本交易按 `idempotency_key` 唯一索引。

---

## 7. 结算、抽成、提现

- **平台费** = 捕获金额 × `platform_fee_bps / 10000`；四舍五入规则写死。
- **发布者应结** = 捕获金额 − 平台费 − 支付通道费（若由发布者承担）。
- **结算周期**：T+7 或月结；期间保留退款准备金。
- **提现**：发布者发起 → KYC/税务校验 → 支付通道打款 → 账本 `publisher payable → payment:clearing`。
- **发票/收据**：用户侧收据、发布者侧结算单；税务按地区后置。
- **拒付/争议**：通道扣回 → 从发布者应付/准备金扣；平台保留风控策略。

---

## 8. 内部组合调用与计费边界

第 4 阶段的组合 service 会调用子 service；计费边界必须写死，否则会重复收费：

| 场景 | 计费 |
|---|---|
| 父 service 对调用者收费 | 只在**父 service 的 run** 收一次 |
| 子 service 免费/发布者自有 | 内部调用不计费 |
| 子 service 付费 | 发布者需有权益/余额；平台向**发布者**计量收费，不向最终用户重复收 |
| 子 service 付费且父免费 | 发布者承担成本；父 service 不应免费开放除非发布者接受 |
| 透传定价 | 后置能力；v1 不做，避免双重收费与复杂对账 |

v1 建议：**组合 service 只能绑定免费或发布者自有的子 service**；付费子 service 的组合留到
有明确分账规则后再开。

---

## 9. 失败、退款、争议

- `refund_policy`：
  - `no_refund`：run 开始即收费；
  - `on_failure`：run 失败退全款；
  - `on_failure_before_effect`：在第一个写副作用前失败才退；
  - `partial`：按已完成节点比例退（后置）。
- 退款是反向账本交易，不删原交易；同一 run 只能退一次（幂等）。
- 用户取消：按政策；平台取消/故障：平台承担。
- 拒付：通道回调 → 冲正发布者应付；不足则记平台损失/风控。

---

## 10. 数据模型

| 表 | 关键字段 |
|---|---|
| `accounts` | id, tenant_id, kind, currency |
| `ledger_transactions` | id, kind, idempotency_key, created_at |
| `ledger_entries` | tx_id, account_id, debit_minor, credit_minor |
| `payment_intents` | id, user_id, amount, provider, status |
| `orders` | id, service_id, version, caller_id, publisher_id, amount, currency, status |
| `holds` | id, order_id, amount, status |
| `usage_records` | id, run_id, service_id, node_id, unit, quantity, at |
| `prices` | service_id, model, amount, currency, fee_bps, free_quota |
| `entitlements` | user_id, service_id, kind, expires_at |
| `payouts` | id, publisher_id, amount, status, provider_ref |
| `invoices` | id, user_id, order_id, amount, tax, status |

---

## 11. API 面（最小）

```
GET  /services/{id}/price
POST /services/{id}/quote
POST /services/{id}/runs          # 带 order/hold/entitlement 检查
GET  /wallet
POST /wallet/topup                # 创建 payment_intent
GET  /wallet/transactions
GET  /publisher/payable
POST /publisher/payouts
POST /payments/webhook            # 通道回调，验签 + 幂等
POST /orders/{id}/refund          # 按 policy，管理员/系统
```

所有写接口要求幂等键；所有响应金额用 minor unit + currency。

---

## 12. 安全与合规

- PCI：不存卡号；托管字段/tokenization。
- webhook 验签、重放保护、时间戳。
- 账本审计：append-only、不可改、可重算。
- KYC/AML/税务：提现前校验；按地区后置。
- 风控：新用户限额、异常充值/退款、拒付、免费额度滥用。
- 公开 service：速率限制、匿名配额、内容审核、滥用封禁。
- 权限：发布者不能看到调用者的支付信息；平台运营可审计但不能改账。

---

## 13. 第一阶段（#1）要留的位

现在不做支付，但下面这些字段/事件现在就要有，否则 P5 要改数据模型：

| 项 | 现在 |
|---|---|
| `usage_records` | 记录 run/node/capability 用量（unit/quantity/time） |
| `service.visibility` | private/unlisted/public 字段，默认 private |
| `service.price` | `{model:"free", currency, amount_minor}` 占位 |
| `run.billing_context` | 可空；记录 order/hold/caller/publisher |
| `tenant_id`/`owner_id` | 所有资源与 run 都带 |
| `entitlements` | 表可空；免费/公开先走 |
| 账本 schema | 设计好 `accounts/transactions/entries`，不实现支付 |
| `refund_policy` | service 字段，默认 `on_failure` |
| API 路径 | 预留 `/quote`、`/wallet`、`/payouts`，不实现 |

**P1 不要做**：充值、支付通道、余额、抽成、发票、提现、订阅。  
**P1 必须避免**：把价格写进 IR、把 run 做成同步、把用量事件丢掉。

---

## 14. 风险与开放问题

- 双重收费：组合 service 内部调用与父级收费的边界要写死（§8）。
- 并发扣款：hold 必须原子；账本唯一索引；余额不为负。
- 退款/拒付：政策与准备金；发布者应付可能为负。
- 按用量计费：上限、追加预授权、超限停止。
- 货币/税务/合规：v1 单币种，跨境后置。
- 匿名公开服务：滥用与配额；是否强制登录。
- 支付通道选择：Stripe/支付宝/微信的可用地区与费率。
- 发布者结算：KYC、发票、个税/企业税。
- 价格变更：已发布版本的价格是否可变？建议新版本新价格，在飞 run 用旧价。

---

## 15. 结论

- **公开 = 可发现，不等于免费**；付费 = 访问策略 + 权益 + 余额/预授权。
- **钱走账本**：available/held/payable/revenue 分开，复式记账、幂等、append-only。
- **付费 run = quote → hold → run → meter → capture → settle**；失败按 policy 退款。
- **平台费与发布者应付分开**；提现走支付通道，平台不做银行。
- **P1 只留位**：usage、visibility、price 占位、billing_context、tenant/owner、账本 schema；
  不实现支付/余额/抽成。
- **组合计费边界**：只在对外发布的 service run 收一次；付费子 service 的组合 v1 不开。
