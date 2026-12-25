import React, { useState } from "react";
import { X, ExternalLink, Check, RotateCcw, Clock, AlertTriangle } from "lucide-react";
import { EntryVerificationResult, Language } from "../types";
import {
  UI_TEXT,
  labelAdjudicatedBy,
  labelEntryOutcomeBadge,
  labelExistence,
  labelFieldStatus,
  labelPrimaryStatus,
  labelReviewState,
} from "../i18n";
import { api } from "../ipc";

interface EntryDrawerProps {
  entry: EntryVerificationResult;
  lang: Language;
  currentRevision: number;
  onClose: () => void;
  onDecisionApplied: () => void;
}

const stripOuterBracesDisplay = (raw?: string | null): string => {
  if (!raw) return "—";
  let s = raw.trim();
  while (s.length >= 2 && s.startsWith("{") && s.endsWith("}")) {
    const inner = s.slice(1, -1);
    let depth = 0;
    let balanced = true;
    for (const ch of inner) {
      if (ch === "{") depth += 1;
      else if (ch === "}") {
        depth -= 1;
        if (depth < 0) {
          balanced = false;
          break;
        }
      }
    }
    if (balanced && depth === 0) s = inner.trim();
    else break;
  }
  return s || "—";
};

export const EntryDrawer: React.FC<EntryDrawerProps> = ({
  entry,
  lang,
  currentRevision,
  onClose,
  onDecisionApplied,
}) => {
  const t = UI_TEXT[lang];
  const zh = lang === "zh-CN";
  const [showMatchingFields, setShowMatchingFields] = useState(false);
  const [highlightEvId, setHighlightEvId] = useState<string | null>(null);
  const [rationale, setRationale] = useState("");
  const [busy, setBusy] = useState(false);
  const [errMsg, setErrMsg] = useState<string | null>(null);
  const [forceShowActions, setForceShowActions] = useState(false);

  const locateEvidence = (
    rawEvId?: string | null,
    fallbackVersionId?: string | null
  ) => {
    let resolvedId =
      rawEvId && entry.evidence.some((ev) => ev.evidence_id === rawEvId)
        ? rawEvId
        : null;
    if (!resolvedId && fallbackVersionId) {
      const ver = entry.versions.find((v) => v.version_id === fallbackVersionId);
      const candEv = ver?.evidence_ids.find((id) =>
        entry.evidence.some((ev) => ev.evidence_id === id)
      );
      if (candEv) resolvedId = candEv;
    }
    if (!resolvedId && rawEvId) {
      // Partial suffix match fallback
      const tail = rawEvId.split(":").slice(-2).join(":");
      const found = entry.evidence.find((ev) => ev.evidence_id.endsWith(tail));
      if (found) resolvedId = found.evidence_id;
    }
    if (!resolvedId && entry.evidence.length > 0) {
      resolvedId = entry.evidence[0].evidence_id;
    }

    setHighlightEvId(resolvedId);
    requestAnimationFrame(() => {
      const targetEl =
        (resolvedId
          ? document.getElementById(`ev-card-${resolvedId}`)
          : null) || document.getElementById("drawer-evidence-section");
      targetEl?.scrollIntoView({ behavior: "smooth", block: "center" });
    });
  };

  // Primary version pointers agree when CITED === FORMAL === PREFERRED
  // (e.g. Nature 2008 paper `nature06958` where `LATEST` happens to note a 2009 1-page erratum `nature07850`,
  //  while machine recommendation `PREFERRED` already equals `CITED` — zero version choice is needed!).
  const citedMatchesRecommended =
    Boolean(entry.cited_version_id) &&
    (!entry.formal_version_id ||
      entry.formal_version_id === entry.cited_version_id) &&
    (!entry.preferred_version_id ||
      entry.preferred_version_id === entry.cited_version_id);

  const hasVersionChoiceOrAmbiguity =
    !citedMatchesRecommended ||
    entry.must_disambiguate ||
    entry.conflicts.some(
      (c) =>
        c.field === "publication_version" ||
        c.field === "identity" ||
        c.field === "arxiv_version" ||
        c.type === "FORMAL_VERSION_FOUND" ||
        c.type === "EXTENDED_VERSION_FOUND" ||
        c.type === "NEWER_PREPRINT_AFTER_FORMAL" ||
        c.type === "CANDIDATE_AMBIGUITY" ||
        c.type === "IDENTIFIER_MISMATCH"
    );

  const collapseSingleVersion =
    citedMatchesRecommended && !hasVersionChoiceOrAmbiguity;

  const isFieldOnlyReview =
    collapseSingleVersion && entry.review_state !== "NOT_REQUIRED";

  const showActionFooter =
    entry.review_state !== "NOT_REQUIRED" ||
    Boolean(entry.human_choice_id) ||
    forceShowActions;

  const problemFields = entry.fields.filter(
    (f) => f.status !== "MATCH" && f.status !== "EQUIVALENT"
  );
  const okFields = entry.fields.filter(
    (f) => f.status === "MATCH" || f.status === "EQUIVALENT"
  );
  const displayedFields =
    showMatchingFields || problemFields.length === 0
      ? entry.fields
      : problemFields;

  const submitDecision = async (
    action: string,
    conflictId?: string | null,
    selectedValue?: string | null
  ) => {
    setBusy(true);
    setErrMsg(null);
    try {
      await api.recordDecision({
        run_id: entry.entry_id.split(":")[0],
        expected_revision: currentRevision,
        target_type: conflictId ? "CONFLICT" : "ENTRY",
        target_id: conflictId || entry.entry_id,
        entry_id: entry.entry_id,
        conflict_id: conflictId ?? null,
        action,
        selected_value: selectedValue ?? null,
        rationale: rationale.trim() || null,
      });
      setRationale("");
      onDecisionApplied();
    } catch (e: unknown) {
      setErrMsg(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-y-0 right-0 w-full max-w-4xl bg-white border-l-2 border-swiss-ink shadow-2xl z-40 flex flex-col">
      {/* Top Bar */}
      <div className="px-6 py-4 border-b border-swiss-ink flex items-center justify-between bg-swiss-paper">
        <div className="min-w-0">
          <div className="flex items-center gap-3 text-xs font-mono uppercase tracking-wider text-swiss-muted">
            <span className="font-bold text-swiss-ink">#{entry.ordinal}</span>
            <span>@{entry.raw_entry_type}</span>
            <span>
              L{entry.start_line}–L{entry.end_line}
            </span>
            <span>·</span>
            <span>{labelExistence(entry.existence, lang)}</span>
            {entry.basis_changed && (
              <span className="bg-swiss-vermilion text-white px-1.5 py-0.5 font-bold">
                {zh ? "依据已变化" : "EVIDENCE CHANGED"}
              </span>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-2 mt-1">
            <h2 className="text-lg font-mono font-bold tracking-tight truncate mr-1">
              {entry.bibkey}
            </h2>
            <span
              className={`px-2 py-0.5 text-xs font-mono font-bold border whitespace-nowrap ${
                entry.eval_bucket === "PASS"
                  ? "border-emerald-700 bg-emerald-700 text-white"
                  : entry.eval_bucket === "FIELD_ISSUE" ||
                    entry.eval_bucket === "NOT_FOUND"
                  ? "border-swiss-vermilion bg-swiss-vermilion text-white"
                  : entry.eval_bucket === "VERSION_OR_DUPLICATE"
                  ? "border-swiss-klein bg-swiss-klein text-white"
                  : "border-swiss-ink bg-swiss-ink text-white"
              }`}
            >
              {labelEntryOutcomeBadge(entry, lang)}
            </span>
            <span className="px-2 py-0.5 text-[11px] font-mono border border-swiss-ink bg-white">
              {labelAdjudicatedBy(entry.adjudicated_by, lang)}
            </span>
            <span className="px-2 py-0.5 text-[11px] font-mono border border-swiss-border text-swiss-muted">
              {labelPrimaryStatus(entry.primary_status, lang)} ·{" "}
              {labelReviewState(entry.review_state, lang)}
            </span>
          </div>
        </div>
        <button
          onClick={onClose}
          className="p-2 border border-swiss-ink hover:bg-swiss-ink hover:text-white transition"
          aria-label="Close"
        >
          <X className="w-4 h-4" />
        </button>
      </div>

      {/* Scrollable Content */}
      <div className="flex-1 overflow-y-auto p-6 space-y-6">
        {errMsg && (
          <div className="p-3 border border-swiss-vermilion bg-rose-50 text-xs font-mono text-rose-900 flex items-center gap-2">
            <AlertTriangle className="w-4 h-4 shrink-0" />
            <span>{errMsg}</span>
          </div>
        )}

        {/* 1. Smart Version Strip: Collapsed whenever all version pointers point to the same single edition */}
        {collapseSingleVersion ? (
          <section className="space-y-2">
            <div className="border border-swiss-ink bg-swiss-paper px-4 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs font-mono">
              <div>
                <span className="text-[10px] uppercase text-swiss-muted mr-2">
                  {zh ? "已核实唯一版本 / VERIFIED SINGLE EDITION:" : "VERIFIED SINGLE EDITION:"}
                </span>
                <span className="font-bold text-swiss-ink">
                  {entry.cited_version_id}
                </span>
              </div>
              <div className="flex items-center gap-3 text-[11px] text-swiss-muted">
                <span>
                  {entry.latest_version_id &&
                  entry.latest_version_id !== entry.cited_version_id
                    ? zh
                      ? `所引即正式推荐版（另有后续勘误/关联记录 ${entry.latest_version_id}）`
                      : `Cited is recommended formal edition (later note: ${entry.latest_version_id})`
                    : zh
                    ? "各维度版本一致 · 无需选择版本"
                    : "Single unambiguous edition · No version choice needed"}
                </span>
                {!showActionFooter && (
                  <button
                    onClick={() => setForceShowActions(true)}
                    className="underline hover:text-swiss-ink"
                  >
                    {zh ? "手动覆盖…" : "Override…"}
                  </button>
                )}
              </div>
            </div>

            {(entry.review_state === "PENDING" ||
              entry.tags.includes("DUPLICATE_ENTRY")) && (
              <div className="border border-amber-600 bg-amber-50/70 px-4 py-2 text-xs font-mono text-amber-950 flex flex-wrap items-center justify-between gap-2">
                <span>
                  <strong>
                    {entry.tags.includes("DUPLICATE_ENTRY") &&
                    entry.review_state !== "PENDING"
                      ? zh
                        ? "重复引用提示："
                        : "Duplicate Citation: "
                      : zh
                      ? "待人工核对原因："
                      : "Review Trigger: "}
                  </strong>
                  {entry.incorrect_fields.length > 0
                    ? zh
                      ? `下方字段存在差异 (${entry.incorrect_fields.join(", ")})，请核对修正或确认保留原记录`
                      : `Field discrepancy in (${entry.incorrect_fields.join(", ")}); please review below`
                    : entry.disputed_fields.length > 0
                    ? zh
                      ? `多个权威来源在字段 (${entry.disputed_fields.join(", ")}) 上记录不一致`
                      : `Multi-source disagreement on (${entry.disputed_fields.join(", ")})`
                    : entry.recommended_actions[0] ||
                      (zh ? "存在元数据核对提示，请确认下方字段表" : "Metadata note requires confirmation")}
                </span>
              </div>
            )}
          </section>
        ) : (
          <section className="grid grid-cols-1 md:grid-cols-5 border border-swiss-ink divide-y md:divide-y-0 md:divide-x divide-swiss-border text-xs font-mono">
            <div className="p-2.5">
              <div className="text-[10px] uppercase text-swiss-muted">
                {zh ? "所引版本 / CITED" : "CITED VERSION"}
              </div>
              <div className="font-bold mt-0.5 break-all">
                {entry.cited_version_id || "—"}
              </div>
            </div>
            <div className="p-2.5">
              <div className="text-[10px] uppercase text-swiss-muted">
                {zh ? "正式出版 / FORMAL" : "FORMAL EDITION"}
              </div>
              <div className="font-bold mt-0.5 break-all">
                {entry.formal_version_id || "—"}
              </div>
            </div>
            <div className="p-2.5">
              <div className="text-[10px] uppercase text-swiss-muted">
                {zh ? "最新公开 / LATEST" : "LATEST PUBLIC"}
              </div>
              <div className="font-bold mt-0.5 break-all">
                {entry.latest_version_id || "—"}
              </div>
            </div>
            <div className="p-2.5">
              <div className="text-[10px] uppercase text-swiss-muted">
                {zh ? "机器推荐 / PREFERRED" : "RECOMMENDED"}
              </div>
              <div className="font-bold mt-0.5 text-swiss-klein break-all">
                {entry.preferred_version_id || "—"}
              </div>
            </div>
            <div className="p-2.5 bg-swiss-paper">
              <div className="text-[10px] uppercase text-swiss-muted">
                {zh ? "人工选择 / HUMAN" : "HUMAN CHOICE"}
              </div>
              <div
                className={`font-bold mt-0.5 break-all ${
                  entry.human_choice_id
                    ? "text-emerald-700"
                    : entry.review_state === "NOT_REQUIRED"
                    ? "text-swiss-muted font-normal"
                    : "text-swiss-vermilion"
                }`}
              >
                {entry.human_choice_id
                  ? entry.human_choice_id
                  : entry.review_state === "NOT_REQUIRED"
                  ? zh
                    ? "无需选择"
                    : "Not Required"
                  : zh
                  ? "待人工选择"
                  : "Pending Choice"}
              </div>
            </div>
          </section>
        )}

        {/* Raw BibTeX Collapsible */}
        <details className="border border-swiss-border bg-swiss-paper">
          <summary className="px-3 py-2 text-xs font-mono font-semibold cursor-pointer select-none">
            {zh
              ? `查看原始只读 BibTeX 片段 (行 ${entry.start_line}–${entry.end_line})`
              : `View Original Read-Only BibTeX (Lines ${entry.start_line}–${entry.end_line})`}
          </summary>
          <pre className="p-3 text-xs font-mono overflow-x-auto border-t border-swiss-border bg-white whitespace-pre-wrap break-all">
            {entry.raw_bibtex}
          </pre>
        </details>

        {/* 2. Fixed 6-Column Field Comparison Table (Sec 7.2.2) */}
        <section>
          <div className="flex items-center justify-between mb-2">
            <h3 className="text-xs font-mono font-bold uppercase tracking-wider">
              {zh ? "01 / 逐字段证据对照表" : "01 / 6-COLUMN FIELD VERIFICATION"}
            </h3>
            {problemFields.length > 0 && okFields.length > 0 && (
              <button
                onClick={() => setShowMatchingFields(!showMatchingFields)}
                className="text-xs font-mono underline text-swiss-muted hover:text-swiss-ink"
              >
                {showMatchingFields
                  ? zh
                    ? `仅显示差异字段 (${problemFields.length})`
                    : `Show Issues Only (${problemFields.length})`
                  : zh
                  ? `展开全部一致字段 (+${okFields.length})`
                  : `Expand Matching Fields (+${okFields.length})`}
              </button>
            )}
          </div>

          <div className="border border-swiss-ink overflow-x-auto">
            <table className="w-full text-xs border-collapse">
              <thead>
                <tr className="bg-swiss-paper border-b border-swiss-ink font-mono text-[11px] whitespace-nowrap">
                  <th className="p-2 text-left border-r border-swiss-border w-20">
                    {zh ? "字段" : "Field"}
                  </th>
                  <th className="p-2 text-left border-r border-swiss-border min-w-[150px]">
                    {zh ? "输入值" : "Input"}
                  </th>
                  <th className="p-2 text-left border-r border-swiss-border min-w-[150px]">
                    {zh ? "所引版本核验值" : "Cited Ref"}
                  </th>
                  <th className="p-2 text-left border-r border-swiss-border min-w-[140px]">
                    {zh ? "推荐版值" : "Preferred"}
                  </th>
                  <th className="p-2 text-left border-r border-swiss-border w-24">
                    {zh ? "结论" : "Verdict"}
                  </th>
                  <th className="p-2 text-left w-44">
                    {zh ? "证据与理由" : "Evidence"}
                  </th>
                </tr>
              </thead>
              <tbody className="divide-y divide-swiss-border">
                {displayedFields.map((f) => {
                  const isBad =
                    f.status === "INCORRECT" ||
                    f.status === "MISSING_CORE" ||
                    f.status === "DISPUTED";
                  return (
                    <tr
                      key={f.field}
                      className={isBad ? "bg-rose-50/50" : "bg-white"}
                    >
                      <td className="p-2 font-mono font-bold border-r border-swiss-border">
                        {f.field}
                      </td>
                      <td className="p-2 border-r border-swiss-border break-words">
                        {stripOuterBracesDisplay(f.raw)}
                        {f.author_diffs.length > 0 && (
                          <div className="mt-1.5 flex flex-wrap gap-1">
                            {f.author_diffs.map((ad) => (
                              <span
                                key={ad.position}
                                className={`px-1 py-0.5 text-[10px] font-mono border ${
                                  ad.diff_kind === "MATCH" ||
                                  ad.diff_kind === "EQUIVALENT" ||
                                  ad.diff_kind === "INITIAL_COMPATIBLE" ||
                                  ad.diff_kind === "TRUNCATED_ET_AL"
                                    ? "border-swiss-border text-swiss-muted bg-swiss-paper/60"
                                    : "border-swiss-vermilion text-swiss-vermilion font-bold"
                                }`}
                              >
                                #{ad.position}{" "}
                                {ad.input_author || "∅"} ({ad.diff_kind})
                              </span>
                            ))}
                          </div>
                        )}
                      </td>
                      <td className="p-2 border-r border-swiss-border break-words">
                        {f.reference_value ?? "—"}
                      </td>
                      <td className="p-2 border-r border-swiss-border break-words text-swiss-klein">
                        {f.preferred_value ?? "—"}
                      </td>
                      <td
                        className={`p-2 font-mono border-r border-swiss-border ${
                          isBad ? "text-swiss-vermilion font-bold" : ""
                        }`}
                      >
                        {labelFieldStatus(f.status, lang)}
                      </td>
                      <td className="p-2 text-[11px]">
                        <div>{f.reason}</div>
                        <div className="mt-1 flex flex-wrap gap-1">
                          {f.evidence_ids.map((eid) => (
                            <button
                              key={eid}
                              onClick={() => locateEvidence(eid)}
                              className="font-mono text-[10px] underline text-swiss-klein hover:text-swiss-vermilion"
                            >
                              [{eid.split(":").slice(-2).join(":")}]
                            </button>
                          ))}
                        </div>
                      </td>
                    </tr>
                  );
                })}
                {entry.parse_errors.map((pe, idx) => (
                  <tr key={idx} className="bg-rose-50">
                    <td
                      colSpan={6}
                      className="p-2 font-mono text-swiss-vermilion"
                    >
                      {pe}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>

        {/* 3. Versions & Conflicts Side-by-Side Adjudication (Sec 7.2.3) */}
        {(entry.conflicts.length > 0 || entry.versions.length > 0) && (
          <section className="space-y-3">
            <h3 className="text-xs font-mono font-bold uppercase tracking-wider">
              {zh
                ? "02 / 版本关系与冲突裁决"
                : "02 / VERSION LINEAGE & CONFLICTS"}
            </h3>

            {entry.conflicts.map((c) => (
              <div
                key={c.conflict_id}
                className="border border-swiss-ink p-3 bg-swiss-paper space-y-2"
              >
                <div className="flex flex-wrap items-center justify-between gap-2 text-xs font-mono">
                  <div>
                    <span className="font-bold text-swiss-vermilion">
                      {c.type}
                    </span>{" "}
                    · {zh ? "字段" : "Field"}: <code>{c.field}</code> ·{" "}
                    {zh ? "规则" : "Rule"}: <code>{c.rule_id}</code>
                  </div>
                  <span className="px-2 py-0.5 border border-swiss-ink bg-white font-bold">
                    {c.state} ·{" "}
                    {c.selected_value || (zh ? "未决留空 (NULL)" : "NULL")}
                  </span>
                </div>
                <p className="text-xs text-swiss-ink">{c.reason}</p>
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                  {c.alternatives.map((alt, idx) => (
                    <div
                      key={idx}
                      className="p-2.5 bg-white border border-swiss-border flex flex-col justify-between gap-2 text-xs"
                    >
                      <div>
                        <div className="text-[10px] font-mono text-swiss-muted">
                          {alt.label || alt.version_id || "Alternative"}
                        </div>
                        <div className="font-mono font-bold mt-0.5 break-words">
                          {alt.value}
                        </div>
                      </div>
                      <div className="flex items-center justify-between pt-1 border-t border-swiss-border">
                        <button
                          onClick={() =>
                            locateEvidence(alt.evidence_id, alt.version_id)
                          }
                          className="text-[10px] font-mono underline text-swiss-klein hover:text-swiss-vermilion"
                        >
                          {zh ? "定位证据 ↓" : "Locate Evidence ↓"}
                        </button>
                        <button
                          disabled={busy}
                          onClick={() =>
                            submitDecision(
                              "SELECT_VALUE",
                              c.conflict_id,
                              alt.version_id || alt.value
                            )
                          }
                          className="px-2 py-0.5 text-[11px] font-mono border border-swiss-ink hover:bg-swiss-ink hover:text-white transition"
                        >
                          {zh ? "人工采信此项" : "Select This"}
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            ))}

            {entry.versions.length > 0 && (
              <div className="border border-swiss-border divide-y divide-swiss-border bg-white text-xs">
                {entry.versions.map((v) => (
                  <div
                    key={v.version_id}
                    className="p-2.5 flex flex-wrap items-center justify-between gap-2"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2 font-mono">
                        <span className="font-bold">{v.version_id}</span>
                        <span className="px-1.5 py-0.2 border border-swiss-border text-[10px]">
                          {v.version_type}
                        </span>
                        {v.track && (
                          <span className="px-1.5 py-0.2 bg-swiss-paper border border-swiss-border text-[10px]">
                            Track: {v.track}
                          </span>
                        )}
                        {entry.formal_version_id === v.version_id && (
                          <span className="px-1.5 py-0.2 bg-swiss-ink text-white text-[10px]">
                            {zh ? "正式版" : "FORMAL"}
                          </span>
                        )}
                        {entry.latest_version_id === v.version_id && (
                          <span className="px-1.5 py-0.2 bg-swiss-klein text-white text-[10px]">
                            {zh ? "最新公开" : "LATEST"}
                          </span>
                        )}
                      </div>
                      <div className="text-swiss-muted mt-0.5 truncate">
                        {v.label} · {v.title}
                      </div>
                    </div>
                    {v.canonical_url && (
                      <button
                        onClick={() => api.openExternalUrl(v.canonical_url!)}
                        className="inline-flex items-center gap-1 font-mono text-[11px] underline hover:text-swiss-vermilion"
                      >
                        {zh ? "打开记录" : "Open"}
                        <ExternalLink className="w-3 h-3" />
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}
          </section>
        )}

        {/* 4. Partitioned Evidence Records (Sec 7.2.4) */}
        <section id="drawer-evidence-section" className="space-y-2">
          <h3 className="text-xs font-mono font-bold uppercase tracking-wider">
            {zh
              ? "03 / 原始证据与溯源链接"
              : "03 / VERIFICATION EVIDENCE & PROVENANCE URLS"}
          </h3>
          {entry.evidence.length === 0 ? (
            <div className="p-3 border border-swiss-border text-xs text-swiss-muted font-mono">
              {zh
                ? "未找到可核验链接（详见下方检索日志）"
                : "No verifiable record URL found (see retrieval log below)"}
            </div>
          ) : (
            <div className="border border-swiss-ink divide-y divide-swiss-border">
              {entry.evidence.map((ev) => {
                const active = highlightEvId === ev.evidence_id;
                return (
                  <div
                    id={`ev-card-${ev.evidence_id}`}
                    key={ev.evidence_id}
                    className={`p-3 text-xs space-y-1 transition-all duration-300 ${
                      active
                        ? "bg-amber-50 ring-2 ring-inset ring-swiss-vermilion"
                        : "bg-white"
                    }`}
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2 font-mono">
                      <div className="flex flex-wrap items-center gap-1.5">
                        {active && (
                          <span className="px-1.5 py-0.5 text-[10px] font-bold bg-swiss-vermilion text-white">
                            {zh ? "当前定位" : "LOCATED"}
                          </span>
                        )}
                        <span className="font-bold uppercase">
                          {ev.provider}
                        </span>
                        <span>·</span>
                        <span>{ev.source_role}</span>
                        <span>·</span>
                        <span>{ev.link_state}</span>
                        <span>·</span>
                        <span className="text-swiss-muted">
                          [{ev.evidence_id}]
                        </span>
                      </div>
                      <span className="text-[11px] text-swiss-muted">
                        {ev.from_cache ? (zh ? "缓存快照 " : "Cached ") : ""}
                        {ev.retrieved_at}
                      </span>
                    </div>
                    {ev.record_url ? (
                      <button
                        onClick={() => api.openExternalUrl(ev.record_url!)}
                        className="font-mono text-[11px] underline break-all text-left hover:text-swiss-vermilion inline-flex items-center gap-1"
                      >
                        {ev.record_url}
                        <ExternalLink className="w-3 h-3 shrink-0" />
                      </button>
                    ) : (
                      <div className="text-swiss-muted font-mono">
                        {zh ? "未找到可核验链接" : "No verifiable link"}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>

        {/* Provider Attempts Log */}
        {entry.attempts.length > 0 && (
          <details className="border border-swiss-border">
            <summary className="px-3 py-2 text-xs font-mono cursor-pointer bg-swiss-paper">
              {zh
                ? `检索调用轨迹 (${entry.attempts.length} 次操作 · 覆盖状态: ${entry.coverage})`
                : `Provider Query Trace (${entry.attempts.length} calls · Coverage: ${entry.coverage})`}
            </summary>
            <div className="divide-y divide-swiss-border text-[11px] font-mono">
              {entry.attempts.map((a) => (
                <div
                  key={a.attempt_id}
                  className="p-2 flex flex-wrap items-center justify-between gap-2"
                >
                  <span className="truncate max-w-lg">
                    [{a.stage}] <strong>{a.provider}</strong>.{a.operation} (
                    {a.sanitized_query})
                  </span>
                  <span>
                    <strong>{a.status}</strong> · {a.candidates_count} hits ·{" "}
                    {a.elapsed_ms}ms {a.from_cache ? "(cache)" : ""}
                  </span>
                </div>
              ))}
            </div>
          </details>
        )}
      </div>

      {/* 5. Human Decision Action Footer — Only shown when human review is needed, a choice exists, or manual override toggled */}
      {showActionFooter && (
        <div className="p-4 border-t-2 border-swiss-ink bg-swiss-paper space-y-2.5">
          <input
            type="text"
            value={rationale}
            onChange={(e) => setRationale(e.target.value)}
            placeholder={
              zh
                ? "可选：填写人工复核备注或裁决理由（将记入修订历史与 PDF 报告）..."
                : "Optional rationale for human review audit trail..."
            }
            className="w-full px-3 py-1.5 text-xs border border-swiss-border bg-white focus:border-swiss-ink outline-none"
          />
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <button
                disabled={busy}
                onClick={() => submitDecision("ACCEPT_RECOMMENDED")}
                className="px-3 py-1.5 text-xs font-mono font-bold bg-swiss-ink text-white hover:bg-swiss-vermilion transition inline-flex items-center gap-1.5"
              >
                <Check className="w-3.5 h-3.5" />
                {isFieldOnlyReview ? t.acceptFieldFixes : t.acceptRecommended}
              </button>
              <button
                disabled={busy}
                onClick={() => submitDecision("KEEP_ORIGINAL")}
                className="px-3 py-1.5 text-xs font-mono border border-swiss-ink bg-white hover:bg-swiss-ink hover:text-white transition"
              >
                {isFieldOnlyReview ? t.keepOriginalRecord : t.keepOriginal}
              </button>
              <button
                disabled={busy}
                onClick={() => submitDecision("DEFER")}
                className="px-3 py-1.5 text-xs font-mono border border-swiss-border bg-white hover:border-swiss-ink transition inline-flex items-center gap-1"
              >
                <Clock className="w-3.5 h-3.5" />
                {t.deferReview}
              </button>
              <button
                disabled={busy}
                onClick={() => submitDecision("MARK_DIFFERENT_WORK")}
                className="px-3 py-1.5 text-xs font-mono border border-swiss-border bg-white hover:border-swiss-vermilion hover:text-swiss-vermilion transition"
              >
                {t.markDifferent}
              </button>
            </div>
            <button
              disabled={busy}
              onClick={() => submitDecision("UNDO")}
              className="px-2.5 py-1.5 text-xs font-mono text-swiss-muted hover:text-swiss-ink inline-flex items-center gap-1"
            >
              <RotateCcw className="w-3.5 h-3.5" />
              {t.undoDecision}
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
