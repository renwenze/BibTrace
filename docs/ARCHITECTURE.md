# BibTrace 架构与数据契约说明 / Architecture & Data Contracts

本文档以中英双语详细说明 **BibTrace（引溯）** 的七阶段核验流水线、19 张 SQLite 核心表结构、裁决瀑布优先级与跨平台安全设计。  
This document specifies BibTrace's 7-stage deterministic pipeline, 19-table SQLite WAL schema, 9-level primary status waterfall, and cross-platform security model in both Chinese and English.

---

## 1. 七阶段确定性流水线 / Seven-Stage Deterministic Pipeline

```mermaid
flowchart LR
  A["1. Ingest<br/>两阶段容错解析"] --> B["2. Normalize<br/>规范化与本地查重"]
  B --> C["3. Retrieve<br/>R1-R4 多源受限检索"]
  C --> D["4. Resolve<br/>双轨实体与五维版本"]
  D --> E["5. Verify<br/>所引版本逐字段比对"]
  E --> F["6. Decide<br/>纯函数裁决与修订"]
  F --> G["7. Report<br/>冻结快照 PDF/HTML/JSON"]
```

| 阶段 / Stage | 模块 / Module | 输入与输出契约 / Contract & Invariants |
|---|---|---|
| **1. 解析 / Ingest** | `ingest.rs` | 扫描顶层块并保留原始字节 SHA-256 与 1-based 行号；`@string/@preamble/@comment` 独立统计；展开宏拼接与安全 `crossref`（过滤父卷 DOI）；损坏块记为 `PARSE_ERROR`，绝不丢行。 / Two-pass scanner preserving byte SHA-256, line spans, directives, macros, safe `crossref` (filtering volume DOIs), and corrupt blocks without dropping lines. |
| **2. 标准化 / Normalize** | `normalize.rs` | 原文与规范值并存；还原 LaTeX 重音与保护括号，保留数字/小数/版本号；结构化解析有序作者；提取 DOI/arXiv(`vN`)/ACL/DBLP/OpenReview ID；立即执行离线分桶查重。 / Parallel raw & normalized values; preserves numeric version tokens; structured author sequence parsing; ID extraction; immediate offline bucketed deduplication. |
| **3. 检索 / Retrieve** | `retrieve.rs` + `providers/` | 严格读取冻结的 `run_sources`（未勾选源零网络请求、零缓存读取）；执行 R1 标识符直查、R2 独立题名检索、R3 至多两轮扩展召回（含按需 Semantic Scholar 补查）、R4 强制正式版追查。 / Enforces frozen `run_sources` (zero calls/cache reads on disabled sources); executes R1 ID lookup, R2 independent title search, R3 2-round expansion, and mandatory R4 preprint-to-formal version chase. |
| **4. 匹配 / Resolve** | `resolve.rs` | 同版本跨源合并（追踪同级权威源字段冲突）；分别保留 ID 路径与题名路径最优候选（识别错引他人 DOI）；数字不匹配或分差 `< 0.05` 拦截自动归并；构建 `cited / latest / formal / preferred / human_choice` 五维版本图谱。 / Merges identical versions while detecting intra-version source disputes; retains dual-track candidates; enforces `< 0.05` score-gap & title-number guards; builds 5-pointer version graph. |
| **5. 校验 / Verify** | `verify.rs` | 核心字段缺失与可选补充分离（页码与文章号可互替）；**仅与所引版本核验准确性**，推荐版差异另列；作者逐人标记截断（`PARTIAL`）、缩写（`EQUIVALENT`）、乱序或缺失（`INCORRECT`）；校验主会 vs Findings/Workshop/EA Track 及 CSCW/PACMHCI 日期语义。 / Separates missing vs incorrect fields against the **cited version**; substitutable pages/article-number; per-person author diffs; fine-grained venue track & date-type semantics. |
| **6. 裁决 / Decide** | `decide.rs` | 纯函数只读快照（零网络请求）；执行 9 级互斥 `primary_status` 瀑布与可叠加问题标签；通过 `expected_revision` 乐观锁记录人工决策，实质证据变化时自动重开复核并标 `依据已变化`。 / Pure-function rule evaluation; 9-level `primary_status` waterfall + stackable tags; optimistic-locked human decisions creating immutable new revisions. |
| **7. 报告 / Report** | `report.rs` | 从 SQLite `report_revisions` 冻结快照离线生成矢量可搜索 A4 PDF（Windows 原生隔离 WebView2 `PrintToPdf` + 跨平台 Unicode Type0 矢量引擎）、零 CDN 独立 HTML 与 JSON，临时文件校验后原子替换。 / Offline export from frozen `(run_id, revision)` snapshots into A4 searchable PDF, zero-CDN standalone HTML, and JSON via atomic temp-file swap. |

---

## 2. SQLite 19 表持久化模型 / 19-Table SQLite WAL Schema

数据库启用 `PRAGMA foreign_keys = ON`、`PRAGMA journal_mode = WAL` 与串行写事务队列，升级前通过 `rusqlite::backup::Backup` 生成一致性备份并在迁移异常时自动回滚：

1. `schema_migrations` — 迁移版本、校验和与应用时间 / Migration version & SHA-256 checksum
2. `provider_settings` — 来源能力清单、默认开关、Polite 邮箱与连接测试状态 / Provider capabilities & user preferences
3. `protected_credentials` — 系统当前用户加密密文（Windows DPAPI / macOS 用户密封）与脱敏尾号指纹 / OS-encrypted credential blobs & masked fingerprints
4. `runs` — 任务元数据、原始字节摘要与输入/进度守恒计数器 / Run metadata & conservation counters
5. `run_sources` — 点击“开始核验”时冻结的请求源、生效源、跳过原因与索引版本 / Frozen per-run provider configuration
6. `entries` — 以 `UNIQUE(run_id, ordinal)` 唯一标识的输入文献行与五维版本指针 / Source-ordered bibliography entries
7. `provider_attempts` — 脱敏查询日志、耗时、HTTP 状态与缓存命中标记 / Sanitized provider attempt logs
8. `evidence` — 带 `source_role`、`link_state`、上游溯源 `origin_upstream` 与快照哈希的证据记录 / Verification evidence & provenance links
9. `works` — 归并后的作品实体 / Canonical scholarly works
10. `versions` — 候选与已确认出版版本（预印本 `vN`、会议主会、Workshop、期刊等） / Distinct publication versions
11. `version_links` — 版本间演进与正式发表关联依据 / Inter-version lineage links
12. `comparisons` — 逐字段六列对照结果与作者逐人差异明细 / Per-field comparisons & per-author diffs
13. `conflicts` — 机器自动裁决（`AUTO_RESOLVED`）、未决（`OPEN`）与人工解决（`HUMAN_RESOLVED`）冲突记录 / Adjudicated & open conflicts
14. `decisions` — 可撤销的人工复核审计轨迹 / Auditable, undoable human review trail
15. `duplicate_groups` — 重复 BibKey、本地疑似重复、同版本重复（`n-1` 可减）、同作品多版本与近似条目分组 / Five-category duplicate groups
16. `duplicate_members` — 重复组成员与建议保留角色 / Duplicate group membership
17. `events` — 以 `UNIQUE(run_id, seq)` 单调递增的持久化事件流（支持断线重连补放） / Monotonic `(run_id, seq)` event stream
18. `cache` — 分级 TTL 响应缓存（成功 7 天 / 未命中 6 小时 / 版本追查 24 小时，失败绝不入未命中缓存） / Tiered-TTL provider response cache
19. `report_revisions` — 以 `UNIQUE(run_id, revision)` 锁定的不可变报告快照 / Immutable frozen report snapshots

---

## 3. 九级互斥主状态裁决瀑布 / Nine-Level Primary Status Waterfall

每条文献完成后按以下严格优先级命中唯一主状态（低优先级问题仍通过可叠加 `tags[]` 完整保留）：  
Each completed entry receives exactly one mutually exclusive `primary_status` (first match wins), while all secondary issues remain visible via stackable `tags[]`:

1. `PARSE_ERROR` — BibTeX 语法损坏或无法解析 / Malformed BibTeX syntax
2. `CANCELLED` / `UNSUPPORTED` — 用户取消或超出自动核验边界的纯网页资源 / Cancelled or unsupported raw webpage
3. `CHECK_FAILED` — 所有必要检索均因超时/限流/网络异常失败 / All required lookups failed technically
4. `REVIEW` — 存在未决冲突（`OPEN`）、身份歧义（`AMBIGUOUS`）或待确认关联 / Unresolved conflict or identity ambiguity
5. `ERROR` — 至少一个字段确认与所引版本证据不符 / At least one field contradicts cited version evidence
6. `UNVERIFIED` — 仅索引支持（`INDEX_ONLY`）、有效检索未检出（`NOT_FOUND`）、信息不足或仅本地未查 / Index-only, not found, insufficient input, or unchecked
7. `INCOMPLETE` — 缺少核心字段、作者列表截断（`PARTIAL`）或必要核验覆盖受限 / Missing core fields, truncated authors, or partial coverage
8. `UPDATE_AVAILABLE` — 所引版本无误，但已确认存在正式发表版或更新修订版 / Cited version valid, formal/newer edition available
9. `PASS` — 权威证据确认存在且核心字段准确完整（允许存在可选补充建议） / Confirmed & accurate (optional field suggestions allowed)
