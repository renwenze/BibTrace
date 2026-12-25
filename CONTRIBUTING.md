# 贡献指南 / Contributing to BibTrace

感谢关注并参与 **BibTrace（引溯）** 开源项目！为保持核验结果的确定性、可审计性与零幻觉原则，请在提交 Pull Request 前遵循以下工程规范。  
Thank you for contributing to **BibTrace**! To preserve deterministic, auditable, zero-hallucination verification, please follow the engineering rules below.

---

## 1. 核心工程准则 / Core Engineering Principles

1. **确定性与证据可溯源 / Determinism & Traceability**  
   禁止引入非确定性的 LLM 生成结论或猜测式 URL 拼接；每一条字段比对结论必须绑定 `evidence_id` 与明确的 `source_role`（`DIRECT / REGISTRY / INDEX / LINK_ONLY`）。  
   *Never introduce non-deterministic LLM judgments or guessed URL slugs. Every field verdict must link to an `evidence_id` and explicit `source_role`.*
2. **适配器与裁决规则解耦 / Decouple Providers from Decision Rules**  
   新增会议或学术数据源时，只需在 `crates/bibtrace-core/src/providers/` 中实现适配器并在 `provider_settings` 注册能力清单；`decide.rs` 规则层必须保持无网络 I/O 的纯函数实现。  
   *Add new academic venues or APIs inside `providers/` and register their capabilities in `provider_settings`. Keep `decide.rs` 100% pure and free of network I/O.*
3. **不提交任何真实凭据或运行数据库 / Zero Secrets or Runtime Databases**  
   仅允许提交无密钥的 `config.example.toml` 与确定性离线测试夹具；严禁在代码、测试或文档中硬编码任何 API Key。  
   *Never commit real API keys or personal `.sqlite3` runtime databases.*

---

## 2. 本地开发与提交前检查 / Pre-PR Checklist

```bash
# 1. 前端 TypeScript 严格检查与生产打包 / Frontend strict TS check & Vite build
npm run build

# 2. Rust 全工作区编译与 A01-A26 离线回归测试 / Rust workspace & A01-A26 regression tests
cargo test --workspace
```

---

## 3. 中英双语规范 / Bilingual (`zh-CN` & `en-US`) Parity

- 所有新增前端交互文案须同步写入 `src/i18n.ts` 的 `"zh-CN"` 与 `"en-US"` 词典。  
  *All new UI strings must be added to both `"zh-CN"` and `"en-US"` dictionaries in `src/i18n.ts`.*
- 面向用户与开发者的核心文档须保持中英双语说明。  
  *Keep user- and developer-facing Markdown documentation bilingual.*
