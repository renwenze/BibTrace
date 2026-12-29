import React, { useEffect, useMemo, useState } from "react";
import {
  X,
  ExternalLink,
  Check,
  RotateCcw,
  AlertTriangle,
  Trash2,
  ArrowUpRight,
  Edit3,
} from "lucide-react";
import {
  CandidateVersion,
  EntryVerificationResult,
  FieldComparison,
  Language,
} from "../types";
import {
  labelAdjudicatedBy,
  labelEntryOutcomeBadge,
  labelErrataSummary,
  labelExistence,
  labelFieldStatus,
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

function splitCommonAffixes(
  left: string,
  right: string
): {
  prefix: string;
  leftMid: string;
  rightMid: string;
  suffix: string;
} | null {
  if (!left || !right || left === "—" || left === right) return null;
  let p = 0;
  const minLen = Math.min(left.length, right.length);
  while (p < minLen && left[p] === right[p]) p++;
  let s = 0;
  while (
    s < minLen - p &&
    left[left.length - 1 - s] === right[right.length - 1 - s]
  ) {
    s++;
  }
  if (p === 0 && s === 0) return null;
  return {
    prefix: left.slice(0, p),
    leftMid: left.slice(p, left.length - s),
    rightMid: right.slice(p, right.length - s),
    suffix: s > 0 ? left.slice(left.length - s) : "",
  };
}

function hasVerifiedReplacement(f: FieldComparison): boolean {
  if (f.status === "MATCH" || f.status === "EQUIVALENT") return false;
  const val = (f.reference_value || f.suggestion || "").trim();
  return val.length > 0 && val !== "—";
}

function bestCandidateUrl(
  entry: EntryVerificationResult,
  cv?: CandidateVersion | null
): string | null {
  if (!cv) return null;
  if (cv.canonical_url) return cv.canonical_url;
  if (cv.doi) return `https://doi.org/${cv.doi}`;
  for (const eid of cv.evidence_ids) {
    const ev = entry.evidence.find((x) => x.evidence_id === eid);
    if (ev?.record_url) return ev.record_url;
  }
  return null;
}

export const EntryDrawer: React.FC<EntryDrawerProps> = ({
  entry,
  lang,
  currentRevision,
  onClose,
  onDecisionApplied,
}) => {
  const zh = lang === "zh-CN";
  const runId = entry.entry_id.split(":")[0];

  const [showMatchingFields, setShowMatchingFields] = useState(false);
  const [highlightEvId, setHighlightEvId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [errMsg, setErrMsg] = useState<string | null>(null);
  const [note, setNote] = useState(entry.errata_state?.note || "");

  // Actionable fields that genuinely have an official verified value to accept
  const problemFields = useMemo(
    () =>
      entry.fields.filter(
        (f) => f.status !== "MATCH" && f.status !== "EQUIVALENT"
      ),
    [entry.fields]
  );

  const fixableFields = useMemo(
    () => problemFields.filter(hasVerifiedReplacement),
    [problemFields]
  );

  const [checkedFields, setCheckedFields] = useState<string[]>([]);
  const [latexText, setLatexText] = useState<string>(entry.raw_bibtex);
  const [latexDirty, setLatexDirty] = useState(false);

  // Sync checked fields & live BibTeX preview whenever the selected entry or its errata_state changes
  useEffect(() => {
    setErrMsg(null);
    setNote(entry.errata_state?.note || "");
    const st = entry.errata_state;
    if (st?.handled && st.mode === "APPLY_FIELDS") {
      setCheckedFields(st.accepted_fields || []);
    } else {
      // Pre-check all official-backed fixable fields for convenient 1-click confirmation
      setCheckedFields(fixableFields.map((f) => f.field));
    }

    if (st?.handled && st.mode === "MANUAL_BIBTEX" && st.custom_bibtex) {
      setLatexText(st.custom_bibtex);
      setLatexDirty(false);
    } else {
      setLatexText(entry.raw_bibtex);
      setLatexDirty(false);
      api
        .previewEntryBibtex(entry.entry_id, null)
        .then((preview) => {
          if (preview) {
            setLatexText(preview);
          }
        })
        .catch(() => {});
    }
  }, [entry.entry_id, entry.errata_state, entry.raw_bibtex, fixableFields]);

  const toggleField = (fname: string) => {
    setCheckedFields((prev) =>
      prev.includes(fname) ? prev.filter((x) => x !== fname) : [...prev, fname]
    );
  };

  const locateEvidence = (
    rawEvId?: string | null,
    fallbackVersionId?: string | null
  ) => {
    let resolvedId =
      rawEvId && entry.evidence.some((ev) => ev.evidence_id === rawEvId)
        ? rawEvId
        : null;
    if (!resolvedId && fallbackVersionId) {
      const ver = entry.versions.find(
        (v) => v.version_id === fallbackVersionId
      );
      const candEv = ver?.evidence_ids.find((id) =>
        entry.evidence.some((ev) => ev.evidence_id === id)
      );
      if (candEv) resolvedId = candEv;
    }
    if (!resolvedId && rawEvId) {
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

  const runErrata = async (params: {
    mode:
      | "APPLY_FIELDS"
      | "KEEP_ORIGINAL"
      | "UPGRADE_FORMAL"
      | "SELECT_CANDIDATE"
      | "DELETE_ENTRY"
      | "MANUAL_BIBTEX"
      | "RESET";
    acceptedFields?: string[];
    targetVersionId?: string | null;
    customBibtex?: string | null;
  }) => {
    setBusy(true);
    setErrMsg(null);
    try {
      await api.applyErrata({
        run_id: runId,
        expected_revision: currentRevision,
        target_type: "ENTRY",
        target_id: entry.entry_id,
        mode: params.mode,
        accepted_fields: params.acceptedFields ?? [],
        target_version_id: params.targetVersionId ?? null,
        custom_bibtex: params.customBibtex ?? null,
        note: note.trim() || null,
      });
      setLatexDirty(false);
      onDecisionApplied();
    } catch (e: unknown) {
      setErrMsg(String(e));
    } finally {
      setBusy(false);
    }
  };

  const bk =
    entry.eval_bucket === "VERSION_OR_DUPLICATE"
      ? entry.tags.includes("DUPLICATE_ENTRY")
        ? "DUPLICATE"
        : "FORMAL_UPGRADE"
      : entry.eval_bucket || "SYSTEM_ERROR";

  const citedCv = useMemo(
    () =>
      entry.versions.find((v) => v.version_id === entry.cited_version_id) ||
      null,
    [entry.versions, entry.cited_version_id]
  );

  const formalCv = useMemo(() => {
    const fvid = entry.formal_version_id || entry.preferred_version_id;
    if (!fvid) return null;
    return (
      entry.versions.find(
        (v) => v.version_id === fvid && v.version_type !== "PREPRINT"
      ) || null
    );
  }, [entry.versions, entry.formal_version_id, entry.preferred_version_id]);

  const hasFormalUpgradeOption =
    Boolean(formalCv) && formalCv?.version_id !== entry.cited_version_id;

  const errataBadge = labelErrataSummary(entry, lang);
  const okFields = entry.fields.filter(
    (f) => f.status === "MATCH" || f.status === "EQUIVALENT"
  );
  const displayedFields =
    showMatchingFields || problemFields.length === 0
      ? entry.fields
      : problemFields;

  return (
    <div className="fixed inset-y-0 right-0 w-full max-w-4xl bg-white border-l-2 border-swiss-ink shadow-2xl z-40 flex flex-col">
      {/* Drawer Header */}
      <div className="px-6 py-4 border-b-2 border-swiss-ink flex items-center justify-between bg-swiss-paper">
        <div className="min-w-0">
          <div className="flex items-center gap-3 text-xs font-mono uppercase tracking-wider text-swiss-muted">
            <span className="font-bold text-swiss-ink">#{entry.ordinal}</span>
            <span>@{entry.raw_entry_type}</span>
            <span>
              L{entry.start_line}–L{entry.end_line}
            </span>
            <span>·</span>
            <span>{labelExistence(entry.existence, lang)}</span>
          </div>
          <div className="flex flex-wrap items-center gap-2 mt-1">
            <h2 className="text-lg font-mono font-bold tracking-tight truncate mr-1">
              {entry.bibkey}
            </h2>
            <span
              className={`px-2 py-0.5 text-xs font-mono font-bold border whitespace-nowrap ${
                bk === "PASS"
                  ? "border-emerald-700 bg-emerald-700 text-white"
                  : bk === "FIELD_ISSUE" || bk === "AMBIGUOUS" || !entry.parse_ok
                  ? "border-swiss-vermilion bg-swiss-vermilion text-white"
                  : bk === "FORMAL_UPGRADE" || bk === "DUPLICATE"
                  ? "border-swiss-klein bg-swiss-klein text-white"
                  : "border-zinc-700 bg-zinc-700 text-white"
              }`}
            >
              {labelEntryOutcomeBadge(entry, lang)}
            </span>
            <span className="px-2 py-0.5 text-[11px] font-mono border border-swiss-ink bg-white">
              {labelAdjudicatedBy(entry.adjudicated_by, lang)}
            </span>
            <span
              className={`px-2 py-0.5 text-[11px] font-mono font-bold border ${
                errataBadge.tone === "fixed"
                  ? "border-emerald-700 bg-emerald-50 text-emerald-900"
                  : errataBadge.tone === "deleted"
                  ? "border-rose-700 bg-rose-50 text-rose-900"
                  : errataBadge.tone === "kept"
                  ? "border-swiss-ink bg-white text-swiss-ink"
                  : "border-amber-500 bg-amber-50 text-amber-900"
              }`}
            >
              {errataBadge.text}
            </span>
          </div>
        </div>

        <div className="flex items-center gap-2">
          {entry.errata_state?.handled && (
            <button
              disabled={busy}
              onClick={() => runErrata({ mode: "RESET" })}
              className="px-2.5 py-1.5 border border-swiss-ink bg-white hover:bg-swiss-ink hover:text-white text-xs font-mono inline-flex items-center gap-1 transition"
            >
              <RotateCcw className="w-3.5 h-3.5" />
              {zh ? "重置本条选择" : "Reset Choice"}
            </button>
          )}
          <button
            onClick={onClose}
            className="p-2 border border-swiss-ink hover:bg-swiss-ink hover:text-white transition"
            aria-label="Close"
          >
            <X className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* Scrollable Stage-3 Workbench Content */}
      <div className="flex-1 overflow-y-auto p-6 space-y-6">
        {errMsg && (
          <div className="p-3 border border-swiss-vermilion bg-rose-50 text-xs font-mono text-rose-900 flex items-center gap-2">
            <AlertTriangle className="w-4 h-4 shrink-0" />
            <span>{errMsg}</span>
          </div>
        )}

        {/* =====================================================================
            01 / STAGE-3 CATEGORY-SPECIFIC ERRATA CONTROLS
            ===================================================================== */}

        {/* A. FIELD_ISSUE: Per-field official fix / supplement selection */}
        {(bk === "FIELD_ISSUE" || fixableFields.length > 0) &&
          !entry.must_disambiguate && (
            <section className="border-2 border-swiss-ink bg-white p-4 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <h3 className="text-xs font-mono font-bold uppercase tracking-wider">
                  {zh
                    ? "01 / 阶段三勘误：关键字段修改与补充选择（仅限官方实证字段）"
                    : "01 / STAGE-3 ERRATA: OFFICIAL FIELD CORRECTIONS & SUPPLEMENTS"}
                </h3>
                {citedCv && bestCandidateUrl(entry, citedCv) && (
                  <button
                    onClick={() =>
                      api.openExternalUrl(bestCandidateUrl(entry, citedCv)!)
                    }
                    className="text-xs font-mono text-swiss-klein underline inline-flex items-center gap-1 font-bold"
                  >
                    {zh ? "打开官网核实出处" : "Open Official Record"}
                    <ExternalLink className="w-3 h-3" />
                  </button>
                )}
              </div>

              <div className="border border-swiss-ink divide-y divide-swiss-border text-xs">
                {problemFields.map((f) => {
                  const canAccept = hasVerifiedReplacement(f);
                  const officialVal = (
                    f.reference_value ||
                    f.suggestion ||
                    ""
                  ).trim();
                  const checked = checkedFields.includes(f.field);

                  return (
                    <div
                      key={f.field}
                      className={`p-3 flex flex-wrap items-start justify-between gap-3 ${
                        canAccept && checked ? "bg-emerald-50/50" : "bg-white"
                      }`}
                    >
                      <div className="space-y-1 flex-1 min-w-[260px]">
                        <div className="flex items-center gap-2 font-mono">
                          {canAccept ? (
                            <label className="inline-flex items-center gap-2 font-bold cursor-pointer">
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={() => toggleField(f.field)}
                                className="accent-black w-3.5 h-3.5"
                              />
                              <span>{f.field}</span>
                            </label>
                          ) : (
                            <span className="font-bold">{f.field}</span>
                          )}
                          <span className="px-1.5 py-0.2 bg-rose-100 text-rose-900 text-[10px] font-bold">
                            {labelFieldStatus(f.status, lang)}
                          </span>
                        </div>

                        {(() => {
                          const leftDisp = stripOuterBracesDisplay(f.raw);
                          const diffSegs = canAccept
                            ? splitCommonAffixes(leftDisp, officialVal)
                            : null;
                          return (
                            <div className="grid grid-cols-1 md:grid-cols-2 gap-2 font-mono text-[11px] pt-0.5">
                              <div className="p-2 bg-zinc-50 border border-swiss-border break-words">
                                <span className="text-swiss-muted block text-[10px]">
                                  {zh ? "当前原 .bib 值:" : "Current .bib value:"}
                                </span>
                                {diffSegs ? (
                                  <span>
                                    {diffSegs.prefix}
                                    {diffSegs.leftMid ? (
                                      <mark className="bg-rose-200 text-rose-950 font-extrabold px-0.5 underline decoration-rose-600">
                                        {diffSegs.leftMid}
                                      </mark>
                                    ) : (
                                      <span className="inline-block w-1.5 h-3.5 align-middle bg-rose-300 mx-0.5" />
                                    )}
                                    {diffSegs.suffix}
                                  </span>
                                ) : (
                                  <span>{leftDisp}</span>
                                )}
                              </div>
                              <div className="p-2 bg-blue-50/50 border border-blue-200 break-words">
                                <span className="text-swiss-klein block text-[10px] font-bold">
                                  {zh
                                    ? "官方核实值（勾选后写入 .bib）:"
                                    : "Official verified value:"}
                                </span>
                                <span className="font-bold text-swiss-ink">
                                  {canAccept ? (
                                    diffSegs ? (
                                      <span>
                                        {diffSegs.prefix}
                                        {diffSegs.rightMid ? (
                                          <mark className="bg-amber-200 text-swiss-ink font-extrabold px-0.5 underline decoration-swiss-klein">
                                            {diffSegs.rightMid}
                                          </mark>
                                        ) : (
                                          <span className="inline-block w-1.5 h-3.5 align-middle bg-amber-300 mx-0.5" />
                                        )}
                                        {diffSegs.suffix}
                                      </span>
                                    ) : (
                                      officialVal
                                    )
                                  ) : zh ? (
                                    "（官方源未提供该字段值，无需自动补充）"
                                  ) : (
                                    "(Not provided by official record)"
                                  )}
                                </span>
                              </div>
                            </div>
                          );
                        })()}
                      </div>

                      {f.evidence_ids.length > 0 && (
                        <button
                          type="button"
                          onClick={() =>
                            locateEvidence(
                              f.evidence_ids[0],
                              entry.cited_version_id
                            )
                          }
                          className="text-[11px] font-mono underline text-swiss-muted hover:text-swiss-ink"
                        >
                          {zh ? "定位证据 ↓" : "Evidence ↓"}
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>

              <div className="flex flex-wrap items-center gap-2 pt-1 font-mono text-xs">
                {fixableFields.length > 0 && (
                  <button
                    disabled={busy}
                    onClick={() =>
                      runErrata({
                        mode:
                          checkedFields.length > 0
                            ? "APPLY_FIELDS"
                            : "KEEP_ORIGINAL",
                        acceptedFields: checkedFields,
                      })
                    }
                    className="px-3.5 py-2 bg-swiss-ink text-white font-bold hover:bg-emerald-700 transition inline-flex items-center gap-1.5 disabled:opacity-50"
                  >
                    <Check className="w-3.5 h-3.5" />
                    {checkedFields.length > 0
                      ? zh
                        ? `确认应用所选官方修改 (${checkedFields.length} 项)`
                        : `Apply Selected Official Fixes (${checkedFields.length})`
                      : zh
                      ? "未勾选修改，确认保留原值"
                      : "Keep Original Values"}
                  </button>
                )}
                <button
                  disabled={busy}
                  onClick={() => runErrata({ mode: "KEEP_ORIGINAL" })}
                  className="px-3.5 py-2 border border-swiss-ink bg-white hover:bg-swiss-paper font-bold transition disabled:opacity-50"
                >
                  {zh ? "不接受修改，保留原条目" : "Keep Original Entry Unchanged"}
                </button>
              </div>
            </section>
          )}

        {/* B. FORMAL_UPGRADE: Preprint -> Formal Published Edition choice */}
        {(bk === "FORMAL_UPGRADE" || hasFormalUpgradeOption) && formalCv && (
          <section className="border-2 border-swiss-klein bg-white p-4 space-y-3">
            <h3 className="text-xs font-mono font-bold uppercase tracking-wider text-swiss-klein">
              {zh
                ? "01 / 阶段三勘误：发现正式出版版本（由人工决定是否升级）"
                : "01 / STAGE-3 ERRATA: FORMAL PUBLICATION AVAILABLE"}
            </h3>

            <div className="grid grid-cols-1 md:grid-cols-2 gap-3 font-mono text-xs">
              <div className="border border-swiss-border p-3 bg-swiss-paper space-y-1">
                <div className="text-[10px] text-swiss-muted uppercase">
                  {zh ? "当前所引版本（预印本）" : "Currently Cited Preprint"}
                </div>
                <div className="font-bold">
                  {citedCv?.label || entry.cited_version_id || "Preprint"}
                </div>
                <div className="text-[11px] text-swiss-muted break-words">
                  {entry.normalized_fields.title}
                </div>
              </div>

              <div className="border-2 border-swiss-klein p-3 bg-blue-50/40 space-y-1">
                <div className="flex items-center justify-between">
                  <span className="text-[10px] text-swiss-klein font-bold uppercase">
                    {zh ? "官网已确认正式发表版" : "Verified Formal Edition"}
                  </span>
                  {bestCandidateUrl(entry, formalCv) && (
                    <button
                      onClick={() =>
                        api.openExternalUrl(bestCandidateUrl(entry, formalCv)!)
                      }
                      className="underline text-swiss-klein font-bold inline-flex items-center gap-0.5 text-[11px]"
                    >
                      {zh ? "官网链接" : "Official URL"}
                      <ExternalLink className="w-3 h-3" />
                    </button>
                  )}
                </div>
                <div className="font-bold text-swiss-ink">
                  {formalCv.venue || formalCv.label}{" "}
                  {formalCv.year ? `(${formalCv.year})` : ""}
                </div>
                <div className="text-[11px] text-swiss-muted">
                  {[
                    formalCv.volume ? `Vol. ${formalCv.volume}` : null,
                    formalCv.number ? `No. ${formalCv.number}` : null,
                    formalCv.pages ? `pp. ${formalCv.pages}` : null,
                    formalCv.doi ? `DOI: ${formalCv.doi}` : null,
                  ]
                    .filter(Boolean)
                    .join(" · ")}
                </div>
              </div>
            </div>

            <div className="flex flex-wrap items-center gap-2 font-mono text-xs">
              <button
                disabled={busy}
                onClick={() =>
                  runErrata({
                    mode: "UPGRADE_FORMAL",
                    targetVersionId: formalCv.version_id,
                  })
                }
                className="px-3.5 py-2 bg-swiss-klein text-white font-bold hover:bg-swiss-ink transition inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                <ArrowUpRight className="w-3.5 h-3.5" />
                {zh
                  ? "升级为正式发表版（保留原 BibKey）"
                  : "Upgrade to Formal Publication (Keep BibKey)"}
              </button>
              <button
                disabled={busy}
                onClick={() => runErrata({ mode: "KEEP_ORIGINAL" })}
                className="px-3.5 py-2 border border-swiss-ink bg-white hover:bg-swiss-paper font-bold transition disabled:opacity-50"
              >
                {zh ? "保留原预印本引用" : "Keep Original Preprint"}
              </button>
            </div>
          </section>
        )}

        {/* C. AMBIGUOUS: Concrete Candidate Evidence Cards + Disambiguation Options */}
        {(bk === "AMBIGUOUS" || entry.must_disambiguate) && (
          <section className="border-2 border-amber-600 bg-white p-4 space-y-3">
            <h3 className="text-xs font-mono font-bold uppercase tracking-wider text-amber-900">
              {zh
                ? "01 / 阶段三勘误：待人工消歧（请核对具体证据后选择采信项）"
                : "01 / STAGE-3 ERRATA: CANDIDATE DISAMBIGUATION"}
            </h3>

            {entry.versions.length === 0 ? (
              <div className="text-xs font-mono text-swiss-muted">
                {zh
                  ? "未锁定唯一候选，请选择保留原条目、删去或直接在下方编辑原文。"
                  : "No candidate locked; choose keep, delete, or edit raw BibTeX below."}
              </div>
            ) : (
              <div className="grid grid-cols-1 gap-3">
                {entry.versions.slice(0, 5).map((cv, idx) => {
                  const curl = bestCandidateUrl(entry, cv);
                  const isSelected =
                    entry.errata_state?.mode === "SELECT_CANDIDATE" &&
                    entry.errata_state.target_version_id === cv.version_id;
                  return (
                    <div
                      key={cv.version_id}
                      className={`border p-3 space-y-1.5 font-mono text-xs ${
                        isSelected
                          ? "border-2 border-emerald-700 bg-emerald-50/40"
                          : "border-swiss-ink bg-swiss-paper"
                      }`}
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                          <span className="px-1.5 py-0.5 bg-swiss-ink text-white text-[10px] font-bold">
                            #{idx + 1} · {cv.version_type}
                          </span>
                          <span className="font-bold">{cv.version_id}</span>
                        </div>
                        <div className="flex items-center gap-3">
                          {curl && (
                            <button
                              onClick={() => api.openExternalUrl(curl)}
                              className="underline text-swiss-klein font-bold inline-flex items-center gap-0.5"
                            >
                              {zh ? "打开出处链接" : "Open Source"}
                              <ExternalLink className="w-3 h-3" />
                            </button>
                          )}
                          <button
                            onClick={() =>
                              locateEvidence(cv.evidence_ids[0], cv.version_id)
                            }
                            className="underline text-swiss-muted hover:text-swiss-ink"
                          >
                            {zh ? "定位证据 ↓" : "Evidence ↓"}
                          </button>
                        </div>
                      </div>

                      <div className="font-sans font-bold text-sm text-swiss-ink">
                        {cv.title}
                      </div>
                      <div className="text-[11px] text-swiss-muted">
                        {zh ? "作者: " : "Authors: "}
                        {cv.authors.map((a) => a.raw).join(" and ") || "—"}
                      </div>
                      <div className="text-[11px]">
                        {[
                          cv.venue || cv.publisher,
                          cv.year ? `${cv.year}` : null,
                          cv.volume ? `Vol. ${cv.volume}` : null,
                          cv.number ? `No. ${cv.number}` : null,
                          cv.pages ? `pp. ${cv.pages}` : null,
                          cv.doi ? `DOI: ${cv.doi}` : null,
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                      </div>

                      <div className="pt-1">
                        <button
                          disabled={busy}
                          onClick={() =>
                            runErrata({
                              mode: "SELECT_CANDIDATE",
                              targetVersionId: cv.version_id,
                            })
                          }
                          className="px-3 py-1.5 bg-swiss-ink text-white font-bold hover:bg-emerald-700 transition inline-flex items-center gap-1.5"
                        >
                          <Check className="w-3.5 h-3.5" />
                          {zh
                            ? "采信此候选（按其官方元数据修正）"
                            : "Adopt This Candidate"}
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            <div className="flex flex-wrap items-center gap-2 pt-1 font-mono text-xs">
              <button
                disabled={busy}
                onClick={() => runErrata({ mode: "KEEP_ORIGINAL" })}
                className="px-3.5 py-2 border border-swiss-ink bg-white hover:bg-swiss-paper font-bold"
              >
                {zh ? "均不采信，保留原条目" : "Keep Original Entry"}
              </button>
              <button
                disabled={busy}
                onClick={() => runErrata({ mode: "DELETE_ENTRY" })}
                className="px-3.5 py-2 border border-swiss-vermilion text-swiss-vermilion hover:bg-swiss-vermilion hover:text-white font-bold inline-flex items-center gap-1.5"
              >
                <Trash2 className="w-3.5 h-3.5" />
                {zh ? "删去该条目" : "Delete This Entry"}
              </button>
            </div>
          </section>
        )}

        {/* D. NOT_FOUND / SYSTEM_ERROR / DUPLICATE: Show source & Keep or Delete choice */}
        {(bk === "NOT_FOUND" || bk === "SYSTEM_ERROR" || bk === "DUPLICATE") && (
          <section className="border-2 border-swiss-ink bg-white p-4 space-y-3">
            <h3 className="text-xs font-mono font-bold uppercase tracking-wider">
              {bk === "NOT_FOUND"
                ? zh
                  ? "01 / 阶段三勘误：暂未检出出处（请人工确认保留或删去）"
                  : "01 / STAGE-3 ERRATA: UNFOUND IN INDEXES (KEEP OR DELETE)"
                : bk === "DUPLICATE"
                ? zh
                  ? "01 / 阶段三勘误：重复引用单条处理（也可切至「重复引用」分类按组合并）"
                  : "01 / STAGE-3 ERRATA: DUPLICATE ENTRY ACTION"
                : zh
                ? "01 / 阶段三勘误：解析或网络异常（可在下方修好原文保留，或直接删去）"
                : "01 / STAGE-3 ERRATA: PARSE OR NETWORK ERROR"}
            </h3>

            {!entry.parse_ok && entry.parse_errors.length > 0 && (
              <div className="p-2.5 border border-swiss-vermilion bg-rose-50 text-xs font-mono text-rose-900 space-y-1">
                {entry.parse_errors.map((pe, idx) => (
                  <div key={idx}>• {pe}</div>
                ))}
              </div>
            )}

            {bk === "NOT_FOUND" && (
              <p className="text-xs text-swiss-muted">
                {zh
                  ? "提示：开放学术库与第 2 轮联网搜索暂未命中该条目（可能属于未开放全文索引的期刊、内部报告或存在拼写差异）。可在下方核对原始 BibTeX，决定保留、手动改写或从导出的 .bib 中删去。"
                  : "Note: Not matched in configured scholarly indexes or live web search. Inspect the raw BibTeX below and choose whether to keep, manually edit, or delete it from the exported .bib."}
              </p>
            )}

            <div className="flex flex-wrap items-center gap-2 font-mono text-xs">
              <button
                disabled={busy}
                onClick={() => runErrata({ mode: "KEEP_ORIGINAL" })}
                className="px-3.5 py-2 bg-swiss-ink text-white font-bold hover:bg-emerald-700 transition inline-flex items-center gap-1.5"
              >
                <Check className="w-3.5 h-3.5" />
                {zh ? "保留原条目" : "Keep Original Entry"}
              </button>
              <button
                disabled={busy}
                onClick={() => runErrata({ mode: "DELETE_ENTRY" })}
                className="px-3.5 py-2 border border-swiss-vermilion text-swiss-vermilion hover:bg-swiss-vermilion hover:text-white font-bold transition inline-flex items-center gap-1.5"
              >
                <Trash2 className="w-3.5 h-3.5" />
                {zh ? "从导出 .bib 中删去该条目" : "Delete Entry from Exported .bib"}
              </button>
            </div>
          </section>
        )}

        {/* =====================================================================
            02 / UNIVERSAL DIRECT LATEX / BIBTEX SOURCE EDITOR (Highest Priority)
            ===================================================================== */}
        <section className="border-2 border-swiss-ink bg-swiss-paper p-4 space-y-2.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 font-mono text-xs font-bold">
              <Edit3 className="w-3.5 h-3.5" />
              <span>
                {zh
                  ? `02 / 直接替换或编辑 LaTeX (BibTeX) 原文（源文件行 ${entry.start_line}–${entry.end_line}）`
                  : `02 / DIRECT LATEX / BIBTEX SOURCE EDITOR (Lines ${entry.start_line}–${entry.end_line})`}
              </span>
            </div>
            <button
              type="button"
              onClick={() => {
                setLatexText(entry.raw_bibtex);
                setLatexDirty(true);
              }}
              className="text-[11px] font-mono underline text-swiss-muted hover:text-swiss-ink"
            >
              {zh ? "填入初始未改原文" : "Restore Initial Raw BibTeX"}
            </button>
          </div>

          <textarea
            value={latexText}
            onChange={(e) => {
              setLatexText(e.target.value);
              setLatexDirty(true);
            }}
            rows={Math.min(14, Math.max(6, latexText.split("\n").length + 1))}
            spellCheck={false}
            className="w-full p-3 bg-zinc-900 text-zinc-100 font-mono text-xs border border-swiss-ink focus:outline-none leading-relaxed"
          />

          <div className="flex flex-wrap items-center justify-between gap-2 font-mono text-xs">
            <input
              type="text"
              value={note}
              onChange={(e) => setNote(e.target.value)}
              placeholder={
                zh
                  ? "可选：填写人工勘误备注（将一并记入统计报告）..."
                  : "Optional errata note (recorded in statistical report)..."
              }
              className="flex-1 min-w-[220px] px-2.5 py-1.5 border border-swiss-border bg-white text-xs focus:border-swiss-ink focus:outline-none"
            />
            <button
              disabled={busy || !latexText.trim()}
              onClick={() =>
                runErrata({
                  mode: "MANUAL_BIBTEX",
                  customBibtex: latexText,
                })
              }
              className={`px-3.5 py-1.5 font-bold transition inline-flex items-center gap-1.5 ${
                latexDirty || entry.errata_state?.mode === "MANUAL_BIBTEX"
                  ? "bg-swiss-vermilion text-white hover:bg-swiss-ink"
                  : "bg-swiss-ink text-white hover:bg-swiss-vermilion"
              }`}
            >
              <Check className="w-3.5 h-3.5" />
              {zh ? "保存手动编辑的 LaTeX 原文" : "Save Manual LaTeX Override"}
            </button>
          </div>
        </section>

        {/* =====================================================================
            03 / FULL FIELD VERIFICATION TABLE
            ===================================================================== */}
        <section className="space-y-2">
          <div className="flex items-center justify-between">
            <h3 className="text-xs font-mono font-bold uppercase tracking-wider">
              {zh ? "03 / 逐字段核验对照详情" : "03 / FIELD-BY-FIELD VERIFICATION"}
            </h3>
            {problemFields.length > 0 && okFields.length > 0 && (
              <button
                onClick={() => setShowMatchingFields(!showMatchingFields)}
                className="text-xs font-mono underline text-swiss-muted hover:text-swiss-ink"
              >
                {showMatchingFields
                  ? zh
                    ? `仅看异常字段 (${problemFields.length})`
                    : `Issues only (${problemFields.length})`
                  : zh
                  ? `展开一致字段 (+${okFields.length})`
                  : `Show matching fields (+${okFields.length})`}
              </button>
            )}
          </div>
          <div className="border border-swiss-ink overflow-x-auto">
            <table className="w-full text-xs border-collapse">
              <thead>
                <tr className="border-b border-swiss-ink bg-swiss-paper font-mono text-left">
                  <th className="p-2 border-r border-swiss-border">
                    {zh ? "字段" : "Field"}
                  </th>
                  <th className="p-2 border-r border-swiss-border">
                    {zh ? "原 .bib 值" : "Input Value"}
                  </th>
                  <th className="p-2 border-r border-swiss-border">
                    {zh ? "官方核实值" : "Official Reference"}
                  </th>
                  <th className="p-2 border-r border-swiss-border">
                    {zh ? "结论" : "Status"}
                  </th>
                  <th className="p-2">{zh ? "核验依据" : "Reason & Proof"}</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-swiss-border">
                {displayedFields.map((f) => {
                  const isErr =
                    f.status === "INCORRECT" ||
                    f.status === "MISSING_CORE" ||
                    f.status === "DISPUTED";
                  return (
                    <tr key={f.field} className={isErr ? "bg-rose-50/40" : ""}>
                      <td className="p-2 font-mono font-bold border-r border-swiss-border align-top">
                        {f.field}
                      </td>
                      <td className="p-2 border-r border-swiss-border align-top break-words max-w-[200px]">
                        {stripOuterBracesDisplay(f.raw)}
                      </td>
                      <td className="p-2 border-r border-swiss-border align-top break-words max-w-[200px]">
                        {f.reference_value || "—"}
                      </td>
                      <td className="p-2 font-mono border-r border-swiss-border align-top whitespace-nowrap">
                        <span
                          className={
                            isErr
                              ? "text-swiss-vermilion font-bold"
                              : "text-swiss-ink"
                          }
                        >
                          {labelFieldStatus(f.status, lang)}
                        </span>
                      </td>
                      <td className="p-2 text-[11px] text-swiss-muted align-top">
                        <div>{f.reason}</div>
                        {f.evidence_ids.length > 0 && (
                          <div className="flex flex-wrap gap-1 mt-1 font-mono">
                            {f.evidence_ids.map((eid) => (
                              <button
                                key={eid}
                                onClick={() =>
                                  locateEvidence(eid, entry.cited_version_id)
                                }
                                className="underline text-swiss-klein hover:text-swiss-vermilion"
                              >
                                [{eid.split(":").slice(-2).join(":")}]
                              </button>
                            ))}
                          </div>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </section>

        {/* =====================================================================
            04 / OFFICIAL EVIDENCE & RETRIEVAL TRACE
            ===================================================================== */}
        <section id="drawer-evidence-section" className="space-y-2">
          <h3 className="text-xs font-mono font-bold uppercase tracking-wider">
            {zh
              ? "04 / 官方检索证据链与网页溯源"
              : "04 / OFFICIAL EVIDENCE & PROVENANCE"}
          </h3>
          {entry.evidence.length === 0 ? (
            <div className="p-3 border border-swiss-border text-xs text-swiss-muted font-mono">
              {zh ? "无外部检索证据记录。" : "No external evidence records."}
            </div>
          ) : (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
              {entry.evidence.map((ev) => (
                <div
                  key={ev.evidence_id}
                  id={`ev-card-${ev.evidence_id}`}
                  className={`border p-3 text-xs space-y-1.5 transition-all duration-300 ${
                    highlightEvId === ev.evidence_id
                      ? "border-2 border-swiss-vermilion bg-amber-50 ring-2 ring-swiss-vermilion/30"
                      : "border-swiss-border bg-white"
                  }`}
                >
                  <div className="flex items-center justify-between font-mono">
                    <span className="font-bold uppercase">
                      {ev.provider} · {ev.source_role}
                    </span>
                    <span className="text-[10px] px-1.5 py-0.5 bg-zinc-100 border border-swiss-border">
                      {ev.url_label}
                    </span>
                  </div>
                  <div className="font-mono text-[11px] text-swiss-muted break-all">
                    ID: {ev.record_id}
                  </div>
                  {ev.record_url && (
                    <div>
                      <button
                        onClick={() => api.openExternalUrl(ev.record_url!)}
                        className="font-mono text-[11px] text-swiss-klein underline inline-flex items-center gap-1 break-all text-left"
                      >
                        {ev.record_url}
                        <ExternalLink className="w-3 h-3 shrink-0" />
                      </button>
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </section>
      </div>
    </div>
  );
};
