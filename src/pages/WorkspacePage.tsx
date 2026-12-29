import React, { useCallback, useDeferredValue, useMemo, useState } from "react";
import {
  Pause,
  Play,
  Square,
  RotateCw,
  RefreshCw,
  GitBranch,
  ExternalLink,
  Search,
  Check,
  FileText,
  Trash2,
  RotateCcw,
} from "lucide-react";
import {
  DuplicateGroupView,
  EntryVerificationResult,
  EvaluationBucket,
  Language,
  PrimaryStatus,
  RunEvent,
  RunOverview,
} from "../types";
import {
  UI_TEXT,
  labelAdjudicatedBy,
  labelEntryOutcomeBadge,
  labelErrataSummary,
  labelEvalBucket,
} from "../i18n";
import { api } from "../ipc";
import { EntryDrawer } from "../components/EntryDrawer";

interface WorkspacePageProps {
  lang: Language;
  run: RunOverview;
  entries: EntryVerificationResult[];
  duplicates: DuplicateGroupView[];
  events: RunEvent[];
  onRefreshAll: () => Promise<void>;
  onFilteredIdsChange: (ids: string[] | null, desc: string | null) => void;
  onCloneNewSources: () => Promise<void>;
}

type CategoryKey =
  | "ALL"
  | "PASS"
  | "FIELD_ISSUE"
  | "FORMAL_UPGRADE"
  | "DUPLICATE"
  | "AMBIGUOUS"
  | "NOT_FOUND"
  | "SYSTEM_ERROR";

const RISK_PRIORITY: Record<PrimaryStatus, number> = {
  PARSE_ERROR: 1,
  CHECK_FAILED: 2,
  REVIEW: 3,
  ERROR: 4,
  UNVERIFIED: 5,
  INCOMPLETE: 6,
  UPDATE_AVAILABLE: 7,
  CANCELLED: 8,
  UNSUPPORTED: 9,
  PASS: 10,
};

function normalizeEntryBucket(e: EntryVerificationResult): Exclude<EvaluationBucket, "VERSION_OR_DUPLICATE"> {
  const bk = e.eval_bucket || "SYSTEM_ERROR";
  if (bk === "VERSION_OR_DUPLICATE") {
    return e.tags.includes("DUPLICATE_ENTRY") ? "DUPLICATE" : "FORMAL_UPGRADE";
  }
  return bk;
}

interface EntryTableRowProps {
  entry: EntryVerificationResult;
  selected: boolean;
  lang: Language;
  onSelect: (entryId: string) => void;
}

const EntryTableRow = React.memo<EntryTableRowProps>(
  ({ entry: e, selected, lang, onSelect }) => {
    const zh = lang === "zh-CN";
    const isFinished =
      e.stage === "FINISHED" || e.stage === "CANCELLED" || !e.parse_ok;
    const bk = normalizeEntryBucket(e);
    const isHighRisk =
      isFinished && (bk === "FIELD_ISSUE" || bk === "AMBIGUOUS" || !e.parse_ok);
    const errataInfo = labelErrataSummary(e, lang);
    const isDeleted =
      e.errata_state?.mode === "DELETE_ENTRY" ||
      e.errata_state?.mode === "MERGE_DUPLICATE_DELETE";

    return (
      <tr
        onClick={() => onSelect(e.entry_id)}
        className={`cursor-pointer hover:bg-swiss-paper transition ${
          selected ? "bg-amber-50/70" : isDeleted ? "bg-zinc-50/80 opacity-75" : ""
        }`}
      >
        <td className="p-2.5 font-mono border-r border-swiss-border align-top">
          <div className={`font-bold ${isDeleted ? "line-through text-swiss-muted" : ""}`}>
            #{e.ordinal} / {e.bibkey}
          </div>
          <div className="text-[10px] text-swiss-muted">
            L{e.start_line}–L{e.end_line} · @{e.raw_entry_type}
          </div>
        </td>
        <td className="p-2.5 border-r border-swiss-border align-top">
          <div className={`font-semibold leading-snug ${isDeleted ? "line-through text-swiss-muted" : ""}`}>
            {e.normalized_fields.title ||
              (zh ? "(无标题/解析失败)" : "(No Title / Parse Error)")}
          </div>
          <div className="text-[11px] text-swiss-muted truncate max-w-lg mt-0.5">
            {e.normalized_fields.author || e.normalized_fields.editor || "—"}
            {e.normalized_fields.year ? ` · ${e.normalized_fields.year}` : ""}
          </div>
        </td>
        <td className="p-2.5 font-mono border-r border-swiss-border align-top space-y-1">
          <div>
            <span
              className={`inline-block whitespace-nowrap px-2 py-0.5 text-[10px] font-bold border ${
                !isFinished
                  ? e.stage === "RETRIEVING"
                    ? "border-swiss-ink bg-swiss-paper text-swiss-ink"
                    : "border-swiss-border bg-white text-swiss-muted font-normal"
                  : bk === "PASS"
                  ? "border-emerald-700 bg-emerald-700 text-white"
                  : isHighRisk
                  ? "border-swiss-vermilion bg-swiss-vermilion text-white"
                  : bk === "FORMAL_UPGRADE" || bk === "DUPLICATE"
                  ? "border-swiss-klein bg-swiss-klein text-white"
                  : "border-zinc-600 bg-zinc-700 text-white"
              }`}
            >
              {labelEntryOutcomeBadge(e, lang)}
            </span>
          </div>
          {isFinished && (
            <div className="text-[10px] text-swiss-muted whitespace-nowrap">
              {labelAdjudicatedBy(e.adjudicated_by, lang)}
            </div>
          )}
        </td>
        <td className="p-2.5 font-mono text-[11px] border-r border-swiss-border align-top">
          {bk === "FIELD_ISSUE" && (
            <div className="text-swiss-vermilion">
              {e.incorrect_fields.length > 0 && (
                <div>
                  {zh ? "不符: " : "Err: "}
                  <strong>{e.incorrect_fields.join(", ")}</strong>
                </div>
              )}
              {e.missing_core.length > 0 && (
                <div className="text-amber-700">
                  {zh ? "缺必填: " : "Miss: "}
                  <strong>{e.missing_core.join(", ")}</strong>
                </div>
              )}
            </div>
          )}
          {bk === "FORMAL_UPGRADE" && (
            <div className="text-swiss-klein font-semibold">
              {zh ? "正式版: " : "Formal: "}
              {e.formal_version_id || e.preferred_version_id || "—"}
            </div>
          )}
          {bk === "DUPLICATE" && (
            <div className="text-swiss-klein">
              {e.recommended_actions.find((a) => a.includes("重复引用")) ||
                (zh ? "同文件重复引用" : "Duplicate citation")}
            </div>
          )}
          {bk === "AMBIGUOUS" && (
            <div className="text-amber-800">
              {zh
                ? `${e.versions.length} 个候选待人工消歧`
                : `${e.versions.length} candidates`}
            </div>
          )}
          {bk === "NOT_FOUND" && (
            <div className="text-swiss-muted">
              {zh ? "开放库与联网未检出" : "Unfound in DB & web"}
            </div>
          )}
          {bk === "SYSTEM_ERROR" && (
            <div className="text-rose-800">
              {!e.parse_ok
                ? zh
                  ? "BibTeX 语法错误"
                  : "BibTeX syntax error"
                : zh
                ? "网络/检索未完成"
                : "Check incomplete"}
            </div>
          )}
          {bk === "PASS" && (
            <div className="text-swiss-muted truncate max-w-[200px]">
              {e.cited_version_id || "—"}
            </div>
          )}
        </td>
        <td
          className="p-2.5 font-mono text-[11px] border-r border-swiss-border align-top"
          onClick={(ev) => ev.stopPropagation()}
        >
          <div className="flex flex-wrap gap-1.5">
            {e.evidence.slice(0, 3).map((ev) =>
              ev.record_url ? (
                <button
                  key={ev.evidence_id}
                  onClick={() => api.openExternalUrl(ev.record_url!)}
                  className="underline hover:text-swiss-vermilion inline-flex items-center gap-0.5"
                >
                  {ev.provider}
                  <ExternalLink className="w-2.5 h-2.5" />
                </button>
              ) : (
                <span key={ev.evidence_id} className="text-swiss-muted">
                  {ev.provider}
                </span>
              )
            )}
            {e.evidence.length === 0 && (
              <span className="text-swiss-muted">—</span>
            )}
          </div>
        </td>
        <td className="p-2.5 font-mono text-[11px] border-r border-swiss-border align-top">
          {isFinished ? (
            <span
              className={`inline-block px-2 py-0.5 text-[10px] font-bold border ${
                errataInfo.tone === "fixed"
                  ? "border-emerald-700 bg-emerald-50 text-emerald-900"
                  : errataInfo.tone === "deleted"
                  ? "border-rose-700 bg-rose-50 text-rose-900"
                  : errataInfo.tone === "kept"
                  ? "border-swiss-ink bg-swiss-paper text-swiss-ink"
                  : errataInfo.tone === "pending"
                  ? "border-amber-500 bg-amber-50 text-amber-900"
                  : "border-transparent text-swiss-muted font-normal"
              }`}
            >
              {errataInfo.text}
            </span>
          ) : (
            <span className="text-swiss-muted">—</span>
          )}
        </td>
        <td className="p-2.5 text-center font-mono align-top">
          <span className="underline font-bold hover:text-swiss-vermilion">
            {bk === "PASS" ? (zh ? "查看/原文" : "Inspect") : zh ? "勘误处理" : "Errata"}
          </span>
        </td>
      </tr>
    );
  }
);

interface DuplicateGroupCardProps {
  group: DuplicateGroupView;
  entryMap: Map<string, EntryVerificationResult>;
  runId: string;
  revision: number;
  lang: Language;
  onRefreshAll: () => Promise<void>;
  onInspectEntry: (entryId: string) => void;
}

const DuplicateGroupCard: React.FC<DuplicateGroupCardProps> = ({
  group: g,
  entryMap,
  runId,
  revision,
  lang,
  onRefreshAll,
  onInspectEntry,
}) => {
  const zh = lang === "zh-CN";
  const defaultKeep =
    g.kept_entry_id ||
    g.recommended_keep_entry_id ||
    g.members[0]?.entry_id ||
    "";
  const [keepId, setKeepId] = useState<string>(defaultKeep);
  const [busy, setBusy] = useState(false);

  React.useEffect(() => {
    setKeepId(
      g.kept_entry_id ||
        g.recommended_keep_entry_id ||
        g.members[0]?.entry_id ||
        ""
    );
  }, [g.kept_entry_id, g.recommended_keep_entry_id, g.members]);

  const applyGroupAction = async (
    mode: "MERGE_GROUP" | "KEEP_ALL_GROUP" | "RESET"
  ) => {
    setBusy(true);
    try {
      await api.applyErrata({
        run_id: runId,
        expected_revision: revision,
        target_type: "DUPLICATE_GROUP",
        target_id: g.group_id,
        mode,
        keep_entry_id: mode === "MERGE_GROUP" ? keepId : null,
      });
      await onRefreshAll();
    } finally {
      setBusy(false);
    }
  };

  const isMerged = g.review_state === "ACCEPTED";
  const isKeptAll = g.review_state === "REJECTED";
  const keptBibkey =
    g.members.find((m) => m.entry_id === (g.kept_entry_id || keepId))?.bibkey ||
    "";

  return (
    <div className="border-2 border-swiss-ink bg-white p-4 space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-swiss-border pb-2.5">
        <div className="space-y-0.5">
          <div className="flex flex-wrap items-center gap-2 font-mono text-xs">
            <span className="px-2 py-0.5 bg-swiss-klein text-white font-bold">
              {g.group_kind === "DUPLICATE_BIBKEY"
                ? zh
                  ? "相同 BibKey 冲突"
                  : "Duplicate BibKey"
                : g.group_kind === "MULTIPLE_VERSIONS"
                ? zh
                  ? "同文献多版本并存"
                  : "Multiple Versions Cited"
                : zh
                ? "重复引用同一文献"
                : "Duplicate Citation"}
            </span>
            <span className="font-bold text-swiss-ink">{g.basis}</span>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2 font-mono text-xs">
          {isMerged && (
            <span className="px-2 py-0.5 bg-emerald-700 text-white font-bold">
              {zh
                ? `✓ 已合并（保留 ${keptBibkey}，其余从导出 .bib 移除）`
                : `✓ Merged (Kept ${keptBibkey})`}
            </span>
          )}
          {isKeptAll && (
            <span className="px-2 py-0.5 bg-swiss-ink text-white font-bold">
              {zh ? "✓ 不合并（全部保留）" : "✓ Kept All Separate"}
            </span>
          )}
          {(isMerged || isKeptAll) && (
            <button
              disabled={busy}
              onClick={() => applyGroupAction("RESET")}
              className="px-2 py-0.5 border border-swiss-border hover:border-swiss-ink inline-flex items-center gap-1"
            >
              <RotateCcw className="w-3 h-3" />
              {zh ? "重置" : "Reset"}
            </button>
          )}
        </div>
      </div>

      {/* Side-by-Side Member Entries */}
      <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
        {g.members.map((m) => {
          const fullEntry = entryMap.get(m.entry_id);
          const isChosenKeep = keepId === m.entry_id;
          const isRemovedByMerge = isMerged && g.kept_entry_id !== m.entry_id;
          return (
            <div
              key={m.entry_id}
              onClick={() => setKeepId(m.entry_id)}
              className={`border p-3 cursor-pointer transition space-y-2 ${
                isRemovedByMerge
                  ? "border-rose-300 bg-rose-50/40 opacity-75"
                  : isChosenKeep
                  ? "border-2 border-swiss-ink bg-swiss-paper"
                  : "border-swiss-border hover:border-swiss-ink"
              }`}
            >
              <div className="flex items-center justify-between gap-2 font-mono text-xs">
                <label className="inline-flex items-center gap-2 font-bold cursor-pointer">
                  <input
                    type="radio"
                    name={`keep-${g.group_id}`}
                    checked={isChosenKeep}
                    onChange={() => setKeepId(m.entry_id)}
                    className="accent-black"
                  />
                  <span className={isRemovedByMerge ? "line-through" : ""}>
                    #{m.ordinal} · {m.bibkey}
                  </span>
                  {g.recommended_keep_entry_id === m.entry_id && (
                    <span className="px-1.5 py-0.2 bg-amber-100 border border-amber-500 text-[10px] text-amber-900">
                      {zh ? "推荐保留（信息更全）" : "Recommended Keep"}
                    </span>
                  )}
                </label>

                <button
                  type="button"
                  onClick={(ev) => {
                    ev.stopPropagation();
                    onInspectEntry(m.entry_id);
                  }}
                  className="underline text-[11px] hover:text-swiss-vermilion"
                >
                  {zh ? "编辑原文/详情 →" : "Edit / Details →"}
                </button>
              </div>

              {fullEntry && (
                <pre className="p-2 bg-zinc-900 text-zinc-100 font-mono text-[11px] overflow-x-auto max-h-40 whitespace-pre-wrap">
                  {fullEntry.errata_state?.mode === "MANUAL_BIBTEX" &&
                  fullEntry.errata_state.custom_bibtex
                    ? fullEntry.errata_state.custom_bibtex
                    : fullEntry.raw_bibtex}
                </pre>
              )}
            </div>
          );
        })}
      </div>

      {/* Group Merge Action Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 pt-1 font-mono text-xs">
        <span className="text-swiss-muted text-[11px]">
          {zh
            ? `当前点选保留: ${
                g.members.find((m) => m.entry_id === keepId)?.bibkey || "—"
              }（合并后其余 ${g.members.length - 1} 条将从导出 .bib 中自动剔除）`
            : `Selected to keep: ${
                g.members.find((m) => m.entry_id === keepId)?.bibkey || "—"
              } (other ${g.members.length - 1} entries will be removed from exported .bib)`}
        </span>
        <div className="flex flex-wrap items-center gap-2">
          <button
            disabled={busy || !keepId}
            onClick={() => applyGroupAction("MERGE_GROUP")}
            className="px-3 py-1.5 bg-swiss-ink text-white font-bold hover:bg-swiss-klein transition inline-flex items-center gap-1.5 disabled:opacity-50"
          >
            <Trash2 className="w-3.5 h-3.5" />
            {zh ? "接受合并（保留所选，删去重复项）" : "Accept Merge (Remove Others)"}
          </button>
          <button
            disabled={busy}
            onClick={() => applyGroupAction("KEEP_ALL_GROUP")}
            className="px-3 py-1.5 border border-swiss-ink bg-white hover:bg-swiss-paper font-bold transition disabled:opacity-50"
          >
            {zh ? "不合并，全部保留" : "Keep All Separate"}
          </button>
        </div>
      </div>
    </div>
  );
};

export const WorkspacePage: React.FC<WorkspacePageProps> = ({
  lang,
  run,
  entries,
  duplicates,
  events,
  onRefreshAll,
  onFilteredIdsChange,
  onCloneNewSources,
}) => {
  const t = UI_TEXT[lang];
  const zh = lang === "zh-CN";

  const [category, setCategory] = useState<CategoryKey>("ALL");
  const [unhandledOnly, setUnhandledOnly] = useState(false);
  const [showLogs, setShowLogs] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const deferredSearchQuery = useDeferredValue(searchQuery);
  const [sortByRisk, setSortByRisk] = useState(false);
  const [selectedEntryId, setSelectedEntryId] = useState<string | null>(null);

  const handleSelectEntry = useCallback((entryId: string) => {
    setSelectedEntryId(entryId);
  }, []);

  const entryMap = useMemo(() => {
    const m = new Map<string, EntryVerificationResult>();
    for (const e of entries) {
      m.set(e.entry_id, e);
    }
    return m;
  }, [entries]);

  // Actionable duplicate groups (exclude weak near-duplicates that aren't true duplicates unless confirmed)
  const actionableDuplicateGroups = useMemo(
    () =>
      duplicates.filter(
        (g) =>
          g.group_kind === "DUPLICATE_VERSION" ||
          g.group_kind === "DUPLICATE_BIBKEY" ||
          g.group_kind === "MULTIPLE_VERSIONS" ||
          g.group_kind === "LOCAL_SUSPECTED"
      ),
    [duplicates]
  );

  // Single-source-of-truth fixed category counts & unhandled counts
  const stats = useMemo(() => {
    const totalByCat: Record<CategoryKey, number> = {
      ALL: entries.length,
      PASS: 0,
      FIELD_ISSUE: 0,
      FORMAL_UPGRADE: 0,
      DUPLICATE: 0,
      AMBIGUOUS: 0,
      NOT_FOUND: 0,
      SYSTEM_ERROR: 0,
    };
    const unhandledByCat: Record<CategoryKey, number> = {
      ALL: 0,
      PASS: 0,
      FIELD_ISSUE: 0,
      FORMAL_UPGRADE: 0,
      DUPLICATE: 0,
      AMBIGUOUS: 0,
      NOT_FOUND: 0,
      SYSTEM_ERROR: 0,
    };
    let r1 = 0;
    let r2 = 0;
    let handledCount = 0;
    let totalIssues = 0;

    for (const e of entries) {
      if (e.stage !== "FINISHED" && e.stage !== "CANCELLED" && e.parse_ok) {
        continue;
      }
      if (e.adjudicated_by === "LLM") r2 += 1;
      else if (e.adjudicated_by === "HUMAN") handledCount += 1;
      else r1 += 1;

      const bk = normalizeEntryBucket(e);
      totalByCat[bk] += 1;
      if (bk !== "PASS") {
        totalIssues += 1;
        if (!e.errata_state?.handled) {
          unhandledByCat[bk] += 1;
          unhandledByCat.ALL += 1;
        }
      }
    }

    const unhandledDupGroups = actionableDuplicateGroups.filter(
      (g) => g.review_state === "PENDING"
    ).length;

    return {
      totalByCat,
      unhandledByCat,
      unhandledDupGroups,
      r1,
      r2,
      handledCount,
      totalIssues,
    };
  }, [entries, actionableDuplicateGroups]);

  const filteredEntries = useMemo(() => {
    let list = entries;
    if (category !== "ALL") {
      list = list.filter(
        (e) =>
          (e.stage === "FINISHED" || e.stage === "CANCELLED" || !e.parse_ok) &&
          normalizeEntryBucket(e) === category
      );
    }
    if (unhandledOnly) {
      list = list.filter(
        (e) => normalizeEntryBucket(e) !== "PASS" && !e.errata_state?.handled
      );
    }
    if (deferredSearchQuery.trim()) {
      const q = deferredSearchQuery.trim().toLowerCase();
      list = list.filter((e) => {
        const title = (e.normalized_fields.title || "").toLowerCase();
        const author = (e.normalized_fields.author || "").toLowerCase();
        return (
          e.bibkey.toLowerCase().includes(q) ||
          title.includes(q) ||
          author.includes(q)
        );
      });
    }
    if (sortByRisk) {
      list = [...list].sort(
        (a, b) =>
          (RISK_PRIORITY[a.primary_status] || 99) -
            (RISK_PRIORITY[b.primary_status] || 99) || a.ordinal - b.ordinal
      );
    }
    return list;
  }, [entries, category, unhandledOnly, deferredSearchQuery, sortByRisk]);

  const filteredDuplicateGroups = useMemo(() => {
    let list = actionableDuplicateGroups;
    if (unhandledOnly) {
      list = list.filter((g) => g.review_state === "PENDING");
    }
    if (deferredSearchQuery.trim()) {
      const q = deferredSearchQuery.trim().toLowerCase();
      list = list.filter((g) =>
        g.members.some(
          (m) =>
            m.bibkey.toLowerCase().includes(q) ||
            m.title.toLowerCase().includes(q)
        )
      );
    }
    return list;
  }, [actionableDuplicateGroups, unhandledOnly, deferredSearchQuery]);

  // Inform App header of active filter scope for "Filtered PDF Export"
  React.useEffect(() => {
    const isFiltered =
      category !== "ALL" || unhandledOnly || Boolean(searchQuery.trim());
    if (!isFiltered) {
      onFilteredIdsChange(null, null);
    } else {
      const parts: string[] = [];
      if (category !== "ALL") parts.push(`category=${category}`);
      if (unhandledOnly) parts.push("unhandled=true");
      if (searchQuery.trim()) parts.push(`q="${searchQuery.trim()}"`);
      onFilteredIdsChange(
        filteredEntries.map((e) => e.entry_id),
        parts.join(", ")
      );
    }
  }, [filteredEntries, category, unhandledOnly, searchQuery, onFilteredIdsChange]);

  const selectedEntry = useMemo(
    () => entries.find((e) => e.entry_id === selectedEntryId) || null,
    [entries, selectedEntryId]
  );

  const totalN = run.counts.total;
  const pct =
    totalN > 0 ? Math.min(100, (run.counts.processed / totalN) * 100) : 0;

  const navCategories: Array<{
    key: CategoryKey;
    label: string;
    countLabel: string;
    allDone: boolean;
  }> = [
    {
      key: "ALL",
      label: zh ? "全部条目" : "All",
      countLabel: `${totalN}`,
      allDone: false,
    },
    {
      key: "PASS",
      label: labelEvalBucket("PASS", lang),
      countLabel: `${stats.totalByCat.PASS}`,
      allDone: false,
    },
    {
      key: "FIELD_ISSUE",
      label: labelEvalBucket("FIELD_ISSUE", lang),
      countLabel: `${stats.totalByCat.FIELD_ISSUE}`,
      allDone:
        stats.totalByCat.FIELD_ISSUE > 0 &&
        stats.unhandledByCat.FIELD_ISSUE === 0,
    },
    {
      key: "FORMAL_UPGRADE",
      label: labelEvalBucket("FORMAL_UPGRADE", lang),
      countLabel: `${stats.totalByCat.FORMAL_UPGRADE}`,
      allDone:
        stats.totalByCat.FORMAL_UPGRADE > 0 &&
        stats.unhandledByCat.FORMAL_UPGRADE === 0,
    },
    {
      key: "DUPLICATE",
      label: labelEvalBucket("DUPLICATE", lang),
      countLabel: zh
        ? `${actionableDuplicateGroups.length} 组`
        : `${actionableDuplicateGroups.length} grp`,
      allDone:
        actionableDuplicateGroups.length > 0 && stats.unhandledDupGroups === 0,
    },
    {
      key: "AMBIGUOUS",
      label: labelEvalBucket("AMBIGUOUS", lang),
      countLabel: `${stats.totalByCat.AMBIGUOUS}`,
      allDone:
        stats.totalByCat.AMBIGUOUS > 0 && stats.unhandledByCat.AMBIGUOUS === 0,
    },
    {
      key: "NOT_FOUND",
      label: labelEvalBucket("NOT_FOUND", lang),
      countLabel: `${stats.totalByCat.NOT_FOUND}`,
      allDone:
        stats.totalByCat.NOT_FOUND > 0 && stats.unhandledByCat.NOT_FOUND === 0,
    },
    {
      key: "SYSTEM_ERROR",
      label: labelEvalBucket("SYSTEM_ERROR", lang),
      countLabel: `${stats.totalByCat.SYSTEM_ERROR}`,
      allDone:
        stats.totalByCat.SYSTEM_ERROR > 0 &&
        stats.unhandledByCat.SYSTEM_ERROR === 0,
    },
  ];

  return (
    <div className="max-w-[1440px] mx-auto px-6 py-5 space-y-4">
      {run.is_sample && (
        <div className="px-3 py-1.5 bg-amber-50 border border-amber-500 text-amber-900 text-xs font-mono font-bold">
          {t.sampleBanner}
        </div>
      )}

      {/* Top Progress & Stage-3 Summary Header */}
      <div className="border-2 border-swiss-ink bg-white p-4 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3 flex-wrap">
            <span className="font-mono font-extrabold text-base">
              {run.file_name}
            </span>
            <span className="px-2 py-0.5 text-xs font-mono bg-swiss-ink text-white font-bold">
              r{run.revision} · {run.status}
            </span>
            <span className="text-xs font-mono text-swiss-muted">
              {zh
                ? `核验进度 ${run.counts.processed} / ${totalN} · R1 规则 ${stats.r1} · R2 LLM联网 ${stats.r2} · 阶段三人工已勘误 ${stats.handledCount}（剩余待处理 ${stats.unhandledByCat.ALL}）`
                : `Verified ${run.counts.processed} / ${totalN} · R1 Rule ${stats.r1} · R2 LLM ${stats.r2} · Stage-3 Handled ${stats.handledCount} (Remaining ${stats.unhandledByCat.ALL})`}
            </span>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 text-xs font-mono">
            {run.status === "RUNNING" && (
              <button
                onClick={() =>
                  api.controlRun(run.run_id, "PAUSE").then(onRefreshAll)
                }
                className="px-2.5 py-1 border border-swiss-ink hover:bg-swiss-ink hover:text-white inline-flex items-center gap-1"
              >
                <Pause className="w-3.5 h-3.5" />
                {t.pause}
              </button>
            )}
            {run.status === "PAUSED" && (
              <button
                onClick={() =>
                  api.controlRun(run.run_id, "RESUME").then(onRefreshAll)
                }
                className="px-2.5 py-1 border border-swiss-ink bg-swiss-ink text-white inline-flex items-center gap-1"
              >
                <Play className="w-3.5 h-3.5" />
                {t.resume}
              </button>
            )}
            {(run.status === "RUNNING" || run.status === "PAUSED") && (
              <button
                onClick={() =>
                  api.controlRun(run.run_id, "CANCEL").then(onRefreshAll)
                }
                className="px-2.5 py-1 border border-swiss-vermilion text-swiss-vermilion hover:bg-swiss-vermilion hover:text-white inline-flex items-center gap-1"
              >
                <Square className="w-3.5 h-3.5" />
                {t.cancel}
              </button>
            )}
            <button
              onClick={() =>
                api.controlRun(run.run_id, "RETRY_FAILED").then(onRefreshAll)
              }
              className="px-2.5 py-1 border border-swiss-border hover:border-swiss-ink inline-flex items-center gap-1"
            >
              <RotateCw className="w-3.5 h-3.5" />
              {t.retryFailed}
            </button>
            <button
              onClick={() =>
                api.controlRun(run.run_id, "REFRESH_VERSIONS").then(onRefreshAll)
              }
              className="px-2.5 py-1 border border-swiss-border hover:border-swiss-ink inline-flex items-center gap-1"
            >
              <RefreshCw className="w-3.5 h-3.5" />
              {t.refreshVersions}
            </button>
            <button
              onClick={onCloneNewSources}
              className="px-2.5 py-1 border border-swiss-border hover:border-swiss-ink inline-flex items-center gap-1"
            >
              <GitBranch className="w-3.5 h-3.5" />
              {t.rerunNewSources}
            </button>
          </div>
        </div>

        <div className="w-full h-2 bg-zinc-100 border border-swiss-ink">
          <div
            className="h-full bg-swiss-ink transition-all duration-200"
            style={{ width: `${pct}%` }}
          />
        </div>
      </div>

      {/* SINGLE-LAYER UNIFIED NAVIGATION & FILTER BAR (Zero overlapping tag clutter!) */}
      <div className="border-2 border-swiss-ink bg-white p-3 flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-1.5 font-mono text-xs">
          {navCategories.map((cat) => {
            const active = !showLogs && category === cat.key;
            return (
              <button
                key={cat.key}
                onClick={() => {
                  setShowLogs(false);
                  setCategory(cat.key);
                }}
                className={`px-3 py-1.5 border transition inline-flex items-center gap-1.5 ${
                  active
                    ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                    : "border-swiss-border bg-white hover:border-swiss-ink"
                }`}
              >
                <span>{cat.label}</span>
                <span
                  className={`px-1.5 py-0.2 text-[11px] font-bold ${
                    active
                      ? "bg-white/20 text-white"
                      : "bg-swiss-paper text-swiss-ink"
                  }`}
                >
                  {cat.countLabel}
                </span>
                {cat.allDone && (
                  <Check
                    className={`w-3.5 h-3.5 ${
                      active ? "text-emerald-300" : "text-emerald-700"
                    }`}
                  />
                )}
              </button>
            );
          })}
        </div>

        <div className="flex flex-wrap items-center gap-2 font-mono text-xs">
          <button
            onClick={() => setUnhandledOnly(!unhandledOnly)}
            className={`px-2.5 py-1.5 border transition font-bold ${
              unhandledOnly
                ? "border-swiss-vermilion bg-swiss-vermilion text-white"
                : "border-swiss-border bg-white hover:border-swiss-ink"
            }`}
          >
            {zh
              ? `仅看未处理 (${stats.unhandledByCat.ALL})`
              : `Unhandled Only (${stats.unhandledByCat.ALL})`}
          </button>

          <div className="relative">
            <Search className="w-3.5 h-3.5 absolute left-2.5 top-2 text-swiss-muted" />
            <input
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder={t.searchPlaceholder}
              className="pl-8 pr-3 py-1 border border-swiss-ink text-xs w-52 focus:outline-none"
            />
          </div>

          {category !== "DUPLICATE" && !showLogs && (
            <button
              onClick={() => setSortByRisk(!sortByRisk)}
              className="px-2.5 py-1 border border-swiss-border hover:border-swiss-ink"
            >
              {sortByRisk ? t.sortRiskOrder : t.sortSourceOrder}
            </button>
          )}

          <button
            onClick={() => setShowLogs(!showLogs)}
            className={`px-2.5 py-1 border inline-flex items-center gap-1 ${
              showLogs
                ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                : "border-swiss-border hover:border-swiss-ink text-swiss-muted"
            }`}
          >
            <FileText className="w-3.5 h-3.5" />
            {t.tabLogs} ({events.length})
          </button>
        </div>
      </div>

      {/* MAIN VIEW AREA: 1) Event Logs, 2) Grouped Side-by-Side Duplicates, or 3) Unified Entry Table */}
      {showLogs ? (
        <div className="border-2 border-swiss-ink bg-white overflow-x-auto">
          <table className="w-full text-xs font-mono border-collapse">
            <thead>
              <tr className="border-b-2 border-swiss-ink bg-swiss-paper text-left">
                <th className="p-2.5 border-r border-swiss-border">Seq</th>
                <th className="p-2.5 border-r border-swiss-border">Time</th>
                <th className="p-2.5 border-r border-swiss-border">Event</th>
                <th className="p-2.5 border-r border-swiss-border">Entry</th>
                <th className="p-2.5">Payload</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-swiss-border">
              {events
                .slice()
                .reverse()
                .slice(0, 200)
                .map((ev) => (
                  <tr key={ev.seq} className="hover:bg-swiss-paper">
                    <td className="p-2 border-r border-swiss-border">{ev.seq}</td>
                    <td className="p-2 border-r border-swiss-border text-swiss-muted">
                      {ev.at.slice(11, 19)}
                    </td>
                    <td className="p-2 border-r border-swiss-border font-bold">
                      {ev.type}
                    </td>
                    <td className="p-2 border-r border-swiss-border">
                      {ev.entry_id || "—"}
                    </td>
                    <td className="p-2 text-[11px] break-all">
                      {JSON.stringify(ev.payload)}
                    </td>
                  </tr>
                ))}
            </tbody>
          </table>
        </div>
      ) : category === "DUPLICATE" ? (
        <div className="space-y-4">
          {filteredDuplicateGroups.length === 0 ? (
            <div className="border-2 border-swiss-ink bg-white p-8 text-center font-mono text-xs text-swiss-muted">
              {unhandledOnly
                ? zh
                  ? "所有重复引用组均已处理完毕。"
                  : "All duplicate citation groups have been handled."
                : zh
                ? "当前文件未检出重复引用条目。"
                : "No duplicate citation groups detected."}
            </div>
          ) : (
            filteredDuplicateGroups.map((g) => (
              <DuplicateGroupCard
                key={g.group_id}
                group={g}
                entryMap={entryMap}
                runId={run.run_id}
                revision={run.revision}
                lang={lang}
                onRefreshAll={onRefreshAll}
                onInspectEntry={handleSelectEntry}
              />
            ))
          )}
        </div>
      ) : (
        <div className="border-2 border-swiss-ink bg-white overflow-x-auto">
          <table className="w-full text-xs border-collapse">
            <thead>
              <tr className="border-b-2 border-swiss-ink bg-swiss-paper font-mono text-left">
                <th className="p-2.5 border-r border-swiss-border w-36">
                  # / BibKey
                </th>
                <th className="p-2.5 border-r border-swiss-border">
                  {zh ? "题名与作者" : "Title & Authors"}
                </th>
                <th className="p-2.5 border-r border-swiss-border w-36">
                  {zh ? "评估分类" : "Category"}
                </th>
                <th className="p-2.5 border-r border-swiss-border w-52">
                  {zh ? "具体问题 / 版本线索" : "Issue / Edition Note"}
                </th>
                <th className="p-2.5 border-r border-swiss-border w-36">
                  {zh ? "官方出处" : "Official Links"}
                </th>
                <th className="p-2.5 border-r border-swiss-border w-44">
                  {zh ? "阶段三勘误状态" : "Stage-3 Errata"}
                </th>
                <th className="p-2.5 w-24 text-center">
                  {zh ? "操作" : "Action"}
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-swiss-border">
              {filteredEntries.map((e) => (
                <EntryTableRow
                  key={e.entry_id}
                  entry={e}
                  selected={selectedEntryId === e.entry_id}
                  lang={lang}
                  onSelect={handleSelectEntry}
                />
              ))}
              {filteredEntries.length === 0 && (
                <tr>
                  <td
                    colSpan={7}
                    className="p-8 text-center font-mono text-swiss-muted"
                  >
                    {zh
                      ? "当前分类或筛选条件下没有匹配的条目。"
                      : "No entries match the current category or filter."}
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      )}

      {/* Stage-3 Interactive Errata & Evidence Drawer */}
      {selectedEntry && (
        <EntryDrawer
          entry={selectedEntry}
          lang={lang}
          currentRevision={run.revision}
          onClose={() => setSelectedEntryId(null)}
          onDecisionApplied={onRefreshAll}
        />
      )}
    </div>
  );
};
