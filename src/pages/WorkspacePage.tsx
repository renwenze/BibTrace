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
  labelEvalBucket,
  labelExistence,
  labelReviewState,
  labelTag,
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

interface EntryTableRowProps {
  entry: EntryVerificationResult;
  selected: boolean;
  lang: Language;
  onSelect: (entryId: string) => void;
}

const EntryTableRow = React.memo<EntryTableRowProps>(
  ({ entry: e, selected, lang, onSelect }) => {
    const zh = lang === "zh-CN";
    const missCnt = e.missing_core.length + e.partial_fields.length;
    const errCnt = e.incorrect_fields.length + e.disputed_fields.length;
    const isFinished =
      e.stage === "FINISHED" || e.stage === "CANCELLED" || !e.parse_ok;
    const bk = e.eval_bucket || "SYSTEM_ERROR";
    const isHighRisk =
      isFinished &&
      (bk === "FIELD_ISSUE" ||
        bk === "NOT_FOUND" ||
        bk === "AMBIGUOUS" ||
        !e.parse_ok);
    const dupPeerAction = e.recommended_actions.find((a) =>
      a.includes("重复引用")
    );

    return (
      <tr
        onClick={() => onSelect(e.entry_id)}
        className={`cursor-pointer hover:bg-swiss-paper transition ${
          selected ? "bg-amber-50/60" : ""
        }`}
      >
        <td className="p-2.5 font-mono border-r border-swiss-border align-top">
          <div className="font-bold">
            #{e.ordinal} / {e.bibkey}
          </div>
          <div className="text-[10px] text-swiss-muted">
            L{e.start_line}–L{e.end_line} · @{e.raw_entry_type}
          </div>
        </td>
        <td className="p-2.5 border-r border-swiss-border align-top">
          <div className="font-semibold leading-snug">
            {e.normalized_fields.title ||
              (zh ? "(无标题/解析失败)" : "(No Title / Parse Error)")}
          </div>
          <div className="text-[11px] text-swiss-muted truncate max-w-md mt-0.5">
            {e.normalized_fields.author || e.normalized_fields.editor || "—"}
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
                  : bk === "VERSION_OR_DUPLICATE"
                  ? "border-swiss-klein bg-swiss-klein text-white"
                  : "border-swiss-ink bg-swiss-paper text-swiss-ink"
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
        <td className="p-2.5 font-mono border-r border-swiss-border align-top">
          {labelExistence(e.existence, lang)}
        </td>
        <td
          className={`p-2.5 font-mono text-right border-r border-swiss-border align-top ${
            missCnt > 0 ? "font-bold text-amber-700" : "text-swiss-muted"
          }`}
        >
          {e.stage === "FINISHED" ? missCnt : "—"}
        </td>
        <td
          className={`p-2.5 font-mono text-right border-r border-swiss-border align-top ${
            errCnt > 0 ? "font-bold text-swiss-vermilion" : "text-swiss-muted"
          }`}
        >
          {e.stage === "FINISHED" ? errCnt : "—"}
        </td>
        <td className="p-2.5 font-mono text-[11px] border-r border-swiss-border align-top space-y-0.5">
          {e.formal_version_id && e.formal_version_id !== e.cited_version_id ? (
            <div className="text-swiss-klein font-semibold">
              {zh ? "可升级正式版: " : "Formal: "}
              {e.formal_version_id}
            </div>
          ) : (
            <div>
              {e.cited_version_id ||
                (e.stage === "QUEUED"
                  ? zh
                    ? "等待核验…"
                    : "Queued…"
                  : e.stage === "RETRIEVING"
                  ? zh
                    ? "检索中…"
                    : "Checking…"
                  : "—")}
            </div>
          )}
          {dupPeerAction && (
            <div className="text-swiss-klein font-semibold text-[10px]">
              {dupPeerAction}
            </div>
          )}
          {e.needs_review && (
            <div className="text-swiss-vermilion text-[10px]">
              {labelReviewState(e.review_state, lang)}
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
        <td className="p-2.5 text-center font-mono align-top">
          <span className="underline">{zh ? "展开" : "Inspect"}</span>
        </td>
      </tr>
    );
  }
);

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

  const [tab, setTab] = useState<
    "all" | "review" | "conflicts" | "duplicates" | "logs"
  >("all");
  const [bucketFilter, setBucketFilter] = useState<EvaluationBucket | null>(null);
  const [tagFilter, setTagFilter] = useState<string | null>(null);
  const [coexistNewerPreprintOnly, setCoexistNewerPreprintOnly] =
    useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const deferredSearchQuery = useDeferredValue(searchQuery);
  const [sortByRisk, setSortByRisk] = useState(false);
  const [selectedEntryId, setSelectedEntryId] = useState<string | null>(null);

  const handleSelectEntry = useCallback((entryId: string) => {
    setSelectedEntryId(entryId);
  }, []);

  const filteredEntries = useMemo(() => {
    let list = entries;
    if (bucketFilter) {
      list = list.filter(
        (e) =>
          (e.stage === "FINISHED" || e.stage === "CANCELLED") &&
          (e.eval_bucket || "SYSTEM_ERROR") === bucketFilter
      );
    }
    if (tagFilter) {
      list = list.filter((e) => e.tags.includes(tagFilter));
    }
    if (coexistNewerPreprintOnly) {
      list = list.filter((e) =>
        e.reason_codes.includes("NEWER_PREPRINT_AFTER_FORMAL")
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
  }, [
    entries,
    bucketFilter,
    tagFilter,
    coexistNewerPreprintOnly,
    searchQuery,
    sortByRisk,
  ]);

  // Keep parent informed of active filter scope for "Filtered Export" (Sec 7.4)
  React.useEffect(() => {
    const isFiltered =
      Boolean(bucketFilter) ||
      Boolean(tagFilter) ||
      coexistNewerPreprintOnly ||
      Boolean(searchQuery.trim());
    if (!isFiltered) {
      onFilteredIdsChange(null, null);
    } else {
      const parts: string[] = [];
      if (bucketFilter) parts.push(`outcome=${bucketFilter}`);
      if (tagFilter) parts.push(`tag=${tagFilter}`);
      if (coexistNewerPreprintOnly) parts.push("post_formal_preprint=true");
      if (searchQuery.trim()) parts.push(`q="${searchQuery.trim()}"`);
      onFilteredIdsChange(
        filteredEntries.map((e) => e.entry_id),
        parts.join(", ")
      );
    }
  }, [
    filteredEntries,
    bucketFilter,
    tagFilter,
    coexistNewerPreprintOnly,
    searchQuery,
  ]);

  const selectedEntry = useMemo(
    () => entries.find((e) => e.entry_id === selectedEntryId) || null,
    [entries, selectedEntryId]
  );

  const totalN = run.counts.total;
  const pct =
    totalN > 0 ? Math.min(100, (run.counts.processed / totalN) * 100) : 0;

  const bucketChips: EvaluationBucket[] = [
    "PASS",
    "FIELD_ISSUE",
    "VERSION_OR_DUPLICATE",
    "AMBIGUOUS",
    "NOT_FOUND",
    "SYSTEM_ERROR",
  ];

  const bucketCounts = useMemo(() => {
    if (
      run.counts.eval_bucket_counts &&
      Object.keys(run.counts.eval_bucket_counts).length > 0
    ) {
      return run.counts.eval_bucket_counts;
    }
    const map: Record<string, number> = {};
    for (const e of entries) {
      if (e.stage === "FINISHED") {
        const b = e.eval_bucket || "SYSTEM_ERROR";
        map[b] = (map[b] || 0) + 1;
      }
    }
    return map;
  }, [run.counts.eval_bucket_counts, entries]);

  const roundCounts = run.counts.adjudicated_by_counts || {};

  const pendingEntries = entries.filter(
    (e) => e.review_state === "PENDING" || e.review_state === "DEFERRED"
  );
  const conflictEntries = entries.filter(
    (e) =>
      e.conflicts.length > 0 ||
      e.versions.length > 1 ||
      (coexistNewerPreprintOnly &&
        e.reason_codes.includes("NEWER_PREPRINT_AFTER_FORMAL"))
  );

  const quickEntryDecision = async (entryId: string, action: string) => {
    await api.recordDecision({
      run_id: run.run_id,
      expected_revision: run.revision,
      target_type: "ENTRY",
      target_id: entryId,
      entry_id: entryId,
      action,
    });
    await onRefreshAll();
  };

  const quickDupDecision = async (groupId: string, action: string) => {
    await api.recordDecision({
      run_id: run.run_id,
      expected_revision: run.revision,
      target_type: "DUPLICATE_GROUP",
      target_id: groupId,
      action,
    });
    await onRefreshAll();
  };

  return (
    <div className="max-w-[1440px] mx-auto px-6 py-5 space-y-4">
      {run.is_sample && (
        <div className="px-3 py-1.5 bg-amber-50 border border-amber-500 text-amber-900 text-xs font-mono font-bold">
          {t.sampleBanner}
        </div>
      )}

      {/* Top Conservation Progress & Control Header (Sec 7.1) */}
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
                ? `进度: 已处理 ${run.counts.processed} / ${totalN} （排队 ${run.counts.queued} · 运行中 ${run.counts.active} · 待重试 ${run.counts.retry_wait} · 已取消 ${run.counts.cancelled}）`
                : `Processed ${run.counts.processed} / ${totalN} (Queued ${run.counts.queued} · Active ${run.counts.active} · Retry ${run.counts.retry_wait} · Cancelled ${run.counts.cancelled})`}
            </span>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 text-xs font-mono">
            {run.status === "RUNNING" && (
              <button
                onClick={() => api.controlRun(run.run_id, "PAUSE").then(onRefreshAll)}
                className="px-2.5 py-1 border border-swiss-ink hover:bg-swiss-ink hover:text-white inline-flex items-center gap-1"
              >
                <Pause className="w-3.5 h-3.5" />
                {t.pause}
              </button>
            )}
            {run.status === "PAUSED" && (
              <button
                onClick={() => api.controlRun(run.run_id, "RESUME").then(onRefreshAll)}
                className="px-2.5 py-1 border border-swiss-ink bg-swiss-ink text-white inline-flex items-center gap-1"
              >
                <Play className="w-3.5 h-3.5" />
                {t.resume}
              </button>
            )}
            {(run.status === "RUNNING" || run.status === "PAUSED") && (
              <button
                onClick={() => api.controlRun(run.run_id, "CANCEL").then(onRefreshAll)}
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

        {/* Deterministic Progress Bar */}
        <div className="w-full h-2.5 bg-zinc-100 border border-swiss-ink">
          <div
            className="h-full bg-swiss-ink transition-all duration-200"
            style={{ width: `${pct}%` }}
          />
        </div>

        {/* Converged 5+1 Final Evaluation Outcome Filter Chips + 3-Round Adjudication Provenance */}
        <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-[11px] font-mono text-swiss-muted mr-1">
              {zh ? "最终评估结论:" : "Final Outcome:"}
            </span>
            {bucketChips.map((bk) => {
              const cnt = bucketCounts[bk] || 0;
              if (bk === "SYSTEM_ERROR" && cnt === 0 && bucketFilter !== bk) {
                return null;
              }
              const active = bucketFilter === bk;
              return (
                <button
                  key={bk}
                  onClick={() => setBucketFilter(active ? null : bk)}
                  className={`px-2.5 py-0.5 text-xs font-mono border transition ${
                    active
                      ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                      : cnt > 0
                      ? "border-swiss-ink bg-white hover:bg-swiss-paper"
                      : "border-swiss-border text-swiss-muted"
                  }`}
                >
                  {labelEvalBucket(bk, lang)}: <strong>{cnt}</strong>
                </button>
              );
            })}

            {(bucketFilter || tagFilter || coexistNewerPreprintOnly) && (
              <button
                onClick={() => {
                  setBucketFilter(null);
                  setTagFilter(null);
                  setCoexistNewerPreprintOnly(false);
                }}
                className="px-2 py-0.5 text-xs font-mono underline text-swiss-vermilion"
              >
                {zh ? "清除筛选" : "Clear Filters"}
              </button>
            )}
          </div>

          <div className="text-[11px] font-mono text-swiss-muted flex items-center gap-2">
            <span>
              {zh ? "三轮裁决分布:" : "3-Round Provenance:"}{" "}
              <strong>R1 {zh ? "规则" : "Rule"} {roundCounts.RULE || 0}</strong> ·{" "}
              <strong>R2 LLM {roundCounts.LLM || 0}</strong> ·{" "}
              <strong>R3 {zh ? "人工" : "Human"} {roundCounts.HUMAN || 0}</strong>
            </span>
          </div>
        </div>

        {/* Stackable Overlay Tags */}
        {Object.keys(run.counts.tag_counts).length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-[11px] font-mono text-swiss-muted mr-1">
              {zh ? "叠加问题标签:" : "Issue Tags:"}
            </span>
            {Object.entries(run.counts.tag_counts).map(([tag, cnt]) => {
              const active = tagFilter === tag;
              return (
                <button
                  key={tag}
                  onClick={() => setTagFilter(active ? null : tag)}
                  className={`px-2 py-0.5 text-[11px] font-mono border ${
                    active
                      ? "border-swiss-vermilion bg-swiss-vermilion text-white font-bold"
                      : "border-swiss-border bg-swiss-paper hover:border-swiss-ink"
                  }`}
                >
                  {labelTag(tag, lang)} ({cnt})
                </button>
              );
            })}
          </div>
        )}
      </div>

      {/* 5 Workspace Sub-Tabs Navigation + Search & Order Bar */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b-2 border-swiss-ink pb-2">
        <div className="flex items-center gap-1 font-mono text-xs">
          {(
            [
              ["all", `${t.tabAll} (${filteredEntries.length})`],
              ["review", `${t.tabReview} (${pendingEntries.length})`],
              ["conflicts", `${t.tabConflicts} (${conflictEntries.length})`],
              [
                "duplicates",
                `${t.tabDuplicates} (${run.counts.same_version_dup_groups}/${run.counts.same_version_dup_entries}/${run.counts.reducible_entries})`,
              ],
              ["logs", `${t.tabLogs} (${events.length})`],
            ] as const
          ).map(([key, label]) => (
            <button
              key={key}
              onClick={() => setTab(key)}
              className={`px-3 py-1.5 border border-b-0 transition ${
                tab === key
                  ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                  : "border-transparent hover:border-swiss-border"
              }`}
            >
              {label}
            </button>
          ))}
        </div>

        <div className="flex items-center gap-2 text-xs font-mono">
          <div className="relative">
            <Search className="w-3.5 h-3.5 absolute left-2.5 top-2 text-swiss-muted" />
            <input
              type="search"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder={t.searchPlaceholder}
              className="pl-8 pr-3 py-1 border border-swiss-ink bg-white w-64 outline-none"
            />
          </div>
          <button
            onClick={() => setSortByRisk(!sortByRisk)}
            className="px-2.5 py-1 border border-swiss-ink bg-white hover:bg-swiss-paper"
          >
            {sortByRisk ? t.sortRiskOrder : t.sortSourceOrder}
          </button>
        </div>
      </div>

      {/* TAB 1: ALL RESULTS TABLE (Sec 7.2) */}
      {tab === "all" && (
        <div className="border border-swiss-ink bg-white overflow-x-auto">
          {filteredEntries.length === 0 ? (
            <div className="p-10 text-center text-xs font-mono text-swiss-muted">
              {totalN === 0
                ? zh
                  ? "当前 .bib 文件不包含任何文献条目（空状态）。"
                  : "Empty .bib file (0 literature entries)."
                : zh
                ? "当前筛选条件下无匹配条目。"
                : "No entries match active filters."}
            </div>
          ) : (
            <table className="w-full text-xs border-collapse">
              <thead>
                <tr className="bg-swiss-paper border-b border-swiss-ink font-mono text-[11px]">
                  <th className="p-2.5 text-left border-r border-swiss-border w-36">
                    {zh ? "序号 / BibKey" : "# / BibKey"}
                  </th>
                  <th className="p-2.5 text-left border-r border-swiss-border">
                    {zh ? "题名与作者" : "Title & Authors"}
                  </th>
                  <th className="p-2.5 text-left border-r border-swiss-border w-44">
                    {zh ? "评估结论 / 轮次" : "Outcome / Round"}
                  </th>
                  <th className="p-2.5 text-left border-r border-swiss-border w-24">
                    {zh ? "存在性" : "Existence"}
                  </th>
                  <th className="p-2.5 text-right border-r border-swiss-border w-14">
                    {zh ? "缺失" : "Miss"}
                  </th>
                  <th className="p-2.5 text-right border-r border-swiss-border w-14">
                    {zh ? "错误" : "Err"}
                  </th>
                  <th className="p-2.5 text-left border-r border-swiss-border w-52">
                    {zh ? "版本与冲突" : "Version & Conflicts"}
                  </th>
                  <th className="p-2.5 text-left border-r border-swiss-border w-44">
                    {zh ? "核验来源链接" : "Evidence Links"}
                  </th>
                  <th className="p-2.5 text-center w-20">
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
              </tbody>
            </table>
          )}
        </div>
      )}

      {/* TAB 2: PENDING HUMAN REVIEW (Distinguishing Must Disambiguate vs Suggested Review, Sec 5.2 & 7.1) */}
      {tab === "review" && (
        <div className="space-y-3">
          {pendingEntries.length === 0 ? (
            <div className="border border-swiss-ink bg-white p-8 text-center text-xs font-mono text-swiss-muted">
              {zh
                ? "当前没有待人工复核的文献条目。"
                : "Zero pending human review items."}
            </div>
          ) : (
            pendingEntries.map((e) => (
              <div
                key={e.entry_id}
                className="border border-swiss-ink bg-white p-4 flex flex-wrap items-start justify-between gap-4"
              >
                <div className="space-y-1 max-w-3xl">
                  <div className="flex items-center gap-2 text-xs font-mono">
                    <span
                      className={`px-1.5 py-0.5 font-bold ${
                        e.must_disambiguate ||
                        e.conflicts.some((c) => c.state === "OPEN")
                          ? "bg-swiss-vermilion text-white"
                          : "bg-swiss-ink text-white"
                      }`}
                    >
                      {e.must_disambiguate ||
                      e.conflicts.some((c) => c.state === "OPEN")
                        ? zh
                          ? "必须消歧"
                          : "MUST DISAMBIGUATE"
                        : zh
                        ? "建议复核"
                        : "SUGGESTED REVIEW"}
                    </span>
                    <span className="font-bold">
                      #{e.ordinal} · {e.bibkey}
                    </span>
                    {e.basis_changed && (
                      <span className="text-swiss-vermilion font-bold">
                        [{zh ? "重查后依据已变化" : "Basis Changed"}]
                      </span>
                    )}
                  </div>
                  <div className="font-bold text-sm">
                    {e.normalized_fields.title || e.bibkey}
                  </div>
                  <div className="text-xs font-mono text-swiss-muted">
                    {zh ? "所引" : "Cited"}: {e.cited_version_id || "—"} ·{" "}
                    {zh ? "最新" : "Latest"}: {e.latest_version_id || "—"} ·{" "}
                    {zh ? "正式版" : "Formal"}: {e.formal_version_id || "—"}
                  </div>
                  <div className="text-xs text-swiss-ink">
                    {e.recommended_actions.join("；") ||
                      e.reason_codes.join(", ")}
                  </div>
                </div>

                <div className="flex items-center gap-2 text-xs font-mono">
                  <button
                    onClick={() => quickEntryDecision(e.entry_id, "ACCEPT_RECOMMENDED")}
                    className="px-3 py-1.5 bg-swiss-ink text-white font-bold hover:bg-swiss-vermilion"
                  >
                    {e.cited_version_id &&
                    e.preferred_version_id &&
                    e.cited_version_id !== e.preferred_version_id
                      ? t.acceptRecommended
                      : t.acceptFieldFixes}
                  </button>
                  <button
                    onClick={() => quickEntryDecision(e.entry_id, "KEEP_ORIGINAL")}
                    className="px-3 py-1.5 border border-swiss-ink hover:bg-swiss-paper"
                  >
                    {e.cited_version_id &&
                    e.preferred_version_id &&
                    e.cited_version_id !== e.preferred_version_id
                      ? t.keepOriginal
                      : t.keepOriginalRecord}
                  </button>
                  <button
                    onClick={() => setSelectedEntryId(e.entry_id)}
                    className="px-3 py-1.5 border border-swiss-border underline"
                  >
                    {zh ? "查看证据详情" : "Details"}
                  </button>
                </div>
              </div>
            ))
          )}
        </div>
      )}

      {/* TAB 3: VERSIONS & CONFLICTS */}
      {tab === "conflicts" && (
        <div className="space-y-3">
          <div className="flex items-center justify-between bg-white border border-swiss-border px-3 py-2 text-xs font-mono">
            <span>
              {zh
                ? "展示预印本→正式版关联、跨源元数据冲突与错引 DOI 详情"
                : "Preprint-to-formal links, cross-source disputes, and identifier mismatches"}
            </span>
            <label className="inline-flex items-center gap-2 cursor-pointer">
              <input
                type="checkbox"
                checked={coexistNewerPreprintOnly}
                onChange={(e) => setCoexistNewerPreprintOnly(e.target.checked)}
                className="accent-swiss-ink"
              />
              <span>
                {zh
                  ? "仅看“较新预印本与正式版并存”"
                  : "Filter: Newer Preprint Coexisting with Formal"}
              </span>
            </label>
          </div>

          {conflictEntries.map((e) => (
            <div
              key={e.entry_id}
              onClick={() => setSelectedEntryId(e.entry_id)}
              className="border border-swiss-ink bg-white p-4 cursor-pointer hover:bg-swiss-paper space-y-2"
            >
              <div className="flex items-center justify-between text-xs font-mono">
                <span className="font-bold">
                  #{e.ordinal} · {e.bibkey} — {e.normalized_fields.title}
                </span>
                <span>{labelReviewState(e.review_state, lang)}</span>
              </div>
              {e.conflicts.map((c) => (
                <div
                  key={c.conflict_id}
                  className="text-xs font-mono p-2 bg-rose-50/50 border-l-2 border-swiss-vermilion"
                >
                  <strong>{c.type}</strong> ({c.state}) · {c.field}: {c.reason}
                </div>
              ))}
            </div>
          ))}
        </div>
      )}

      {/* TAB 4: DUPLICATES (Sec 4.3: Group count / Involved entries / Reducible entries n-1) */}
      {tab === "duplicates" && (
        <div className="space-y-4">
          <div className="grid grid-cols-3 border border-swiss-ink bg-white divide-x divide-swiss-border font-mono">
            <div className="p-3">
              <div className="text-[10px] text-swiss-muted uppercase">
                {zh ? "已确认同版本重复组数" : "SAME-VERSION DUP GROUPS"}
              </div>
              <div className="text-xl font-bold">
                {run.counts.same_version_dup_groups}
              </div>
            </div>
            <div className="p-3">
              <div className="text-[10px] text-swiss-muted uppercase">
                {zh ? "涉及重复条目数" : "INVOLVED ENTRIES"}
              </div>
              <div className="text-xl font-bold">
                {run.counts.same_version_dup_entries}
              </div>
            </div>
            <div className="p-3 bg-swiss-paper">
              <div className="text-[10px] text-swiss-ink font-bold uppercase">
                {zh
                  ? "可减少冗余条目数 (Σ n−1)"
                  : "REDUCIBLE ENTRIES (Σ n−1)"}
              </div>
              <div className="text-xl font-extrabold text-swiss-vermilion">
                {run.counts.reducible_entries}
              </div>
            </div>
          </div>

          {duplicates.length === 0 ? (
            <div className="border border-swiss-ink bg-white p-8 text-center text-xs font-mono text-swiss-muted">
              {zh
                ? "未检测到重复 BibKey、重复版本或同作品多版本并引。"
                : "No duplicate BibKeys, duplicate versions, or multi-version groups detected."}
            </div>
          ) : (
            duplicates.map((dg) => (
              <div
                key={dg.group_id}
                className="border border-swiss-ink bg-white p-4 space-y-2.5"
              >
                <div className="flex flex-wrap items-center justify-between gap-2 font-mono text-xs">
                  <div>
                    <span className="px-2 py-0.5 bg-swiss-ink text-white font-bold mr-2">
                      {dg.group_kind}
                    </span>
                    <span>{dg.basis}</span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-swiss-muted">{dg.review_state}</span>
                    <button
                      onClick={() =>
                        quickDupDecision(dg.group_id, "CONFIRM_DUPLICATE")
                      }
                      className="px-2 py-0.5 border border-swiss-ink hover:bg-swiss-ink hover:text-white"
                    >
                      {zh ? "确认重复" : "Confirm"}
                    </button>
                    <button
                      onClick={() =>
                        quickDupDecision(dg.group_id, "EXCLUDE_DUPLICATE")
                      }
                      className="px-2 py-0.5 border border-swiss-border hover:border-swiss-vermilion"
                    >
                      {zh ? "排除" : "Exclude"}
                    </button>
                  </div>
                </div>

                <div className="divide-y divide-swiss-border border border-swiss-border text-xs font-mono">
                  {dg.members.map((m) => (
                    <div
                      key={m.entry_id}
                      onClick={() => setSelectedEntryId(m.entry_id)}
                      className="p-2 flex items-center justify-between hover:bg-swiss-paper cursor-pointer"
                    >
                      <span>
                        <strong>#{m.ordinal}</strong> · {m.bibkey} — {m.title}
                      </span>
                      <span
                        className={
                          dg.recommended_keep_entry_id === m.entry_id
                            ? "text-emerald-700 font-bold"
                            : "text-swiss-muted"
                        }
                      >
                        {dg.recommended_keep_entry_id === m.entry_id
                          ? zh
                            ? "建议保留"
                            : "RECOMMENDED KEEP"
                          : m.role}
                      </span>
                    </div>
                  ))}
                </div>
              </div>
            ))
          )}
        </div>
      )}

      {/* TAB 5: EVENT TIMELINE */}
      {tab === "logs" && (
        <div className="border border-swiss-ink bg-white divide-y divide-swiss-border font-mono text-xs max-h-[540px] overflow-y-auto">
          {events.length === 0 ? (
            <div className="p-6 text-center text-swiss-muted">
              {zh ? "暂无运行事件记录" : "No events recorded yet"}
            </div>
          ) : (
            [...events].reverse().map((ev) => (
              <div
                key={ev.seq}
                className="px-3 py-2 flex flex-wrap items-center justify-between gap-2"
              >
                <div>
                  <span className="text-swiss-muted mr-2">#{ev.seq}</span>
                  <span className="font-bold mr-2">{ev.type}</span>
                  {ev.entry_id && (
                    <span className="text-swiss-klein mr-2">[{ev.entry_id}]</span>
                  )}
                  <span className="text-swiss-muted">
                    {JSON.stringify(ev.payload)}
                  </span>
                </div>
                <span className="text-[11px] text-swiss-muted">
                  r{ev.revision} · {ev.at.slice(11, 19)}
                </span>
              </div>
            ))
          )}
        </div>
      )}

      {/* Slide-over Entry Inspector Drawer */}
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
