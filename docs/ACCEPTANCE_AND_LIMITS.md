# 验收矩阵、覆盖边界与升级说明 / Acceptance Matrix, Coverage Boundaries & Upgrade Guide

---

## 1. 适用边界与明确非目标 / Scope Boundaries & Non-Goals

- **核验范围 / Verification Scope**：基于接入的 10 大公开学术元数据接口（Crossref、OpenAlex、DBLP、arXiv、DataCite、**Europe PMC / PubMed**、**Open Library**、可选 Semantic Scholar、选配 IEEE Xplore Metadata API）及 ACL Anthology 本地只读快照库核验文献存在性、版本演进、自定义必填字段完整性与准确性；另提供**默认关闭、按需可选的第 2 轮 OpenAI 兼容轻量 LLM 边界复核**（仅在规则存疑且已有检索证据时封闭式触发，已通过或无候选条目 0 调用）。**不宣称全学科/全出版商 100% 覆盖**。  
  *BibTrace verifies existence, version lineage, user-selected required-field completeness, and field accuracy across 10 metadata providers (including Europe PMC / PubMed and Open Library) plus its local ACL Anthology index, with an optional off-by-default Round-2 Edge-Case LLM Arbiter. It never claims universal coverage across all disciplines.*
- **非自动直接接入来源限制 / Unintegrated Direct Publisher Portals**：ACM Digital Library、CVF Open Access、ECCV Springer 卷、PMLR、NeurIPS、AAAI、USENIX、NDSS、PVLDB、LIPIcs、SIAM 等未开放免密全文/元数据直连 API 的出版方，首版通过 **Crossref 官方 DOI 登记（`REGISTRY`）+ DBLP 记录（`INDEX`）+ 规范条目链接（`ID_DERIVED / LINK_ONLY`）** 完成核验与人工溯源引导，绝不把“仅获得链接”伪装成“已直读出版商官网（`DIRECT`）”。  
  *Venues without open direct metadata APIs are verified via Crossref DOI registrations (`REGISTRY`) and DBLP (`INDEX`), surfacing explicit `LINK_ONLY` / `ID_DERIVED` provenance links rather than pretending `DIRECT` publisher page reads occurred.*
- **明确不执行项 / Explicit Non-Goals**：不修改用户原 `.bib` 文件；不推断 `.tex` 正文引用频次或观点一致性；不评价论文学术质量；**超时、限流或未收录绝不自动判定为“伪造/假论文”**。  
  *Original `.bib` files are read-only. Timeouts, rate limits, or unindexed workshops are reported as coverage gaps or `UNVERIFIED`, never falsely accused of fabrication.*

---

## 2. A01–A26 自动化回归与交付验收清单 / A01–A26 Acceptance Checklist

区分**离线回归测试**（由 `cargo test --workspace` 在 `crates/bibtrace-core/tests/acceptance_matrix.rs` 中 100% 自动执行验证）与**目标操作系统安装包人工环境验收**（未在目标真机执行的环境项明确标注执行方式，绝不虚报）：

| 编号 / ID | 测试类别 / Category | 验收内容 / Scenario | 自动化测试映射与状态 / Automated Test & Status |
|---|---|---|---|
| **A01** | 离线回归 / Offline | 105 块（5 指令 + 94 论文 + 4 其他 + 2 坏块 + 重复 Key + 安全 `crossref`）计数守恒 | `test_a01_conservation_100_entries...` |
| **A02** | 离线回归 / Offline | CHI 2024 主会论文误写为 Extended Abstracts 容器定位 | `test_a02_a03_a07_a08_a09_a16...` |
| **A03** | 离线回归 / Offline | CVPR 2021 主会论文误写为 Workshop Track 冲突拦截 | `test_a02_a03_a07_a08_a09_a16...` |
| **A04** | 离线回归 / Offline | 第 8.1 节 BERT arXiv 2018 强制追查 NAACL 2019 正式版（2018 不判错，推荐 2019，`PENDING`） | `test_a04_sec8_1_bert_preprint...` |
| **A05** | 离线回归 / Offline | 第 8.2 节 MultiWOZ 2.2 错填 2018 版 DOI，保留双目标链接且不误判标题作者 | `test_a05_sec8_2_multiwoz_wrong_doi...` |
| **A06** | 离线回归 / Offline | 第 8.3 节同级权威源页码冲突（101–110 vs 101–112）留空未决与人工裁决三格式导出 | `test_a06_sec8_3_equal_authority...` |
| **A07** | 离线回归 / Offline | 无 DOI 真实论文不判假，有文章号（`articleno`）不强制补页码 | `test_a02_a03_a07_a08_a09_a16...` |
| **A08** | 离线回归 / Offline | 作者 `and others` 截断、首字母缩写、重音转义、顺序互换、缺人逐项区分 | `test_a02_a03_a07_a08_a09_a16...` |
| **A09** | 离线回归 / Offline | 标题关键数字不同（`ModelX 2` vs `3`）及同题异作者禁止自动归并 | `test_a02_a03_a07_a08_a09_a16...` |
| **A10–A11** | 离线回归 / Offline | 预印本/未录用区分；无匹配、429 限流与全部超时严格区分，零超时判假 | `test_a11_a14_a19_a20_security...` |
| **A12** | 离线回归 / Offline | 单调 `seq` 事件去重、取消与失败重试计数守恒、旧修订快照可查 | `test_a06_sec8_3...` + `engine.rs` |
| **A13 & A22** | 离线回归 / Offline | 同版 3 行（1 组 / 3 条 / 可减 2 条）+ 预印本多版本 + 异文同 Key 独立分账 | `test_a13_a21_a22_a25_a26...` |
| **A14** | 离线回归 / Offline | 标题含 `<script>` XSS、内网 IP SSRF 拦截、`javascript:` 过滤与密钥 URL 脱敏 | `test_a11_a14_a19_a20_security...` |
| **A15** | 离线回归 / Offline | 同一 `revision` 下 Snapshot / PDF / HTML / JSON 四端结论、冲突与证据一致 | `test_a06_sec8_3...` |
| **A16** | 离线回归 / Offline | ACL Findings 误写为 Main 检出；CSCW 展示年与 PACMHCI 出版年语义兼容解释 | `test_a02_a03_a07_a08_a09_a16...` |
| **A17–A18** | 桌面安装验收 / Env | 干净 Windows 10/11 无开发环境安装 `-setup.exe`（含离线 WebView2）与断网离线导出 | 由 GitHub Actions / Windows 测试机执行验证 |
| **A19** | 离线回归 / Offline | 关闭 DBLP 与 Semantic Scholar 后多解查询零调用且零历史缓存复用 | `test_a11_a14_a19_a20_security...` |
| **A20** | 离线回归 / Offline | API Key 加密落盘（磁盘零明文）、保存不自动开启禁用源、删除后立即生效 | `test_a11_a14_a19_a20_security...` |
| **A21** | 离线回归 / Offline | 预印本 `v1`、正式版与晚于正式版的 `v3` 三指针独立展示，人工初始未选 | `test_a13_a21_a22_a25_a26...` |
| **A23–A24** | 离线回归 / Offline | 1 / 100 / 500 条含中文、重音、22 人长作者表与长链接 A4 PDF 导出、部分结果筛选导出与目标占用保护 | `test_a23_a24_stress_500_entries...` |
| **A25** | 离线回归 / Offline | 采纳建议后刷新遇到实质新证据自动重开 `PENDING` 并标 `依据已变化`，保留原修订 | `test_a13_a21_a22_a25_a26...` |
| **A26** | 离线回归 / Offline | 中文目录路径运行、数据库升级前自动一致性备份与迁移失败事务回滚保护 | `test_a13_a21_a22_a25_a26...` |
| **A27–A32 (v2.1)** | 离线回归 / Offline | 语法级 LaTeX 宏 (`{\'\i}`)、欧洲拉丁变音折叠 (`Hołyst`/`Gardeñes`)、全学科 ISO-4 期刊缩写、单起始页码 (`133`↔`133-138`)、合刊期号 (`1`↔`1-2`)、出版社集团名 (`Elsevier BV`/`APS`)、DBLP 不截胡跨学科期刊、`@book` 多版次年份锁定、自定义必填字段与三轮 (`Rule -> LLM -> Human`) 5+1 结果体系 | `test_v21_real_world_fixes_book_editions...` |

---

## 3. 数据目录、升级与备份恢复说明 / Data Storage, Upgrade & Recovery

- **本地数据位置 / Local Data Locations**：
  - **Windows**: `%LOCALAPPDATA%\BibTrace\bibtrace.sqlite3` 及 `%LOCALAPPDATA%\BibTrace\indices\acl_anthology.sqlite3`
  - **macOS**: `~/Library/Application Support/BibTrace/bibtrace.sqlite3` 及 `~/Library/Application Support/BibTrace/indices/acl_anthology.sqlite3`
- **保留数据升级与回滚 / In-Place Upgrade & Rollback**：
  - 安装新版本 `.exe` 或 `.dmg` 不会触碰用户本地数据目录及另存导出的 PDF/HTML 报告。
  - 新版本首次启动检测到待执行 schema 迁移时，会先生成 `bibtrace.pre_v<N>.bak.sqlite3` 一致性备份再开启迁移事务；若发生任何异常将自动回滚。
  - 更换操作系统账号或跨电脑拷贝 `bibtrace.sqlite3` 时，既有历史任务与报告仍可完整查阅导出，受原系统账号保护的 API Key 会安全提示“凭据无法解密，请重新配置”。
