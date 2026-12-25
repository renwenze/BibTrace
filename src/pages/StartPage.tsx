import React, { useState } from "react";
import { Upload, Play, Settings, ShieldCheck, WifiOff, FileText, AlertCircle, Sparkles } from "lucide-react";
import { Language, LlmSettingsView, ProviderStatusView, RunOverview } from "../types";
import { REQUIRED_FIELD_OPTIONS, UI_TEXT } from "../i18n";
import { api } from "../ipc";

interface StartPageProps {
  lang: Language;
  providers: ProviderStatusView[];
  selectedSources: string[];
  setSelectedSources: (s: string[]) => void;
  mode: "recommended" | "custom" | "local_only";
  setMode: (m: "recommended" | "custom" | "local_only") => void;
  useHistoricalCache: boolean;
  setUseHistoricalCache: (v: boolean) => void;
  requiredFields: string[];
  setRequiredFields: (f: string[]) => void;
  llmSettings: LlmSettingsView | null;
  enableLlmAssist: boolean;
  setEnableLlmAssist: (v: boolean) => void;
  importedRun: RunOverview | null;
  setImportedRun: (r: RunOverview | null) => void;
  onRefreshProviders: () => Promise<void>;
  onOpenSettings: (focusProvider?: string) => void;
  onRunStarted: (run: RunOverview) => void;
}

export const StartPage: React.FC<StartPageProps> = ({
  lang,
  providers,
  selectedSources,
  setSelectedSources,
  mode,
  setMode,
  useHistoricalCache,
  setUseHistoricalCache,
  requiredFields,
  setRequiredFields,
  llmSettings,
  enableLlmAssist,
  setEnableLlmAssist,
  importedRun,
  setImportedRun,
  onRefreshProviders,
  onOpenSettings,
  onRunStarted,
}) => {
  const t = UI_TEXT[lang];
  const zh = lang === "zh-CN";
  const [encoding, setEncoding] = useState("UTF-8");
  const [concurrency, setConcurrency] = useState<number>(10);
  const [dragging, setDragging] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const applyPreset = (nextMode: "recommended" | "custom" | "local_only") => {
    setMode(nextMode);
    if (nextMode === "recommended") {
      setSelectedSources(
        providers.filter((p) => p.enabled_by_default).map((p) => p.provider)
      );
    } else if (nextMode === "local_only") {
      setSelectedSources(
        providers.filter((p) => !p.requires_network).map((p) => p.provider)
      );
    }
  };

  const toggleSource = (prov: string) => {
    if (mode === "local_only") {
      const p = providers.find((x) => x.provider === prov);
      if (p?.requires_network) return;
    } else if (mode === "recommended") {
      setMode("custom");
    }
    if (selectedSources.includes(prov)) {
      setSelectedSources(selectedSources.filter((x) => x !== prov));
    } else {
      setSelectedSources([...selectedSources, prov]);
    }
  };

  const handleSaveDefault = async () => {
    await api.saveDefaults(selectedSources);
    await onRefreshProviders();
    setNotice(
      zh
        ? "已保存为默认检索来源配置（不含密钥）。"
        : "Saved current source selection as default (credentials excluded)."
    );
  };

  const handleResetRecommended = async () => {
    const updated = await api.resetDefaults();
    setMode("recommended");
    setSelectedSources(
      updated.filter((p) => p.user_enabled).map((p) => p.provider)
    );
    await onRefreshProviders();
    setNotice(zh ? "已恢复推荐来源配置。" : "Restored recommended source configuration.");
  };

  const handlePickFile = async () => {
    setBusy(true);
    setNotice(null);
    try {
      const ov = await api.pickAndImportBib(encoding, lang);
      if (ov) setImportedRun(ov);
    } catch (e: unknown) {
      setNotice(String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleDrop = async (e: React.DragEvent) => {
    e.preventDefault();
    setDragging(false);
    const file = e.dataTransfer.files?.[0];
    if (!file) return;
    setBusy(true);
    setNotice(null);
    try {
      const text = await file.text();
      const ov = await api.importDroppedBib(file.name, text, encoding, lang);
      setImportedRun(ov);
    } catch (err: unknown) {
      setNotice(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleTrySample = async () => {
    setBusy(true);
    setNotice(null);
    try {
      const ov = await api.importSample(lang);
      setImportedRun(ov);
    } catch (err: unknown) {
      setNotice(String(err));
    } finally {
      setBusy(false);
    }
  };

  const toggleRequiredField = (key: string) => {
    if (requiredFields.includes(key)) {
      setRequiredFields(requiredFields.filter((k) => k !== key));
    } else {
      setRequiredFields([...requiredFields, key]);
    }
  };

  const handleSaveDefaultFields = async () => {
    try {
      await api.saveRequiredFieldsDefault(requiredFields);
      setNotice(
        zh
          ? "已保存当前勾选字段为默认完整性要求。"
          : "Saved current required fields as your default policy."
      );
    } catch (e: unknown) {
      setNotice(String(e));
    }
  };

  const handleStartVerification = async (forceLocalOnly = false) => {
    if (!importedRun) return;
    setBusy(true);
    setNotice(null);
    try {
      const policy = forceLocalOnly ? "local_only" : mode;
      const reqSources = forceLocalOnly
        ? selectedSources.filter((s) => s === "acl_local")
        : selectedSources;
      const started = await api.startRun({
        run_id: importedRun.run_id,
        requested_sources: reqSources,
        fallback_policy: policy,
        use_historical_cache: useHistoricalCache,
        concurrency,
        required_fields: requiredFields,
        enable_llm_assist: !forceLocalOnly && enableLlmAssist && Boolean(llmSettings?.available),
      });
      onRunStarted(started);
    } catch (err: unknown) {
      setNotice(String(err));
    } finally {
      setBusy(false);
    }
  };

  const hasAnyOnlineSelected = providers.some(
    (p) => p.requires_network && p.available && selectedSources.includes(p.provider)
  );

  return (
    <div className="max-w-7xl mx-auto px-6 py-8 space-y-8">
      {notice && (
        <div className="px-4 py-2.5 border border-swiss-ink bg-white text-xs font-mono flex items-center justify-between">
          <span>{notice}</span>
          <button onClick={() => setNotice(null)} className="underline">
            ×
          </button>
        </div>
      )}

      {/* Section 01: Source Configuration (Sec 2.3) */}
      <section className="space-y-4">
        <div className="flex flex-wrap items-end justify-between gap-4 border-b-2 border-swiss-ink pb-3">
          <div>
            <div className="text-[11px] font-mono uppercase tracking-widest text-swiss-muted">
              01 / RETRIEVAL SOURCES & POLICY
            </div>
            <h2 className="text-xl font-bold tracking-tight mt-0.5">
              {zh ? "选择本次核验检索来源" : "Select Verification Sources for This Run"}
            </h2>
          </div>

          <div className="flex flex-wrap items-center gap-2 text-xs font-mono">
            <div className="inline-flex border border-swiss-ink bg-white">
              {(["recommended", "custom", "local_only"] as const).map((m) => (
                <button
                  key={m}
                  onClick={() => applyPreset(m)}
                  className={`px-3 py-1.5 font-semibold transition ${
                    mode === m
                      ? "bg-swiss-ink text-white"
                      : "text-swiss-ink hover:bg-swiss-paper"
                  }`}
                >
                  {m === "recommended"
                    ? t.modeRecommended
                    : m === "custom"
                    ? t.modeCustom
                    : t.modeLocalOnly}
                </button>
              ))}
            </div>
            <button
              onClick={handleSaveDefault}
              className="px-2.5 py-1.5 border border-swiss-border bg-white hover:border-swiss-ink"
            >
              {t.saveAsDefault}
            </button>
            <button
              onClick={handleResetRecommended}
              className="px-2.5 py-1.5 border border-swiss-border bg-white hover:border-swiss-ink"
            >
              {t.resetRecommended}
            </button>
          </div>
        </div>

        {/* Source Cards Grid */}
        <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-3">
          {providers.map((p) => {
            const checked = selectedSources.includes(p.provider);
            const lockedOut =
              (mode === "local_only" && p.requires_network) ||
              (p.requires_key && !p.available);
            return (
              <div
                key={p.provider}
                className={`border p-3.5 flex flex-col justify-between transition bg-white ${
                  checked && !lockedOut
                    ? "border-swiss-ink"
                    : "border-swiss-border opacity-80"
                }`}
              >
                <div className="space-y-2">
                  <div className="flex items-start justify-between gap-2">
                    <label className="flex items-center gap-2 cursor-pointer select-none">
                      <input
                        type="checkbox"
                        checked={checked && !lockedOut}
                        disabled={lockedOut}
                        onChange={() => toggleSource(p.provider)}
                        className="accent-swiss-ink w-4 h-4"
                      />
                      <span className="font-bold text-sm leading-tight">
                        {zh ? p.display_name_zh : p.display_name_en}
                      </span>
                    </label>
                    <span className="px-1.5 py-0.5 text-[10px] font-mono border border-swiss-border shrink-0">
                      {p.access_mode}
                    </span>
                  </div>

                  <p className="text-xs text-swiss-muted leading-relaxed">
                    {zh ? p.purpose_zh : p.purpose_en}
                  </p>
                  <p className="text-[11px] font-mono text-swiss-ink/80">
                    {zh ? p.trigger_condition_zh : p.trigger_condition_en}
                  </p>
                </div>

                <div className="pt-3 mt-3 border-t border-swiss-border flex items-center justify-between text-[11px] font-mono">
                  <div className="flex items-center gap-1.5 truncate">
                    {p.requires_network ? (
                      <span className="text-swiss-muted">
                        {zh ? "需联网" : "Online"}
                      </span>
                    ) : (
                      <span className="text-emerald-700 font-semibold">
                        {zh ? "离线可用" : "Offline"}
                      </span>
                    )}
                    <span>·</span>
                    <span
                      className={
                        p.credential_state === "VALID"
                          ? "text-emerald-700 font-bold"
                          : p.credential_state === "AUTH_FAILED" ||
                            p.credential_state === "DECRYPT_FAILED"
                          ? "text-swiss-vermilion font-bold"
                          : "text-swiss-muted"
                      }
                    >
                      {p.snapshot_version
                        ? `${p.snapshot_version}`
                        : p.key_fingerprint
                        ? p.key_fingerprint
                        : p.credential_state === "ANONYMOUS_AVAILABLE"
                        ? zh
                          ? "免密可用"
                          : "No Key Req"
                        : zh
                        ? "需配 Key"
                        : "Key Req"}
                    </span>
                  </div>
                  {(p.requires_key ||
                    p.provider === "openalex" ||
                    p.provider === "semantic_scholar" ||
                    p.provider === "crossref" ||
                    p.provider === "acl_local") && (
                    <button
                      onClick={() => onOpenSettings(p.provider)}
                      className="underline hover:text-swiss-vermilion shrink-0 inline-flex items-center gap-0.5"
                    >
                      <Settings className="w-3 h-3" />
                      {t.configureKey}
                    </button>
                  )}
                </div>
              </div>
            );
          })}
        </div>

        <div className="flex flex-wrap items-center justify-between gap-3 text-xs font-mono pt-1">
          <label className="inline-flex items-center gap-2 cursor-pointer">
            <input
              type="checkbox"
              checked={useHistoricalCache}
              onChange={(e) => setUseHistoricalCache(e.target.checked)}
              className="accent-swiss-ink"
            />
            <span>{t.useCacheToggle}</span>
          </label>
          {!hasAnyOnlineSelected && mode !== "local_only" && (
            <div className="text-swiss-vermilion flex items-center gap-2">
              <WifiOff className="w-3.5 h-3.5" />
              <span>
                {zh
                  ? "当前未勾选任何可用在线源：可点击“仅本地继续”或前往“配置凭据”"
                  : "No online providers enabled: continue local-only or configure providers."}
              </span>
            </div>
          )}
        </div>
      </section>

      {/* Section 02: Required Completeness Fields & Opt-In Round 2 Edge-Case LLM */}
      <section className="space-y-4">
        <div className="flex flex-wrap items-end justify-between gap-4 border-b-2 border-swiss-ink pb-3">
          <div>
            <div className="text-[11px] font-mono uppercase tracking-widest text-swiss-muted">
              02 / COMPLETENESS POLICY & ROUND-2 LLM ARBITER
            </div>
            <h2 className="text-xl font-bold tracking-tight mt-0.5">
              {zh
                ? "指定要求完整的必填字段与第二轮边界复核"
                : "Required Fields Policy & Round-2 Edge-Case LLM"}
            </h2>
          </div>

          <div className="flex flex-wrap items-center gap-2 text-xs font-mono">
            <button
              onClick={() => setRequiredFields(["title", "author", "year", "venue"])}
              className="px-2.5 py-1 border border-swiss-border bg-white hover:border-swiss-ink"
            >
              {zh ? "基础四项 (默认)" : "Basic 4 (Default)"}
            </button>
            <button
              onClick={() =>
                setRequiredFields(["title", "author", "year", "venue", "doi", "pages"])
              }
              className="px-2.5 py-1 border border-swiss-border bg-white hover:border-swiss-ink"
            >
              {zh ? "严格投稿 (+DOI/页码)" : "Strict (+DOI/Pages)"}
            </button>
            <button
              onClick={handleSaveDefaultFields}
              className="px-2.5 py-1 border border-swiss-ink bg-white hover:bg-swiss-paper font-semibold"
            >
              {zh ? "存为默认必填项" : "Save Required Default"}
            </button>
          </div>
        </div>

        <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
          {/* Required Fields Selector */}
          <div className="lg:col-span-2 border border-swiss-ink bg-white p-4 space-y-3">
            <div className="flex items-center justify-between">
              <div className="text-xs font-mono font-bold uppercase">
                {zh
                  ? "勾选本次要求完整的字段（未勾选项若缺省不算错误，已填写项仍正常核验准确性）"
                  : "Check required fields (unchecked missing fields are NOT penalized; filled fields are still verified)"}
              </div>
            </div>
            <div className="grid grid-cols-2 sm:grid-cols-5 gap-2">
              {REQUIRED_FIELD_OPTIONS.map((opt) => {
                const active = requiredFields.includes(opt.key);
                return (
                  <label
                    key={opt.key}
                    className={`px-2.5 py-2 border text-xs font-mono flex items-center gap-2 cursor-pointer select-none transition ${
                      active
                        ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                        : "border-swiss-border bg-swiss-paper text-swiss-ink hover:border-swiss-ink"
                    }`}
                  >
                    <input
                      type="checkbox"
                      checked={active}
                      onChange={() => toggleRequiredField(opt.key)}
                      className="accent-swiss-vermilion w-3.5 h-3.5"
                    />
                    <span className="truncate">{zh ? opt.zh : opt.en}</span>
                  </label>
                );
              })}
            </div>
          </div>

          {/* Round-2 Opt-In Edge-Case LLM Toggle */}
          <div className="border border-swiss-ink bg-white p-4 flex flex-col justify-between space-y-3">
            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <label className="flex items-center gap-2 cursor-pointer select-none">
                  <input
                    type="checkbox"
                    checked={enableLlmAssist && Boolean(llmSettings?.available) && mode !== "local_only"}
                    disabled={!llmSettings?.available || mode === "local_only"}
                    onChange={(e) => setEnableLlmAssist(e.target.checked)}
                    className="accent-swiss-ink w-4 h-4"
                  />
                  <span className="font-bold text-sm inline-flex items-center gap-1.5">
                    <Sparkles className="w-3.5 h-3.5 text-swiss-vermilion" />
                    {zh ? "第 2 轮：未通过条目 LLM 终审" : "Round-2 LLM Final Arbiter"}
                  </span>
                </label>
                <span className="px-1.5 py-0.5 text-[10px] font-mono border border-swiss-border">
                  {zh ? "全量兜底" : "FALLBACK"}
                </span>
              </div>
              <p className="text-xs text-swiss-muted leading-relaxed">
                {zh
                  ? "规则优先、全量兜底：第 1 轮确定性规则已通过条目 0 调用；所有第 1 轮未通过条目均自动由 LLM 结合权威检索证据做终审裁定，给出明确结论，绝不编造文献。"
                  : "Rule-first, full fallback: 0 calls when Round-1 rules pass; ALL non-passing entries are adjudicated by LLM over retrieved database evidence for a definitive verdict."}
              </p>
            </div>

            <div className="pt-2.5 border-t border-swiss-border flex items-center justify-between text-[11px] font-mono">
              <span className={llmSettings?.available ? "text-emerald-700 font-bold truncate" : "text-swiss-muted truncate"}>
                {llmSettings?.available
                  ? `${llmSettings.model}`
                  : zh
                  ? "未配置接口（默认纯规则运行）"
                  : "Not configured (Pure rules)"}
              </span>
              <button
                onClick={() => onOpenSettings("llm_assist")}
                className="underline hover:text-swiss-vermilion shrink-0 inline-flex items-center gap-0.5"
              >
                <Settings className="w-3 h-3" />
                {zh ? "配置大模型" : "Setup LLM"}
              </button>
            </div>
          </div>
        </div>
      </section>

      {/* Section 03: .bib File Import & Immediate Local Conservation Overview (Sec 1.1 & Sec 3) */}
      <section className="space-y-4">
        <div className="flex flex-wrap items-end justify-between gap-4 border-b-2 border-swiss-ink pb-3">
          <div>
            <div className="text-[11px] font-mono uppercase tracking-widest text-swiss-muted">
              03 / READ-ONLY BIBTEX INGESTION
            </div>
            <h2 className="text-xl font-bold tracking-tight mt-0.5">
              {zh ? "导入 .bib 参考文献文件" : "Import LaTeX .bib Bibliography"}
            </h2>
          </div>

          <div className="flex items-center gap-2 text-xs font-mono">
            <span className="text-swiss-muted">
              {zh ? "文本编码:" : "Encoding:"}
            </span>
            <select
              value={encoding}
              onChange={(e) => setEncoding(e.target.value)}
              className="px-2 py-1 border border-swiss-ink bg-white"
            >
              <option value="UTF-8">UTF-8 (Default)</option>
              <option value="AUTO">Auto Fallback</option>
              <option value="GB18030">GB18030 (简体中文)</option>
              <option value="windows-1252">Windows-1252 (Western)</option>
            </select>
            <button
              disabled={busy}
              onClick={handleTrySample}
              className="px-3 py-1 border border-swiss-ink bg-white hover:bg-swiss-ink hover:text-white transition"
            >
              {t.trySampleBtn}
            </button>
          </div>
        </div>

        <div
          onDragOver={(e) => {
            e.preventDefault();
            setDragging(true);
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={handleDrop}
          onClick={handlePickFile}
          className={`border-2 border-dashed p-8 text-center cursor-pointer transition bg-white ${
            dragging
              ? "border-swiss-vermilion bg-rose-50/30"
              : "border-swiss-ink hover:bg-swiss-paper"
          }`}
        >
          <Upload className="w-7 h-7 mx-auto mb-2 text-swiss-ink" />
          <div className="text-sm font-bold">{t.dropBibTitle}</div>
          <div className="text-xs font-mono text-swiss-muted mt-1">
            {t.dropBibHint}
          </div>
        </div>

        {/* Immediate Local Parse Result Card before sending any network traffic */}
        {importedRun && (
          <div className="border-2 border-swiss-ink bg-white p-5 space-y-4">
            {importedRun.is_sample && (
              <div className="px-3 py-1.5 bg-amber-50 border border-amber-500 text-amber-900 text-xs font-mono font-bold">
                {t.sampleBanner}
              </div>
            )}

            <div className="flex flex-wrap items-center justify-between gap-4">
              <div>
                <div className="text-xs font-mono text-swiss-muted">
                  {t.parseSummaryTitle}
                </div>
                <div className="text-lg font-bold font-mono flex items-center gap-2 mt-0.5">
                  <FileText className="w-4 h-4" />
                  <span>{importedRun.file_name}</span>
                  <span className="text-xs font-normal text-swiss-muted">
                    ({importedRun.file_encoding} · SHA-256:{" "}
                    {importedRun.file_sha256.slice(0, 12)}…)
                  </span>
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-2.5">
                <div className="flex items-center gap-1.5 text-xs font-mono border border-swiss-ink px-2.5 py-1.5 bg-swiss-paper">
                  <span className="text-swiss-muted">
                    {zh ? "并发速度:" : "Concurrency:"}
                  </span>
                  <select
                    value={concurrency}
                    onChange={(e) => setConcurrency(Number(e.target.value))}
                    className="bg-transparent font-bold text-swiss-ink outline-none cursor-pointer"
                  >
                    <option value={4}>
                      {zh ? "4 路 (稳健)" : "4x (Conservative)"}
                    </option>
                    <option value={10}>
                      {zh ? "10 路 (推荐高速)" : "10x (Fast · Recommended)"}
                    </option>
                    <option value={16}>
                      {zh ? "16 路 (极速)" : "16x (Turbo)"}
                    </option>
                  </select>
                </div>
                {!hasAnyOnlineSelected && mode !== "local_only" && (
                  <button
                    disabled={busy}
                    onClick={() => handleStartVerification(true)}
                    className="px-4 py-2.5 text-xs font-mono font-bold border border-swiss-ink bg-white hover:bg-swiss-paper"
                  >
                    {t.localContinueBtn}
                  </button>
                )}
                <button
                  disabled={busy}
                  onClick={() => handleStartVerification(false)}
                  className="px-6 py-2.5 text-sm font-mono font-bold bg-swiss-vermilion text-white hover:bg-swiss-ink transition inline-flex items-center gap-2"
                >
                  <Play className="w-4 h-4 fill-current" />
                  {t.startVerifyBtn}
                </button>
              </div>
            </div>

            {/* Conservation Counter Grid (Sec 3 Example: Scanned = Directives + Total; Total = Papers + Other + ParseFailed) */}
            <div className="grid grid-cols-2 sm:grid-cols-7 border border-swiss-ink divide-y sm:divide-y-0 sm:divide-x divide-swiss-border font-mono">
              <div className="p-3">
                <div className="text-[10px] text-swiss-muted uppercase">
                  {zh ? "扫描顶层块" : "SCANNED"}
                </div>
                <div className="text-xl font-bold mt-0.5">
                  {importedRun.counts.scanned_blocks}
                </div>
              </div>
              <div className="p-3">
                <div className="text-[10px] text-swiss-muted uppercase">
                  {zh ? "指令 (@string等)" : "DIRECTIVES"}
                </div>
                <div className="text-xl font-bold mt-0.5">
                  {importedRun.counts.directive_count}
                </div>
              </div>
              <div className="p-3 bg-swiss-paper">
                <div className="text-[10px] text-swiss-ink font-bold uppercase">
                  {zh ? "导入文献分母 N" : "TOTAL ENTRIES (N)"}
                </div>
                <div className="text-xl font-extrabold mt-0.5">
                  {importedRun.counts.total}
                </div>
              </div>
              <div className="p-3">
                <div className="text-[10px] text-swiss-muted uppercase">
                  {zh ? "识别论文" : "PAPERS"}
                </div>
                <div className="text-xl font-bold mt-0.5">
                  {importedRun.counts.paper_count}
                </div>
              </div>
              <div className="p-3">
                <div className="text-[10px] text-swiss-muted uppercase">
                  {zh ? "其他资源" : "OTHER"}
                </div>
                <div className="text-xl font-bold mt-0.5">
                  {importedRun.counts.other_resource_count}
                </div>
              </div>
              <div className="p-3">
                <div className="text-[10px] text-swiss-muted uppercase">
                  {zh ? "解析异常片段" : "PARSE ERRORS"}
                </div>
                <div
                  className={`text-xl font-bold mt-0.5 ${
                    importedRun.counts.parse_error_count > 0
                      ? "text-swiss-vermilion"
                      : ""
                  }`}
                >
                  {importedRun.counts.parse_error_count}
                </div>
              </div>
              <div className="p-3">
                <div className="text-[10px] text-swiss-muted uppercase">
                  {zh ? "重复 BibKey 组" : "DUP BIBKEYS"}
                </div>
                <div
                  className={`text-xl font-bold mt-0.5 ${
                    importedRun.counts.duplicate_key_count > 0
                      ? "text-amber-600"
                      : ""
                  }`}
                >
                  {importedRun.counts.duplicate_key_count}
                </div>
              </div>
            </div>

            {importedRun.warnings.length > 0 && (
              <details className="border border-swiss-vermilion bg-rose-50/40 p-2.5 text-xs font-mono">
                <summary className="cursor-pointer font-bold text-swiss-vermilion flex items-center gap-1.5">
                  <AlertCircle className="w-3.5 h-3.5" />
                  {zh
                    ? `展开解析告警与未解析行段 (${importedRun.warnings.length})`
                    : `Expand Parse Warnings & Unparsed Line Spans (${importedRun.warnings.length})`}
                </summary>
                <ul className="mt-2 space-y-1 list-disc list-inside">
                  {importedRun.warnings.map((w, i) => (
                    <li key={i}>{w}</li>
                  ))}
                </ul>
              </details>
            )}

            <div className="text-[11px] font-mono text-swiss-muted flex items-center gap-2">
              <ShieldCheck className="w-3.5 h-3.5 text-swiss-ink" />
              <span>
                {zh
                  ? `即将启用的外部服务: ${
                      selectedSources
                        .filter((s) => mode !== "local_only" || s === "acl_local")
                        .join(", ") || "无（纯本地解析与查重）"
                    } · 仅发送必要题名、标识符与作者，不上传完整文件或私有注释。`
                  : `Enabled sources for this run: ${
                      selectedSources
                        .filter((s) => mode !== "local_only" || s === "acl_local")
                        .join(", ") || "None (Local parse & dedup only)"
                    } · Only titles, IDs, and authors are queried.`}
              </span>
            </div>
          </div>
        )}
      </section>
    </div>
  );
};
