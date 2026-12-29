<p align="center">
  <img src="assets/brand/logo-app-icon.svg" width="92" height="92" alt="BibTrace Logo" />
</p>

<h1 align="center">BibTrace · 引溯</h1>

<p align="center">
  <strong>LaTeX <code>.bib</code> 参考文献真实性核验、版本溯源与报告导出工具</strong><br/>
  <strong>Evidence-Backed LaTeX <code>.bib</code> Reference Verification &amp; Edition Provenance Tool</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.6.4-111318?style=flat-square" alt="Version 0.6.4" />
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20CLI-E11D48?style=flat-square" alt="Platform" />
  <img src="https://img.shields.io/badge/stack-Tauri%202%20%2B%20Rust%20%2B%20React%20%2B%20SQLite-0047AB?style=flat-square" alt="Stack" />
  <img src="https://img.shields.io/badge/license-MIT-047857?style=flat-square" alt="MIT License" />
</p>

<p align="center">
  <a href="#简体中文">简体中文</a> ·
  <a href="#english">English</a> ·
  <a href="docs/BibTrace_User_Manual_zh.pdf">PDF 使用说明书</a> ·
  <a href="docs/ARCHITECTURE.md">架构与数据契约 / Architecture</a> ·
  <a href="docs/ACCEPTANCE_AND_LIMITS.md">验收矩阵与边界 / Acceptance &amp; Limits</a> ·
  <a href="CONTRIBUTING.md">参与贡献 / Contributing</a>
</p>

---

## 简体中文

**BibTrace（引溯）** 是一款面向 LaTeX 写作者的桌面端与命令行参考文献核验工具（基于 **Tauri 2 + Rust + React + TypeScript + SQLite** 构建，提供 **macOS `.dmg`**、**Windows x64 `.exe`** 与 **CLI**，界面及导出报告完整支持 **中 / EN 双语同步切换**）。

工具以**只读方式**解析你的 `.bib` 文件（绝不直接修改或覆写原文件），通过 **10 个学术元数据来源 + 可选第 2 轮大模型复核与联网检索 + 第 3 轮交互式人工勘误工作台** 的分级流程，逐条核对文献是否真实存在、所填字段是否准确、预印本是否已有正式发表版本、文件内是否存在重复引用，并一键导出**净化后的新 `.bib` 文件**与**附带人工勘误记录、`.tex` 引用键同步清单及可点击官方链接的汇总报告**。

### 界面与操作流程导览

#### 1. 配置数据源与第 2 轮大模型（开箱即用，密钥纯本机加密）
内置 `Crossref`、`OpenAlex`、`Europe PMC / PubMed`、`Open Library`、`DBLP`、`arXiv`、`DataCite`、`ACL 本地离线库` **8 个免密钥默认可用源**（另支持按需配置 `Semantic Scholar` 与 `IEEE Xplore`）。可选接入任意 OpenAI 兼容接口（如 DeepSeek `deepseek-chat`、阿里云百炼、智谱或本地免密 Ollama）启用第 2 轮疑难复核与原生联网搜索。所有 API Key 仅在运行设备的当前操作系统账户下加密存储（Windows DPAPI / macOS 账户密封与钥匙串）。

![配置数据源与第2轮大模型](assets/screenshots/01-settings-sources-llm.png)

#### 2. 新建核验：自定义必填字段策略与多路高并发
开始核验前可自由勾选**要求完整的必填字段**（默认 `title`、`author`、`year`、`venue`）：**未勾选项（如未勾选 `doi` 或 `pages`）在原文件中缺失不计为错误；但凡已填写的字段仍严格核验准确性。** 拖入 `.bib` 后立即离线展示条目守恒统计，支持选择 `4 路 / 10 路（推荐高速） / 16 路` 并发启动。

![新建核验与必填字段设置](assets/screenshots/02-new-run-setup.png)

#### 3. 核验工作台：高并发实时推进与三轮分级结论
后台采用无阻塞滑动窗口并发调度：第 1 轮规则直接确认的常规文献即刻落库上屏（**0 次大模型调用**）；多版次图书、跨语种引文、非常规缩写及常规库 0 命中条目自动流转至第 2 轮大模型复核与联网检索，按 6 类清晰结论分类汇总。

![核验工作台总览](assets/screenshots/03-workspace-overview.png)

#### 4. 阶段三交互式人工勘误工作台：逐字段勾选、重复合并、原文直编与定位证据
点击任意待处理条目进入阶段三勘误抽屉（带行内字符级差异高亮）：
- **关键字段错误/缺失**：仅列出来自官方出版源的实证字段，支持逐项勾选写入新 `.bib` 或保留原条目；
- **可升级正式版**：一键将 arXiv 等预印本升级为同行评审正式版（保留原 `BibKey`），并自动排除 Zenodo / Figshare / OSF / 机构自存档库伪装正式版；
- **重复引用合并**：并排对比同文件内的重复条目，自由点选保留项并自动剔除冗余项（报告自动区分同名 `BibKey` 与需在 `.tex` 同步替换 `\cite` 的异名 `BibKey`）；
- **暂未检出出处 / 语法损坏块**：展示完整原始 BibTeX，由人工决定保留或确认从导出 `.bib` 中删去；
- **直接编辑替换 LaTeX 原文**：任意条目均支持手动编辑 BibTeX 原文并填写勘误备注，点击 `定位证据 ↓` 可平滑滚动高亮底部官方数据库记录。

![详情抽屉与定位证据](assets/screenshots/04-drawer-locate-evidence.png)

#### 5. 一键切换中 / 英（`EN`）界面
右上角可随时切换 `中 / EN` 界面语言，所有状态分类、筛选标签与操作项实时同步切换。

![英文界面工作台](assets/screenshots/05-english-mode-workspace.png)

#### 6. 双文档导出：净化后的 `.bib` + 含 `.tex` 引用同步清单的三段式 PDF 报告
完成阶段三人工勘误后，支持一键导出**修改后的新 `.bib` 文件**与**语言自动同步的统计报告**（`PDF` / `HTML` / `JSON`，处于 `EN` 时导出 **100% 纯英文** PDF）。PDF 采用紧凑的三段式排版：**`01 核验汇总总览（含阶段三勘误统计 + LaTeX .tex 正文 \cite 引用键同步修改清单）` → `02 需关注与异常文献（记录每条人工勘误选择与官方链接）` → `03 核验通过文献清册（标题 + 最优可点击权威链接）`**。

![中英文三段式PDF导出对比](assets/screenshots/06-bilingual-pdf-reports.png)

---

### 核验逻辑与工作机制

1. **基本处理原则**
   - **源文件只读，条目完整保留**：以 `(run_id, ordinal)` 唯一索引每一条输入记录，绝不因重复 `BibKey` 或语法错误吞掉条目；损坏条目保留起止行号与错误定位。
   - **仅访问已启用数据源**：取消勾选的数据源在当次任务中不发起任何网络请求，也不读取本地历史缓存。
   - **外部记录缺失时不作错误推断**：当已核验数据库本身未提供页码或期号等字段时，标记为「来源未知」，不判定为用户填写错误。
2. **格式解析与字段标准化**
   - 还原 LaTeX 转义字符（`{\"a} → ä`、`{\l} → ł`、`\& → &`），展开 `@string` 宏定义与受限 `crossref` 继承，兼容 `biblatex` 标准字段别名（`journaltitle → journal`、`date → year`、`issue → number`）。
   - 兼容姓名语序、无点大写连写首字母（`JA ↔ J. A.`）及跨语种常见姓名转写（如 `Liapounoff ↔ Lyapunov`）；兼容 ISO-4 期刊标准缩写（`Ann. Phys. ↔ Annalen der Physik`）、DOI 尾缀电子文章号（如 `e1002442`）及出版商导出的 PDF 辅助 `eprint` 链接。
3. **多数据源四步检索流程**
   - **R1 标识符精确查询**：提取 DOI、arXiv、ACL、ISBN 直查官方注册库。
   - **R2 标题独立核对**：即使已命中 DOI 仍独立按题名检索，双轨分离捕获“标题与所填 DOI 张冠李戴”的错配。
   - **R3 组合条件与书目坐标反查**：纯标题未命中时改用「主标题 + 第一作者」检索；对外文原著以英文译名引用的条目，通过「作者 + 年份 + 卷号 + 页码」反查 Crossref 原始记录。
   - **R4 预印本正式版追查与同源归并**：对 arXiv、bioRxiv 等预印本继续检索会议与期刊库，确认是否已正式发表；同时统一识别各大预印本库专属 DOI（如 `10.48550/arxiv.*`、`10.1101/<数字>`、`10.21203/rs.*`、`10.26434/chemrxiv*`、`10.2139/ssrn.*` 等），自动将 `10.48550/arxiv.<id>` 与 `arxiv:<id>` 合并为同一预印本记录。
4. **图书多版次（`@book`）与书中章节（`@incollection` / `@inbook`）核对**
   - 汇总 Open Library 与 Crossref 中同一著作的历次出版年份与出版社集合，所填年份和出版社匹配任一已登记真实版次即判定通过，并自动过滤按需印刷平台（如 `CreateSpace`、`Creative Media Partners`）产生的近代重印年份干扰。
   - 书中章节优先按「章标题 + 母书书名」联合检索章节级记录核对页码；无独立章节 DOI 时回退核验母书记录，严格区分 `booktitle` 与 `publisher`。
5. **三轮分级核验与防幻觉约束**
   - **第 1 轮（本地规则，100% 条目）**：完成多库检索、版本锁定与逐字段核对，直接通过项不调用大模型。
   - **第 2 轮（大模型终审与联网检索，覆盖第 1 轮未通过条目）**：① 有候选时传入原始 BibTeX 与前 6 条真实检索候选做跨语种/缩写消歧（自动拦截书评/勘误/导言副标题劫持主文献）；② 常规库 0 命中时启用原生联网搜索（如 DeepSeek `deepseek_web_search`）并联合 `school` / `institution` 改写检索词，覆盖高校硕博学位论文库（DiVA、LUP、Qucosa、ETH、RWTH 等）与早期文献，**强制要求通过权威学术域名校验与页面内容验证才予以采信**，绝不编造元数据。
   - **第 3 轮（交互式人工勘误与双文档导出）**：按具体问题类别（字段修正、正式版升级、重复合并、候选消歧、去留裁决、手动编辑 BibTeX 原文）生成完整审计日志，导出净化 `.bib` 及含 `.tex` `\cite` 同步清单的修订报告 `rN`。

### 7 类评估结论说明

| 结论标签 | 判定含义 | 阶段三支持操作 |
| :--- | :--- | :--- |
| **`通过 (PASS)`** | 文献真实存在，所引即目标正式版（或尚无正式版的有效预印本），已填字段准确且所选必填项完整 | 无需修改；导出 PDF 第 `03` 节保留标题与可点击链接 |
| **`关键字段错误/缺失 (FIELD_ISSUE)`** | 文献已定位，但存在已填字段与证据不符（年份/作者/容器/页码/错配 DOI）或所选必填项缺失 | 逐字段勾选接受官方核实修改、保留原条目或手动编辑 BibTeX |
| **`可升级正式版 (FORMAL_UPGRADE)`** | 所引预印本字段无误，但已检出经同行评审的期刊/会议正式发表版（排除 Zenodo 等开放仓储） | 一键升级为正式发表版（保留原 `BibKey`）或保留预印本引用 |
| **`重复引用 (DUPLICATE)`** | 同文件内多个条目指向同一文献（自动豁免同作者跨年代发表于不同期刊的同名独立论文） | 并排对比点选保留项并剔除冗余项，报告自动生成 `.tex` `\cite` 替换清单 |
| **`待人工消歧 (AMBIGUOUS)`** | 多个候选高度相近且无法唯一自动锁定 | 查看各候选具体出版证据并点选采信版本 |
| **`暂未检出出处 (NOT_FOUND)`** | 当前开放学术库与第 2 轮联网搜索暂未检出记录（常见于早期纸质文献、未上网技术报告或拼写错误） | 核对原文后选择保留原条目或从导出 `.bib` 中删去 |
| **`解析或网络异常 (SYSTEM_ERROR)`** | `.bib` 条目语法损坏（如缺失 `@` 头残片），或因断网/接口超时未能完成查询 | 一键确认删去语法损坏残片，或修复语法/恢复网络后重试 |

### 快速开始（源码构建与 CLI 调用）

#### 环境要求（仅本地编译开发需要，二进制安装包零外部依赖）
- Rust `>= 1.80`（含 Cargo）
- Node.js `>= 20`（含 npm）

```bash
# 1. 安装前端依赖
npm ci

# 2. 启动桌面端开发模式
# (macOS 如安装了预览版 CommandLineTools SDK，可指定 SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk)
npm run tauri:dev

# 3. 直接通过命令行（CLI）核验并导出中/英文 PDF、HTML、JSON 报告
cargo run -p bibtrace-cli -- check examples/sample_references.bib \
  --llm-assist \
  --required-fields title,author,year,venue \
  --lang zh-CN \
  --pdf report_zh.pdf

cargo run -p bibtrace-cli -- check examples/sample_references.bib \
  --local-only \
  --lang en-US \
  --pdf report_en.pdf \
  --json snapshot.json

# 4. 同步本地 ACL Anthology 离线索引
cargo run -p bibtrace-cli -- index-sync

# 5. 运行前端类型构建与全套 Rust 离线回归测试
npm run build
cargo test --workspace

# 6. 构建生产安装包
npm run tauri -- build --bundles dmg    # macOS (.dmg)
npm run tauri -- build --bundles nsis   # Windows x64 (-setup.exe)
```

---

## English

**BibTrace (引溯)** is a read-only, evidence-backed LaTeX `.bib` bibliography verification, edition provenance, and report export tool available on **macOS (`.dmg`)**, **Windows 10/11 x64 (`.exe`)**, and **CLI**. Built with **Tauri 2, Rust, React, TypeScript, and SQLite**, it features a clean **Swiss International Typographic Style** interface with instant **Chinese / English (`中 / EN`)** switching across both the UI and exported reports.

BibTrace never modifies or overwrites your original `.bib` file. Combining **10 scholarly metadata sources**, an **opt-in Round-2 LLM arbiter with live web-search fallback**, and a **Stage-3 Interactive Human Errata Workbench**, it verifies whether each cited work exists, checks field-by-field accuracy against the cited edition, detects formal peer-reviewed publications for preprints, identifies duplicate citations, and exports both a **cleaned `.bib` file** and **audit reports with `.tex` `\cite` sync checklists and clickable provenance URLs**.

### Visual Walkthrough

#### 1. Configure Scholarly Sources & Optional Round-2 LLM
8 scholarly sources (`Crossref`, `OpenAlex`, `Europe PMC / PubMed`, `Open Library`, `DBLP`, `arXiv`, `DataCite`, and the `ACL Anthology Local SQLite Index`) work out of the box without API keys (`Semantic Scholar` and `IEEE Xplore` keys are optional). You can optionally connect any OpenAI-compatible endpoint (such as DeepSeek `deepseek-chat`, Qwen/Bailian, Zhipu, or local keyless Ollama) for Round-2 adjudication and native web search. All API keys are encrypted locally under the current OS user account (Windows DPAPI / macOS user-bound seal & Keychain).

![Settings: Scholarly Sources & Round-2 LLM](assets/screenshots/01-settings-sources-llm.png)

#### 2. Start a Verification Run: Custom Required Fields & High Concurrency
Choose which fields must be present for completeness (default: `title`, `author`, `year`, `venue`). **Unchecked fields (e.g., `doi` or `pages`) are never penalized when omitted, while any field present in your `.bib` is still verified for accuracy.** Drop your `.bib` file to inspect immediate offline entry conservation counts, choose concurrency (`4x Conservative` / **`10x Fast · Recommended`** / `16x Turbo`), and start.

![New Verification Setup](assets/screenshots/02-new-run-setup.png)

#### 3. High-Concurrency Workspace & 3-Round Triage
A non-blocking sliding-window scheduler (`JoinSet`) verifies entries in parallel: clean entries passing Round-1 deterministic rules appear immediately (**zero LLM token usage**), while multi-edition monographs, cross-lingual citations, rare abbreviations, and 0-hit entries automatically enter Round-2 LLM adjudication and live web search without stalling subsequent Round-1 lookups.

![Workspace Overview](assets/screenshots/03-workspace-overview.png)

#### 4. Stage-3 Interactive Errata Workbench, Inline Diffs & "Locate Evidence ↓"
Click any flagged entry to open the Stage-3 errata workbench with character-level inline diff highlighting:
- **Field Error / Missing**: Check or uncheck individual official verified field fixes to write into the exported `.bib`, or keep the original entry untouched;
- **Formal Upgrade**: Upgrade preprints to verified peer-reviewed journal/conference editions while keeping the original `BibKey` (automatically filtering out non-peer-reviewed repositories such as Zenodo, Figshare, OSF, and institutional self-archives);
- **Duplicate Merge**: Compare duplicate entries side-by-side, pick the canonical entry to retain, and remove redundant blocks (automatically tracking different-key merges that need `\cite{old} → \cite{new}` updates in `.tex`);
- **Unindexed / Corrupt Blocks**: Inspect raw BibTeX and choose whether to retain or delete from the exported `.bib`;
- **Direct LaTeX / BibTeX Override**: Manually edit raw BibTeX on any entry with optional audit notes, and click **`Locate Evidence ↓`** to smoothly scroll to the exact provenance record.

![Entry Drawer & Locate Evidence](assets/screenshots/04-drawer-locate-evidence.png)

#### 5. Live English (`EN`) / Chinese (`中`) Interface Toggle
Switch between `中` and `EN` in the top-right bar at any time to flip all labels, badges, filters, and export defaults instantaneously.

![English Mode Workspace](assets/screenshots/05-english-mode-workspace.png)

#### 6. Dual-Artifact Export: Cleaned `.bib` + 3-Section Audit PDF with `.tex` Citation Sync Checklist
After Stage-3 review, export both your **cleaned `.bib` file** and **language-matched audit reports** (`PDF` / `HTML` / `JSON`, exporting **100% pure English** when `EN` is active). The vector PDF uses a structured 3-section layout: **`01 / EXECUTIVE SUMMARY` (including Stage-3 errata counts + a LaTeX `.tex` `\cite` key update checklist) → `02 / ACTIONABLE ISSUES & UPGRADES` (recording every human errata decision + official links) → `03 / VERIFIED REFERENCES & LINKS` (clean title + clickable authoritative URL)**.

![Bilingual 3-Section PDF Reports](assets/screenshots/06-bilingual-pdf-reports.png)

---

### Verification Logic & Core Mechanics

1. **Core Guarantees**
   - **Read-Only Input & Entry Conservation**: Every entry is keyed by `(run_id, ordinal)`, preserving exact source order and line spans even for duplicate `BibKey`s or malformed BibTeX blocks.
   - **Strict Source Isolation**: Unchecked providers receive zero outbound requests and zero historical cache reads during the run.
   - **No False Penalties on Unrecorded Fields**: When an external database omits a field (e.g., missing page numbers in an abstract index), BibTrace marks the field `UNKNOWN` rather than accusing the input of being wrong.
2. **Multi-Dialect Parsing & Academic Normalization**
   - Expands `@string` macros and safe `crossref` inheritance, decodes LaTeX diacritics (`{\"a} → ä`, `{\l} → ł`), and supports `biblatex` standard aliases (`journaltitle → journal`, `date → year`, `issue → number`).
   - Handles contiguous uppercase initials (`JA ↔ J. A.`), European/Slavic surname transliterations (`Liapounoff ↔ Lyapunov`), ISO-4 journal abbreviations (`Ann. Phys. ↔ Annalen der Physik`), DOI-embedded electronic article numbers (`e1002442`), and publisher-exported auxiliary PDF `eprint` URLs.
3. **Four-Stage Multi-Source Retrieval (`R1–R4`)**
   - **R1 (Identifier Lookup)**: Queries official registries by DOI, arXiv ID, ACL ID, or ISBN.
   - **R2 (Independent Title Check)**: Always performs an independent title query alongside ID lookups to catch pasted wrong DOIs (`IDENTIFIER_MISMATCH`).
   - **R3 (Expanded Recall & Bibliographic Coordinate Lookup)**: Retries with `Main Title + First Author`, and performs reverse lookups by `Author + Year + Volume + First Page` on Crossref to recover foreign-language classics cited under translated titles.
   - **R4 (Preprint-to-Formal Chase & Canonical Preprint Merging)**: Chases formal conference/journal editions for preprints while unifying all preprint server DOIs (`10.48550/arxiv.*`, numeric `10.1101/*` bioRxiv/medRxiv, `10.21203/rs.*`, `10.26434/chemrxiv*`, `10.2139/ssrn.*`, `10.20944/preprints*`, `10.31219–31235/osf.io/*`), merging `10.48550/arxiv.<id>` and `arxiv:<id>` into a single canonical `PREPRINT` record.
4. **Work–Edition Book Timeline (`@book`) & Book Chapters (`@incollection` / `@inbook`)**
   - Aggregates all historical edition years and publishers across Open Library and Crossref so any legitimate original or reprint edition passes verification, while filtering out modern print-on-demand facsimile platforms (`CreateSpace`, `Creative Media Partners`).
   - Verifies book chapters via joint `Chapter Title + Parent Booktitle` queries, falling back to parent monograph verification when chapters lack individual DOIs.
5. **3-Round Progressive Adjudication & Anti-Hallucination Guardrails**
   - **Round 1 (Deterministic Rules — 100% entries)**: Resolves versions and verifies fields with zero LLM calls on passing entries.
   - **Round 2 (LLM Final Arbiter & Live Web Search — all non-passing entries when enabled)**: Reviews top database candidates in full BibTeX context (blocking paratext book reviews/errata/commentaries from hijacking primary works), and for 0-candidate entries invokes native server-side web search (e.g., DeepSeek `deepseek_web_search`) with `school`/`institution` awareness across university thesis repositories (DiVA, LUP, Qucosa, ETH, RWTH, etc.) and 1990s literature—**strictly verifying scholarly host authenticity and live page content before accepting any hit**.
   - **Round 3 (Interactive Human Errata & Dual Export)**: Records granular errata actions (field fixes, formal upgrades, duplicate merges, candidate disambiguation, deletions, or manual raw BibTeX overrides) into an immutable audit log, exporting both the cleaned `.bib` and snapshot `rN`.

### Seven Fine-Grained Evaluation Outcomes

| Outcome Badge | Meaning | Stage-3 Errata Actions |
| :--- | :--- | :--- |
| **`PASS`** | Work verified; cited edition is current/formal (or active preprint without formal edition); all checked fields accurate and required fields complete | None required; listed with clickable link in PDF Section `03` |
| **`FIELD ISSUE`** | Work located, but one or more supplied fields contradict verified metadata (year, author, venue, pages, wrong DOI) or a selected required field is missing | Selectively accept verified field fixes, keep original, or manually edit BibTeX |
| **`FORMAL UPGRADE`** | Preprint metadata is accurate, and a peer-reviewed journal/conference edition is confirmed (excluding Zenodo/Figshare/OA repositories) | Upgrade to formal edition (preserving `BibKey`) or retain preprint |
| **`DUPLICATE`** | Multiple entries cite the same work (automatically exempting distinct same-title formal papers published years apart in different journals) | Merge and remove redundant entries with automatic `.tex` `\cite` sync checklist |
| **`AMBIGUOUS`** | Multiple closely matching candidates require human disambiguation | Inspect candidate evidence and lock the intended edition |
| **`UNFOUND / NOT INDEXED`** | Not currently indexed in open databases or Round-2 web search (common for early print works, theses, or typos) | Review original BibTeX and choose to retain or remove from exported `.bib` |
| **`PARSE / NET ERROR`** | Malformed BibTeX syntax (e.g., headless blocks) or network/timeout failure prevented verification | Confirm deletion of corrupted fragments, or retry once online |

### Repository Structure

```text
BibTrace/
├── assets/
│   ├── brand/                    # Bauhaus 'bib' geometric SVG master icons
│   └── screenshots/              # Product walkthrough Retina PNG screenshots
├── config.example.toml           # Secret-free configuration template
├── crates/
│   ├── bibtrace-core/            # Rust engine: ingest -> normalize -> retrieve -> resolve -> verify -> llm -> decide -> report
│   │   ├── migrations/           # Versioned SQLite WAL schema
│   │   └── tests/                # Deterministic offline acceptance & regression test suite
│   └── bibtrace-cli/             # Headless CLI runner & ACL Anthology local index sync tool
├── src/                          # Swiss International Style bilingual (中/EN) React + TypeScript UI
├── src-tauri/                    # Tauri 2 desktop shell, IPC channels & Windows WebView2 PrintToPdf integration
├── examples/                     # Sample .bib input & exported report examples
└── docs/                         # Architecture specs, acceptance boundaries & Chinese PDF user manual
```

### License

Released under the [MIT License](LICENSE).
