import { invoke, Channel, isTauri } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { open as shellOpen } from "@tauri-apps/plugin-shell";
import {
  DuplicateGroupView,
  EntryErrataState,
  EntryVerificationResult,
  HumanDecisionRecord,
  LlmSettingsView,
  ProviderStatusView,
  ProviderTestResponse,
  RevisionSummaryItem,
  RunEvent,
  RunOverview,
  SaveLlmSettingsRequest,
} from "./types";

export function isDesktopRuntime(): boolean {
  try {
    return isTauri() || "__TAURI_INTERNALS__" in window;
  } catch {
    return false;
  }
}

function safeInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isDesktopRuntime()) {
    return Promise.reject(
      new Error(
        "当前在浏览器标签页 (http://localhost:1420) 中无法调用桌面后端；请切换到 macOS 程序坞中的独立桌面应用窗口「BibTrace」操作。（若桌面窗口已关闭，请在终端重新运行 npm run tauri:dev）"
      )
    );
  }
  return invoke<T>(cmd, args);
}

export const BROWSER_PREVIEW_PROVIDERS: ProviderStatusView[] = [
  {
    provider: "crossref",
    display_name_zh: "Crossref",
    display_name_en: "Crossref",
    purpose_zh: "官方 DOI 登记注册元数据、作者、卷期页码与预印本-正式版关联",
    purpose_en: "Official DOI registry metadata, authors, pagination, and preprint-formal relations",
    trigger_condition_zh: "默认勾选：通用 DOI 直查与补充题名检索",
    trigger_condition_en: "Default enabled: DOI lookup & bibliographic search",
    apply_url: "https://www.crossref.org/documentation/retrieve-metadata/rest-api/",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "REGISTRY",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "dblp",
    display_name_zh: "DBLP",
    display_name_en: "DBLP Computer Science Bibliography",
    purpose_zh: "计算机会议与期刊权威书目索引，区分 CoRR 预印本与正式会议/期刊条目",
    purpose_en: "Computer science conference & journal index distinguishing CoRR vs formal venues",
    trigger_condition_zh: "默认勾选：计算机科学独立题名检索与作者/会议记录核验",
    trigger_condition_en: "Default enabled: Independent title lookup & CS venue verification",
    apply_url: "https://dblp.org/faq/How+to+use+the+dblp+search+API.html",
    supported_operations: ["search_title"],
    access_mode: "INDEX",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "datacite",
    display_name_zh: "DataCite",
    display_name_en: "DataCite",
    purpose_zh: "核验 arXiv 原生 DOI (10.48550)、科学数据集与软件登记记录",
    purpose_en: "Verifies arXiv native DOIs (10.48550), datasets, and software DOI registrations",
    trigger_condition_zh: "默认按需调用：Crossref 未命中或 10.48550 前缀",
    trigger_condition_en: "On-demand: Crossref miss or 10.48550 arXiv DOIs",
    apply_url: "https://support.datacite.org/",
    supported_operations: ["lookup_id"],
    access_mode: "REGISTRY",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "arxiv",
    display_name_zh: "arXiv",
    display_name_en: "arXiv e-Print Archive",
    purpose_zh: "核验预印本基础 ID、指定 vN 版本快照、提交/修订日期及回填发表信息",
    purpose_en: "Verifies arXiv base ID, specific vN revision dates, and optional journal-ref/DOI",
    trigger_condition_zh: "默认按需调用：含 arXiv ID 或疑似预印本（>=3s 限速）",
    trigger_condition_en: "On-demand: Preprint IDs or reverse checks (>=3s rate limit)",
    apply_url: "https://info.arxiv.org/help/api/tou.html",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "DIRECT",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "acl_local",
    display_name_zh: "ACL Anthology 本地索引",
    display_name_en: "ACL Anthology Local Index",
    purpose_zh: "本地毫秒级核验 CL/NLP 官方卷目，精准区分 Main、Findings、Workshop 与 Demo",
    purpose_en: "Millisecond local CL/NLP official archive distinguishing Main, Findings, Workshop & Demo",
    trigger_condition_zh: "默认勾选：离线/在线均可直查题名与 Anthology ID",
    trigger_condition_en: "Default enabled: Local title/ID lookup & formal NLP venue verification",
    apply_url: "https://aclanthology.org/faq/api/",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "DIRECT",
    requires_network: false,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "VALID",
    snapshot_version: "2026.12-seed",
    available: true,
  },
  {
    provider: "openalex",
    display_name_zh: "OpenAlex",
    display_name_en: "OpenAlex",
    purpose_zh: "全学科 2.5 亿+ 文献广谱召回与多出版位置补充（自然科学、医学、社科、工程）",
    purpose_en: "All-discipline 250M+ works recall & publication locations",
    trigger_condition_zh: "默认勾选：跨学科题名检索与出版链接发现",
    trigger_condition_en: "Default enabled: All-discipline title recall & location discovery",
    apply_url: "https://help.openalex.org/api/authentication/",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "INDEX",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "europe_pmc",
    display_name_zh: "Europe PMC / PubMed",
    display_name_en: "Europe PMC / PubMed",
    purpose_zh: "生物医学、神经科学、心理学与生命科学权威文献库（覆盖 MEDLINE / PubMed / PMC）",
    purpose_en: "Biomedical, neuroscience, psychology & life sciences archive (PubMed / MEDLINE)",
    trigger_condition_zh: "默认勾选：生命科学/神经科学/医学期刊核验（免密可用）",
    trigger_condition_en: "Default enabled: Life sciences & neuroscience verification",
    apply_url: "https://europepmc.org/RestfulWebService",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "INDEX",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "open_library",
    display_name_zh: "Open Library (图书与 ISBN)",
    display_name_en: "Open Library (Books & ISBN)",
    purpose_zh: "全球纸质专著、经典教材与多版次图书权威书目库（原生支持无 DOI 图书与 ISBN 核验）",
    purpose_en: "Global printed books, monographs & multi-edition ISBN registry",
    trigger_condition_zh: "默认勾选：@book / @inbook 专著与历史版次核对（免密可用）",
    trigger_condition_en: "Default enabled: @book / @inbook & ISBN multi-edition lookup",
    apply_url: "https://openlibrary.org/developers/api",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "REGISTRY",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "semantic_scholar",
    display_name_zh: "Semantic Scholar",
    display_name_en: "Semantic Scholar Academic Graph",
    purpose_zh: "外部标识符桥接与疑难候选消歧补充查询",
    purpose_en: "External identifier bridging and fallback recall for ambiguous candidates",
    trigger_condition_zh: "默认仅补查：初步匹配无果或候选冲突时触发",
    trigger_condition_en: "Fallback only: Triggered when initial match fails or conflicts",
    apply_url: "https://www.semanticscholar.org/product/api",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "INDEX",
    requires_network: true,
    requires_key: false,
    anonymous_supported: true,
    enabled_by_default: true,
    user_enabled: true,
    credential_state: "ANONYMOUS_AVAILABLE",
    available: true,
  },
  {
    provider: "ieee",
    display_name_zh: "IEEE Xplore Metadata API",
    display_name_en: "IEEE Xplore Metadata API",
    purpose_zh: "IEEE 会议与期刊（如 CVPR、ICCV、TPAMI 等）出版方官方直连元数据核验",
    purpose_en: "Direct publisher metadata verification for IEEE conferences & journals",
    trigger_condition_zh: "默认关闭：配置有效 API Key 并通过连接测试后启用",
    trigger_condition_en: "Default off: Enabled after configuring & testing valid API key",
    apply_url: "https://developer.ieee.org/",
    supported_operations: ["lookup_id", "search_title"],
    access_mode: "DIRECT",
    requires_network: true,
    requires_key: true,
    anonymous_supported: false,
    enabled_by_default: false,
    user_enabled: false,
    credential_state: "UNCONFIGURED",
    available: false,
  },
];

export const api = {
  getProviders: () => safeInvoke<ProviderStatusView[]>("get_providers"),

  saveDefaults: (enabledProviders: string[], crossrefMailto?: string | null) =>
    safeInvoke<ProviderStatusView[]>("save_defaults", {
      enabledProviders,
      crossrefMailto: crossrefMailto ?? null,
    }),

  resetDefaults: () => safeInvoke<ProviderStatusView[]>("reset_defaults"),

  testProvider: (provider: string, candidateKey?: string | null) =>
    safeInvoke<ProviderTestResponse>("test_provider", {
      provider,
      candidateKey: candidateKey || null,
    }),

  saveCredential: (provider: string, apiKey: string, verified: boolean) =>
    safeInvoke<string>("save_credential", { provider, apiKey, verified }),

  deleteCredential: (provider: string) =>
    safeInvoke<ProviderStatusView[]>("delete_credential", { provider }),

  pickAndImportBib: async (encoding: string, language: string): Promise<RunOverview | null> => {
    if (!isDesktopRuntime()) {
      throw new Error(
        "浏览器预览标签页无法打开本地文件选择器；请切换到独立桌面应用窗口「BibTrace」导入 .bib 文件。"
      );
    }
    const selected = await open({
      multiple: false,
      filters: [{ name: "BibTeX Bibliography", extensions: ["bib", "bibtex", "txt"] }],
    });
    if (!selected || Array.isArray(selected)) {
      return null;
    }
    return safeInvoke<RunOverview>("import_bib", {
      filePath: selected,
      fileName: null,
      rawContent: null,
      encoding,
      language,
    });
  },

  importDroppedBib: (fileName: string, rawContent: string, encoding: string, language: string) =>
    safeInvoke<RunOverview>("import_bib", {
      filePath: null,
      fileName,
      rawContent,
      encoding,
      language,
    }),

  importSample: (language: string) =>
    safeInvoke<RunOverview>("import_sample", { language }),

  startRun: (params: {
    run_id: string;
    requested_sources: string[];
    fallback_policy: string;
    use_historical_cache: boolean;
    concurrency?: number;
    required_fields?: string[] | null;
    enable_llm_assist?: boolean;
  }) => safeInvoke<RunOverview>("start_run", { req: params }),

  getRequiredFieldsDefault: () =>
    isDesktopRuntime()
      ? safeInvoke<string[]>("get_required_fields_default")
      : Promise.resolve(["title", "author", "year", "venue"]),

  saveRequiredFieldsDefault: (fields: string[]) =>
    safeInvoke<string[]>("save_required_fields_default", { fields }),

  getLlmSettings: () =>
    isDesktopRuntime()
      ? safeInvoke<LlmSettingsView>("get_llm_settings")
      : Promise.resolve({
          enabled_by_default: false,
          base_url: "https://api.openai.com/v1",
          model: "gpt-4o-mini",
          has_api_key: false,
          credential_state: "UNCONFIGURED" as const,
          available: false,
        }),

  saveLlmSettings: (req: SaveLlmSettingsRequest) =>
    safeInvoke<LlmSettingsView>("save_llm_settings", { req }),

  testLlm: (params: {
    baseUrl?: string | null;
    model?: string | null;
    apiKey?: string | null;
  }) =>
    safeInvoke<ProviderTestResponse>("test_llm", {
      baseUrl: params.baseUrl ?? null,
      model: params.model ?? null,
      apiKey: params.apiKey ?? null,
    }),

  cloneRunForSources: (sourceRunId: string) =>
    safeInvoke<RunOverview>("clone_run_for_sources", { sourceRunId }),

  listRuns: (includeSamples = false) =>
    isDesktopRuntime()
      ? safeInvoke<RunOverview[]>("list_runs", { includeSamples })
      : Promise.resolve([]),

  getRun: (runId: string) => safeInvoke<RunOverview | null>("get_run", { runId }),

  listEntries: (runId: string) =>
    safeInvoke<EntryVerificationResult[]>("list_entries", { runId }),

  getEntry: (entryId: string) =>
    safeInvoke<EntryVerificationResult | null>("get_entry", { entryId }),

  listDuplicateGroups: (runId: string) =>
    safeInvoke<DuplicateGroupView[]>("list_duplicate_groups", { runId }),

  listDecisions: (runId: string) =>
    safeInvoke<HumanDecisionRecord[]>("list_decisions", { runId }),

  listRevisions: (runId: string) =>
    safeInvoke<RevisionSummaryItem[]>("list_revisions", { runId }),

  watchRun: async (
    runId: string,
    afterSeq: number,
    onEvent: (ev: RunEvent) => void
  ): Promise<number> => {
    if (!isDesktopRuntime()) return 0;
    const channel = new Channel<RunEvent>();
    channel.onmessage = onEvent;
    return safeInvoke<number>("watch_run", {
      runId,
      afterSeq,
      onEvent: channel,
    });
  },

  controlRun: (runId: string, action: "PAUSE" | "RESUME" | "CANCEL" | "RETRY_FAILED" | "REFRESH_VERSIONS") =>
    safeInvoke<RunOverview>("control_run", { runId, action }),

  recordDecision: (req: {
    run_id: string;
    expected_revision: number;
    target_type: "ENTRY" | "CONFLICT" | "DUPLICATE_GROUP";
    target_id: string;
    entry_id?: string | null;
    conflict_id?: string | null;
    action: string;
    selected_value?: string | null;
    rationale?: string | null;
  }) => safeInvoke<RunOverview>("record_decision", { req }),

  applyErrata: (req: {
    run_id: string;
    expected_revision: number;
    target_type: "ENTRY" | "DUPLICATE_GROUP";
    target_id: string;
    mode:
      | "APPLY_FIELDS"
      | "KEEP_ORIGINAL"
      | "UPGRADE_FORMAL"
      | "SELECT_CANDIDATE"
      | "DELETE_ENTRY"
      | "MANUAL_BIBTEX"
      | "MERGE_GROUP"
      | "KEEP_ALL_GROUP"
      | "RESET";
    accepted_fields?: string[];
    target_version_id?: string | null;
    keep_entry_id?: string | null;
    custom_bibtex?: string | null;
    note?: string | null;
  }) =>
    safeInvoke<RunOverview>("apply_errata", {
      req: {
        ...req,
        accepted_fields: req.accepted_fields ?? [],
        target_version_id: req.target_version_id ?? null,
        keep_entry_id: req.keep_entry_id ?? null,
        custom_bibtex: req.custom_bibtex ?? null,
        note: req.note ?? null,
      },
    }),

  previewEntryBibtex: (entryId: string, draftOverride?: EntryErrataState | null) =>
    safeInvoke<string | null>("preview_entry_bibtex", {
      entryId,
      draftOverride: draftOverride ?? null,
    }),

  exportCorrectedBibWithDialog: async (params: {
    runId: string;
    fileName: string;
  }): Promise<string | null> => {
    if (!isDesktopRuntime()) {
      throw new Error("请切换到独立桌面应用窗口「BibTrace」导出 .bib 文件。");
    }
    const baseStem = params.fileName.replace(/\.[^.]+$/, "");
    const defaultName = `${baseStem}_corrected.bib`;
    const targetPath = await save({
      defaultPath: defaultName,
      filters: [{ name: "BibTeX Bibliography", extensions: ["bib"] }],
    });
    if (!targetPath) {
      return null;
    }
    return safeInvoke<string>("export_corrected_bib", {
      runId: params.runId,
      targetPath,
    });
  },

  exportReportWithDialog: async (params: {
    runId: string;
    fileName: string;
    revision: number;
    format: "PDF" | "HTML" | "JSON";
    filterEntryIds?: string[] | null;
    filterDescription?: string | null;
    language?: string | null;
  }): Promise<string | null> => {
    if (!isDesktopRuntime()) {
      throw new Error("请切换到独立桌面应用窗口「BibTrace」导出报告。");
    }
    const baseStem = params.fileName.replace(/\.[^.]+$/, "");
    const now = new Date();
    const ts = `${now.getFullYear()}${String(now.getMonth() + 1).padStart(2, "0")}${String(
      now.getDate()
    ).padStart(2, "0")}_${String(now.getHours()).padStart(2, "0")}${String(
      now.getMinutes()
    ).padStart(2, "0")}`;
    const ext = params.format.toLowerCase();
    const isEn = (params.language || "").startsWith("en");
    const defaultName = isEn
      ? `BibTrace_${baseStem}_Report_${ts}_r${params.revision}.${ext}`
      : `BibTrace_${baseStem}_核验报告_${ts}_r${params.revision}.${ext}`;

    const targetPath = await save({
      defaultPath: defaultName,
      filters: [{ name: `${params.format} Report`, extensions: [ext] }],
    });
    if (!targetPath) {
      return null;
    }

    return safeInvoke<string>("export_report", {
      runId: params.runId,
      revision: params.revision,
      format: params.format,
      targetPath,
      filterEntryIds: params.filterEntryIds ?? null,
      filterDescription: params.filterDescription ?? null,
      language: params.language ?? null,
    });
  },

  refreshAclIndex: (fromFilePath?: string | null) =>
    safeInvoke<ProviderStatusView[]>("refresh_index", {
      fromFilePath: fromFilePath ?? null,
    }),

  clearCache: (provider?: string | null) =>
    safeInvoke<number>("clear_cache", { provider: provider ?? null }),

  deleteRun: (runId: string) => safeInvoke<void>("delete_run", { runId }),

  openExternalUrl: async (url: string) => {
    if (!url.startsWith("https://") && !url.startsWith("http://")) {
      return;
    }
    try {
      await shellOpen(url);
    } catch {
      window.open(url, "_blank", "noopener,noreferrer");
    }
  },
};
