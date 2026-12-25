import React, { useEffect, useState } from "react";
import { Trash2, FolderOpen, FileDown } from "lucide-react";
import { Language, RunOverview } from "../types";
import { api } from "../ipc";

interface HistoryPageProps {
  lang: Language;
  onOpenRun: (run: RunOverview) => void;
}

export const HistoryPage: React.FC<HistoryPageProps> = ({ lang, onOpenRun }) => {
  const zh = lang === "zh-CN";
  const [runs, setRuns] = useState<RunOverview[]>([]);
  const [showSamples, setShowSamples] = useState(false);
  const [query, setQuery] = useState("");
  const [onlyWithIssues, setOnlyWithIssues] = useState(false);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);

  const load = async () => {
    const list = await api.listRuns(showSamples);
    setRuns(list);
  };

  useEffect(() => {
    load();
  }, [showSamples]);

  const filtered = runs.filter((r) => {
    if (query.trim() && !r.file_name.toLowerCase().includes(query.trim().toLowerCase())) {
      return false;
    }
    if (onlyWithIssues) {
      const hasIssues =
        r.counts.pending_review_entries > 0 ||
        (r.counts.primary_status_counts["ERROR"] || 0) > 0 ||
        (r.counts.primary_status_counts["REVIEW"] || 0) > 0;
      if (!hasIssues) return false;
    }
    return true;
  });

  const handleDelete = async (runId: string) => {
    await api.deleteRun(runId);
    setConfirmDeleteId(null);
    await load();
  };

  return (
    <div className="max-w-7xl mx-auto px-6 py-8 space-y-5">
      <div className="flex flex-wrap items-end justify-between gap-4 border-b-2 border-swiss-ink pb-3">
        <div>
          <div className="text-[11px] font-mono uppercase tracking-widest text-swiss-muted">
            ARCHIVE & REVISIONS
          </div>
          <h2 className="text-xl font-bold tracking-tight mt-0.5">
            {zh ? "本地核验任务历史" : "Local Verification Run History"}
          </h2>
        </div>

        <div className="flex flex-wrap items-center gap-3 text-xs font-mono">
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={zh ? "筛选文件名..." : "Filter filename..."}
            className="px-3 py-1.5 border border-swiss-ink bg-white outline-none"
          />
          <label className="inline-flex items-center gap-1.5 cursor-pointer">
            <input
              type="checkbox"
              checked={onlyWithIssues}
              onChange={(e) => setOnlyWithIssues(e.target.checked)}
              className="accent-swiss-ink"
            />
            <span>{zh ? "仅看含待处理/错误任务" : "With Issues Only"}</span>
          </label>
          <label className="inline-flex items-center gap-1.5 cursor-pointer">
            <input
              type="checkbox"
              checked={showSamples}
              onChange={(e) => setShowSamples(e.target.checked)}
              className="accent-swiss-ink"
            />
            <span>{zh ? "包含示例演示记录" : "Show Trial Samples"}</span>
          </label>
        </div>
      </div>

      <div className="border border-swiss-ink bg-white">
        {filtered.length === 0 ? (
          <div className="p-10 text-center text-xs font-mono text-swiss-muted">
            {zh
              ? "暂无本地历史任务记录（删除任务不会影响已另存导出的 PDF 报告与凭据配置）。"
              : "No run history found. Deleting runs preserves exported PDFs and provider settings."}
          </div>
        ) : (
          <table className="w-full text-xs border-collapse font-mono">
            <thead>
              <tr className="bg-swiss-paper border-b border-swiss-ink text-left">
                <th className="p-3 border-r border-swiss-border">
                  {zh ? "时间" : "Created"}
                </th>
                <th className="p-3 border-r border-swiss-border">
                  {zh ? "文件名" : "File"}
                </th>
                <th className="p-3 border-r border-swiss-border">
                  {zh ? "状态 / 修订" : "Status / Rev"}
                </th>
                <th className="p-3 border-r border-swiss-border text-right">
                  {zh ? "总条目" : "Total"}
                </th>
                <th className="p-3 border-r border-swiss-border text-right">
                  {zh ? "待复核" : "Pending"}
                </th>
                <th className="p-3 text-right">{zh ? "操作" : "Actions"}</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-swiss-border">
              {filtered.map((r) => (
                <tr key={r.run_id} className="hover:bg-swiss-paper">
                  <td className="p-3 border-r border-swiss-border text-swiss-muted">
                    {r.created_at.slice(0, 19).replace("T", " ")}
                  </td>
                  <td className="p-3 border-r border-swiss-border font-bold">
                    {r.file_name}
                    {r.is_sample && (
                      <span className="ml-2 px-1.5 py-0.5 text-[10px] bg-amber-100 border border-amber-500">
                        SAMPLE
                      </span>
                    )}
                  </td>
                  <td className="p-3 border-r border-swiss-border">
                    {r.status} · <strong>r{r.revision}</strong>
                  </td>
                  <td className="p-3 border-r border-swiss-border text-right">
                    {r.counts.total}
                  </td>
                  <td
                    className={`p-3 border-r border-swiss-border text-right ${
                      r.counts.pending_review_entries > 0
                        ? "text-swiss-vermilion font-bold"
                        : ""
                    }`}
                  >
                    {r.counts.pending_review_entries}
                  </td>
                  <td className="p-3 text-right space-x-2">
                    <button
                      onClick={() => onOpenRun(r)}
                      className="px-2.5 py-1 border border-swiss-ink bg-white hover:bg-swiss-ink hover:text-white inline-flex items-center gap-1"
                    >
                      <FolderOpen className="w-3.5 h-3.5" />
                      {zh ? "打开" : "Open"}
                    </button>
                    <button
                      onClick={() =>
                        api.exportReportWithDialog({
                          runId: r.run_id,
                          fileName: r.file_name,
                          revision: r.revision,
                          format: "PDF",
                        })
                      }
                      className="px-2.5 py-1 border border-swiss-border hover:border-swiss-ink inline-flex items-center gap-1"
                    >
                      <FileDown className="w-3.5 h-3.5" />
                      PDF
                    </button>
                    {confirmDeleteId === r.run_id ? (
                      <button
                        onClick={() => handleDelete(r.run_id)}
                        className="px-2.5 py-1 bg-swiss-vermilion text-white font-bold"
                      >
                        {zh ? "确认删除?" : "Confirm?"}
                      </button>
                    ) : (
                      <button
                        onClick={() => setConfirmDeleteId(r.run_id)}
                        className="px-2 py-1 text-swiss-muted hover:text-swiss-vermilion inline-flex items-center"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
};
