<p align="center">
  <img src="assets/brand/logo-app-icon.svg" width="92" height="92" alt="BibTrace Logo" />
</p>

<h1 align="center">BibTrace · 引溯</h1>

<p align="center">
  <strong>LaTeX <code>.bib</code> 参考文献真实性核验、版本溯源与报告导出工具</strong><br/>
  <strong>Evidence-Backed LaTeX <code>.bib</code> Reference Verification &amp; Edition Provenance Tool</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.5.0-111318?style=flat-square" alt="Version 0.5.0" />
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

工具以**只读方式**解析你的 `.bib` 文件（绝不直接修改或覆写原文件），通过 **10 个学术元数据来源 + 可选第 2 轮大模型复核与联网检索 + 第 3 轮人工确认** 的分级流程，逐条核对文献是否真实存在、所填字段是否准确、预印本是否已有正式发表版本、文件内是否存在重复引用，并导出附带可点击官方链接的精简汇总报告。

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

#### 4. 条目详情抽屉：逐字段对照、「定位证据 ↓」与人工确认
点击任意条目展开右侧抽屉，默认仅展示存在差异的字段（如年份不符、标题与所填 DOI 指向不同论文的标识符错配）。点击 `定位证据 ↓` 自动平滑滚动至底部对应的官方原始数据库记录并高亮标记，支持在底部一键「采信推荐字段修正」或「保留原记录」（每次确认自动冻结新修订快照 `rN`）。

![详情抽屉与定位证据](assets/screenshots/04-drawer-locate-evidence.png)

#### 5. 一键切换中 / 英（`EN`）界面
右上角可随时切换 `中 / EN` 界面语言，所有状态分类、筛选标签与操作项实时同步切换。

![英文界面工作台](assets/screenshots/05-english-mode-workspace.png)

#### 6. 语言自动同步的三段式汇总与可点击链接 PDF 报告
导出报告（`PDF` / `HTML` / `JSON`）的语言严格跟随当前界面所选语言（处于 `EN` 时导出 **100% 纯英文** PDF）。PDF 采用紧凑的三段式排版：**`01 核验汇总总览` → `02 需关注与异常文献（附可点击链接 + 具体问题字段说明）` → `03 核验通过文献清册（仅保留标题 + 最优可点击权威链接）`**。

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
   - **第 2 轮（大模型终审与联网检索，覆盖第 1 轮未通过条目）**：① 有候选时传入原始 BibTeX 与前 6 条真实检索候选做跨语种/缩写消歧，仅允许从真实候选中选定版本；② 常规库 0 命中时启用原生联网搜索（如 DeepSeek `deepseek_web_search`）并改写检索词二次查库，**强制要求返回格式合法且可访问的权威学术/馆藏 `https://` 链接才予以采信**，无有效外部链接一律维持「未检索到」。
   - **第 3 轮（人工确认）**：用户手动采信修正、替换正式版或保留原记录，生成不可变修订快照 `rN`。

### 6 类评估结论说明

| 结论标签 | 判定含义 | 处理建议 |
| :--- | :--- | :--- |
| **`通过 (PASS)`** | 文献真实存在，所引即目标正式版（或尚无正式版的有效预印本），已填字段准确且所选必填项完整 | 无需修改；导出 PDF 第 `03` 节保留标题与可点击链接 |
| **`关键字段错误/缺失 (FIELD_ISSUE)`** | 文献已定位，但存在已填字段与证据不符（年份/作者/容器/页码/错配 DOI）或所选必填项缺失 | 在详情抽屉查看标红字段对照并修正原 `.bib` |
| **`可升级正式版` / `重复引用`** | 条目自身字段无误，但所引预印本已有正式发表版，或同文件内多个 `BibKey` 指向同一文献 | 按投稿规范决定是否替换为正式版或合并重复 `BibKey` |
| **`待人工消歧 (AMBIGUOUS)`** | 未开启第 2 轮 LLM（或多个候选高度相近）无法由规则唯一锁定 | 在抽屉候选列表中手动点选，或开启第 2 轮 LLM 重跑 |
| **`未检索到/疑似不存在 (NOT_FOUND)`** | 全部已启用学术库与第 2 轮联网检索均无匹配出版记录 | 重点排查拼写严重错误或生成式工具虚构引文 |
| **`解析或网络异常 (SYSTEM_ERROR)`** | `.bib` 条目语法损坏，或因断网/接口超时未能完成查询 | 与「文献不存在」严格区分；修好语法或恢复网络后重试 |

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

BibTrace never modifies or overwrites your original `.bib` file. Combining **10 scholarly metadata sources**, an **opt-in Round-2 LLM arbiter with live web-search fallback**, and **Round-3 human revision snapshots**, it verifies whether each cited work exists, checks field-by-field accuracy against the cited edition, detects formal publications for preprints, identifies duplicate citations, and exports concise reports with clickable provenance URLs.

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

#### 4. Entry Detail Drawer, Smooth "Locate Evidence ↓", & Human Revisions
Click any row to open the detail drawer showing field discrepancies (such as year errors or `IDENTIFIER_MISMATCH` when a pasted DOI points to a different paper than the title). Clicking **`Locate Evidence ↓`** smoothly scrolls to and highlights the exact provenance record URL at the bottom of the drawer. Applying a human decision (`Accept Recommended Fixes` or `Keep Original`) freezes an immutable new revision snapshot (`r1 → r2`).

![Entry Drawer & Locate Evidence](assets/screenshots/04-drawer-locate-evidence.png)

#### 5. Live English (`EN`) / Chinese (`中`) Interface Toggle
Switch between `中` and `EN` in the top-right bar at any time to flip all labels, badges, filters, and export defaults instantaneously.

![English Mode Workspace](assets/screenshots/05-english-mode-workspace.png)

#### 6. Language-Matched 3-Section Summary & Clickable-Links PDF Reports
Exported `PDF` and `HTML` reports automatically match the active UI language (exporting **100% pure English** when `EN` is selected). The vector PDF uses a clean 3-section layout: **`01 / EXECUTIVE SUMMARY` → `02 / ACTIONABLE ISSUES & UPGRADES` (clickable links + specific field discrepancies only) → `03 / VERIFIED REFERENCES & LINKS` (clean title + clickable authoritative URL)**.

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
   - **Round 2 (LLM Final Arbiter & Live Web Search — all non-passing entries when enabled)**: Reviews top database candidates in full BibTeX context, and for 0-candidate entries invokes native server-side web search (e.g., DeepSeek `deepseek_web_search`) plus LLM query-rewrite database re-retrieval—**strictly requiring a valid, accessible scholarly/library `https://` URL before accepting any web hit**.
   - **Round 3 (Human Final Override)**: Records explicit user choices into an auditable decision log and freezes a new report snapshot `rN`.

### Six Converged Evaluation Outcomes

| Outcome Badge | Meaning | Recommended Action |
| :--- | :--- | :--- |
| **`PASS`** | Work verified; cited edition is current/formal (or active preprint without formal edition); all checked fields accurate and required fields complete | None required; listed with clickable link in PDF Section `03` |
| **`FIELD ISSUE`** | Work located, but one or more supplied fields contradict verified metadata (year, author, venue, pages, wrong DOI) or a selected required field is missing | Open drawer to inspect highlighted field diffs and update `.bib` |
| **`FORMAL UPGRADE` / `DUPLICATE`** | Entry metadata is accurate, but a formal peer-reviewed edition exists for the cited preprint, or multiple `BibKey`s in the file cite the same work | Upgrade preprint to formal edition if appropriate, or merge duplicate `BibKey`s |
| **`AMBIGUOUS`** | Multiple closely matching candidates could not be uniquely locked without Round-2 LLM or human selection | Pick the intended candidate in the drawer or enable Round-2 LLM |
| **`NOT FOUND`** | Zero matching publication records across all enabled scholarly databases and Round-2 live web search | Inspect carefully for severe typos or AI-hallucinated fake citations |
| **`PARSE / NET ERROR`** | Malformed BibTeX syntax or network/timeout failure prevented external verification | Distinct from fake citations; fix syntax or retry failed entries once online |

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
