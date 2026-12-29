import {
  Language,
  PrimaryStatus,
  ExistenceStatus,
  ReviewState,
  FieldStatus,
  EvaluationBucket,
  AdjudicatedBy,
  EntryVerificationResult,
} from "./types";

export const REQUIRED_FIELD_OPTIONS: Array<{
  key: string;
  zh: string;
  en: string;
  defaultChecked: boolean;
}> = [
  { key: "title", zh: "题名 (title)", en: "Title (title)", defaultChecked: true },
  { key: "author", zh: "作者/编者 (author)", en: "Author / Editor", defaultChecked: true },
  { key: "year", zh: "年份 (year)", en: "Year (year)", defaultChecked: true },
  { key: "venue", zh: "期刊/会议/书目容器", en: "Venue (journal/booktitle)", defaultChecked: true },
  { key: "doi", zh: "DOI (doi)", en: "DOI (doi)", defaultChecked: false },
  { key: "pages", zh: "页码/文章号 (pages)", en: "Pages / Article No.", defaultChecked: false },
  { key: "volume", zh: "卷号 (volume)", en: "Volume (volume)", defaultChecked: false },
  { key: "number", zh: "期号 (number)", en: "Issue (number)", defaultChecked: false },
  { key: "publisher", zh: "出版社 (publisher)", en: "Publisher", defaultChecked: false },
  { key: "url", zh: "链接 (url)", en: "URL (url)", defaultChecked: false },
];

export const UI_TEXT = {
  "zh-CN": {
    brandSubtitle: "引溯 · 参考文献证据核验",
    navNew: "新建核验",
    navWorkspace: "当前工作区",
    navHistory: "任务历史",
    navSettings: "检索服务与 API Key",
    exportBib: "导出修改后 .bib",
    exportPdf: "导出统计报告 PDF",
    exportScopeAll: "全部条目",
    exportScopeFiltered: "当前筛选结果",
    modeRecommended: "推荐配置",
    modeCustom: "自定义",
    modeLocalOnly: "仅本地（完全断网）",
    saveAsDefault: "保存为我的默认",
    resetRecommended: "恢复推荐",
    configureKey: "配置凭据",
    dropBibTitle: "拖放 LaTeX .bib 文件至此，或点击选择文件",
    dropBibHint: "点击“开始核验”前不发送任何网络请求 · 原文件全程只读",
    pickBibBtn: "打开 .bib 文件",
    trySampleBtn: "试用示例 (.bib)",
    sampleBanner: "示例演示任务 — 独立于用户历史，不覆盖真实记录",
    startVerifyBtn: "开始核验",
    localContinueBtn: "仅本地继续",
    useCacheToggle: "允许读取已勾选来源的历史缓存（显示获取时间）",
    parseSummaryTitle: "本地解析与查重概览（零联网）",
    tabAll: "全部结果",
    tabReview: "待人工复核",
    tabConflicts: "版本与冲突",
    tabDuplicates: "重复文献",
    tabLogs: "运行日志",
    pause: "暂停",
    resume: "恢复",
    cancel: "取消",
    retryFailed: "仅重试失败项",
    refreshVersions: "刷新版本追查",
    rerunNewSources: "改源另建关联任务",
    searchPlaceholder: "按 BibKey / 标题 / 作者检索...",
    sortSourceOrder: "保持源文件顺序",
    sortRiskOrder: "按风险优先级排序",
    acceptRecommended: "采纳推荐版本",
    keepOriginal: "保留所引版本",
    acceptFieldFixes: "确认采纳字段更正建议",
    keepOriginalRecord: "保留原 BibTeX 记录",
    deferReview: "暂缓处理",
    markDifferent: "标记为不同作品",
    undoDecision: "撤销人工决定",
  },
  "en-US": {
    brandSubtitle: "Deterministic BibTeX Verification & Provenance",
    navNew: "New Check",
    navWorkspace: "Workspace",
    navHistory: "Run History",
    navSettings: "Providers & API Keys",
    exportBib: "Export Corrected .bib",
    exportPdf: "Export Report PDF",
    exportScopeAll: "All Entries",
    exportScopeFiltered: "Filtered View",
    modeRecommended: "Recommended",
    modeCustom: "Custom",
    modeLocalOnly: "Local Only (Zero Network)",
    saveAsDefault: "Save as My Default",
    resetRecommended: "Reset Recommended",
    configureKey: "Configure",
    dropBibTitle: "Drop a LaTeX .bib file here, or click to browse",
    dropBibHint: "Zero network requests before clicking Start Verification · Source file is strictly read-only",
    pickBibBtn: "Open .bib File",
    trySampleBtn: "Try Sample (.bib)",
    sampleBanner: "SAMPLE DEMO RUN — Isolated from user history",
    startVerifyBtn: "Start Verification",
    localContinueBtn: "Continue Local-Only",
    useCacheToggle: "Allow historical cache from enabled sources (shows timestamp)",
    parseSummaryTitle: "Local Parse & Deduplication Summary (Offline)",
    tabAll: "All Results",
    tabReview: "Pending Review",
    tabConflicts: "Versions & Conflicts",
    tabDuplicates: "Duplicates",
    tabLogs: "Event Log",
    pause: "Pause",
    resume: "Resume",
    cancel: "Cancel",
    retryFailed: "Retry Failed Only",
    refreshVersions: "Refresh Versions",
    rerunNewSources: "Clone Run with New Sources",
    searchPlaceholder: "Filter by BibKey / Title / Author...",
    sortSourceOrder: "Source File Order",
    sortRiskOrder: "Sort by Risk Priority",
    acceptRecommended: "Accept Recommended Edition",
    keepOriginal: "Keep Cited Edition",
    acceptFieldFixes: "Accept Field Corrections",
    keepOriginalRecord: "Keep Original BibTeX",
    deferReview: "Defer",
    markDifferent: "Mark Different Work",
    undoDecision: "Undo Decision",
  },
} as const;

export function labelEvalBucket(b: EvaluationBucket | undefined, lang: Language): string {
  const bucket = b || "SYSTEM_ERROR";
  const zh: Record<EvaluationBucket, string> = {
    PASS: "通过",
    FIELD_ISSUE: "字段错误/缺失",
    FORMAL_UPGRADE: "可升级正式版",
    DUPLICATE: "重复引用",
    VERSION_OR_DUPLICATE: "可升级正式版",
    AMBIGUOUS: "待人工消歧",
    NOT_FOUND: "暂未检出出处",
    SYSTEM_ERROR: "解析/网络异常",
  };
  const en: Record<EvaluationBucket, string> = {
    PASS: "PASS",
    FIELD_ISSUE: "FIELD ISSUE",
    FORMAL_UPGRADE: "FORMAL UPGRADE",
    DUPLICATE: "DUPLICATE",
    VERSION_OR_DUPLICATE: "FORMAL UPGRADE",
    AMBIGUOUS: "DISAMBIGUATE",
    NOT_FOUND: "UNFOUND",
    SYSTEM_ERROR: "PARSE / NET ERR",
  };
  return lang === "zh-CN" ? zh[bucket] || bucket : en[bucket] || bucket;
}

/// Entry-level precise horizontal badge text:
/// 1. Shows `排队待检` / `检索核验中…` when the entry hasn't finished checking yet.
/// 2. Distinguishes `FORMAL_UPGRADE` vs `DUPLICATE` cleanly.
export function labelEntryOutcomeBadge(
  e: Pick<
    EntryVerificationResult,
    | "stage"
    | "parse_ok"
    | "eval_bucket"
    | "tags"
    | "cited_version_id"
    | "formal_version_id"
    | "preferred_version_id"
    | "missing_core"
    | "incorrect_fields"
  >,
  lang: Language
): string {
  const zh = lang === "zh-CN";
  if (e.stage === "QUEUED") {
    return zh ? "排队待检" : "QUEUED";
  }
  if (e.stage === "RETRIEVING" || e.stage === "RETRY_WAIT") {
    return zh ? "检索核验中…" : "CHECKING…";
  }
  if (!e.parse_ok) {
    return zh ? "语法解析失败" : "PARSE ERROR";
  }

  const bk = e.eval_bucket || "SYSTEM_ERROR";
  if (bk === "DUPLICATE" || (bk === "VERSION_OR_DUPLICATE" && e.tags.includes("DUPLICATE_ENTRY"))) {
    return zh ? "重复引用" : "DUPLICATE";
  }
  if (bk === "FORMAL_UPGRADE" || bk === "VERSION_OR_DUPLICATE") {
    return zh ? "可升级正式版" : "FORMAL UPGRADE";
  }

  if (bk === "FIELD_ISSUE") {
    if (e.incorrect_fields.length > 0 && e.missing_core.length > 0) {
      return zh ? "字段有误 · 缺必填" : "ERROR + MISSING";
    }
    if (e.incorrect_fields.length === 0 && e.missing_core.length > 0) {
      return zh ? "必填字段缺失" : "MISSING REQ";
    }
    return zh ? "关键字段错误" : "FIELD ERROR";
  }

  return labelEvalBucket(bk, lang);
}

export function labelErrataSummary(
  e: Pick<EntryVerificationResult, "eval_bucket" | "errata_state">,
  lang: Language
): { text: string; tone: "none" | "pending" | "fixed" | "deleted" | "kept" } {
  const zh = lang === "zh-CN";
  const st = e.errata_state;
  if (!st || !st.handled || !st.mode || st.mode === "NONE") {
    if (e.eval_bucket === "PASS") {
      return { text: zh ? "原样通过" : "Verified OK", tone: "none" };
    }
    return { text: zh ? "待人工勘误" : "Pending Errata", tone: "pending" };
  }
  switch (st.mode) {
    case "APPLY_FIELDS":
      if (!st.accepted_fields || st.accepted_fields.length === 0) {
        return { text: zh ? "✓ 保留原值" : "✓ Kept Original", tone: "kept" };
      }
      return {
        text: zh
          ? `✓ 已修字段 (${st.accepted_fields.join(", ")})`
          : `✓ Fixed (${st.accepted_fields.join(", ")})`,
        tone: "fixed",
      };
    case "UPGRADE_FORMAL":
      return { text: zh ? "✓ 已升级正式版" : "✓ Upgraded Formal", tone: "fixed" };
    case "SELECT_CANDIDATE":
      return { text: zh ? "✓ 已采信候选" : "✓ Candidate Adopted", tone: "fixed" };
    case "MANUAL_BIBTEX":
      return { text: zh ? "✓ 已手动改原文" : "✓ Manual BibTeX", tone: "fixed" };
    case "MERGE_DUPLICATE_DELETE":
      return {
        text: zh
          ? `✓ 合并移除 (留 ${st.merged_into_bibkey || ""})`
          : `✓ Merged into ${st.merged_into_bibkey || "primary"}`,
        tone: "deleted",
      };
    case "DELETE_ENTRY":
      return { text: zh ? "✓ 已标记删除" : "✓ Marked Deleted", tone: "deleted" };
    case "KEEP_ORIGINAL":
      return { text: zh ? "✓ 确认保留原文" : "✓ Kept Original", tone: "kept" };
    default:
      return { text: zh ? "✓ 已处理" : "✓ Handled", tone: "kept" };
  }
}

export function labelAdjudicatedBy(adj: AdjudicatedBy | undefined, lang: Language): string {
  const a = adj || "RULE";
  const zh: Record<AdjudicatedBy, string> = {
    RULE: "第1轮·规则",
    LLM: "第2轮·LLM辅助",
    HUMAN: "第3轮·人工确认",
  };
  const en: Record<AdjudicatedBy, string> = {
    RULE: "R1 · Rule",
    LLM: "R2 · LLM Assist",
    HUMAN: "R3 · Human",
  };
  return lang === "zh-CN" ? zh[a] || a : en[a] || a;
}

export function labelPrimaryStatus(st: PrimaryStatus, lang: Language): string {
  const zh: Record<PrimaryStatus, string> = {
    PARSE_ERROR: "解析失败",
    CANCELLED: "已取消",
    UNSUPPORTED: "类型不支持",
    CHECK_FAILED: "检索失败",
    REVIEW: "待复核",
    ERROR: "字段错误",
    UNVERIFIED: "未核实",
    INCOMPLETE: "信息不全",
    UPDATE_AVAILABLE: "建议更新",
    PASS: "通过",
  };
  const en: Record<PrimaryStatus, string> = {
    PARSE_ERROR: "PARSE ERROR",
    CANCELLED: "CANCELLED",
    UNSUPPORTED: "UNSUPPORTED",
    CHECK_FAILED: "CHECK FAILED",
    REVIEW: "REVIEW",
    ERROR: "FIELD ERROR",
    UNVERIFIED: "UNVERIFIED",
    INCOMPLETE: "INCOMPLETE",
    UPDATE_AVAILABLE: "UPDATE AVAIL",
    PASS: "PASS",
  };
  return lang === "zh-CN" ? zh[st] || st : en[st] || st;
}

export function labelExistence(ex: ExistenceStatus, lang: Language): string {
  const zh: Record<ExistenceStatus, string> = {
    CONFIRMED: "已确认",
    INDEX_ONLY: "仅索引支持",
    AMBIGUOUS: "候选歧义",
    NOT_FOUND: "未检出",
    INSUFFICIENT_INPUT: "信息不足",
    CHECK_FAILED: "检查失败",
    NOT_CHECKED: "未检查",
  };
  return lang === "zh-CN" ? zh[ex] || ex : ex;
}

export function labelReviewState(rs: ReviewState, lang: Language): string {
  const zh: Record<ReviewState, string> = {
    NOT_REQUIRED: "无需复核",
    PENDING: "待人工复核",
    ACCEPTED: "已采纳建议",
    KEPT_ORIGINAL: "保留原引用",
    DEFERRED: "已暂缓",
    REJECTED: "已排除",
  };
  return lang === "zh-CN" ? zh[rs] || rs : rs;
}

export function labelFieldStatus(fs: FieldStatus, lang: Language): string {
  const zh: Record<FieldStatus, string> = {
    MATCH: "一致",
    EQUIVALENT: "等价兼容",
    MISSING_CORE: "缺核心项",
    MISSING_OPTIONAL: "建议补充",
    INCORRECT: "与证据不符",
    PARTIAL: "部分截断",
    DISPUTED: "权威冲突",
    UNKNOWN: "来源未知",
    NOT_APPLICABLE: "不适用",
  };
  return lang === "zh-CN" ? zh[fs] || fs : fs;
}

export function labelTag(tag: string, lang: Language): string {
  const zh: Record<string, string> = {
    MISSING_CORE: "核心缺失",
    MISSING_OPTIONAL: "可选补充",
    PARTIAL_FIELD: "作者截断",
    FIELD_ERROR: "字段错误",
    DISPUTED_FIELD: "争议字段",
    FORMAL_VERSION_FOUND: "已找到正式版",
    UPDATE_AVAILABLE: "存在新版",
    AUTO_RESOLVED_CONFLICT: "已自动裁决冲突",
    OPEN_CONFLICT: "未决冲突",
    COVERAGE_LIMITED: "覆盖受限",
    NEEDS_REVIEW: "待复核",
    BASIS_CHANGED: "依据已变化",
    PARSE_ERROR: "语法异常",
    LLM_ASSISTED: "LLM辅助复核",
    DUPLICATE_ENTRY: "重复引用",
  };
  return lang === "zh-CN" ? zh[tag] || tag : tag;
}
