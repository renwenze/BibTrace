import React, { useCallback, useEffect, useRef, useState } from "react";
import { FileDown, ChevronDown } from "lucide-react";
import {
  DuplicateGroupView,
  EntryVerificationResult,
  Language,
  LlmSettingsView,
  ProviderStatusView,
  RunEvent,
  RunOverview,
} from "./types";
import { UI_TEXT } from "./i18n";
import { api, BROWSER_PREVIEW_PROVIDERS, isDesktopRuntime } from "./ipc";
import { BibTraceMark } from "./components/Logo";
import { StartPage } from "./pages/StartPage";
import { WorkspacePage } from "./pages/WorkspacePage";
import { HistoryPage } from "./pages/HistoryPage";
import { SettingsPage } from "./pages/SettingsPage";

export const App: React.FC = () => {
  const [lang, setLang] = useState<Language>("zh-CN");
  const [nav, setNav] = useState<"new" | "workspace" | "history" | "settings">(
    "new"
  );
  const [returnNav, setReturnNav] = useState<"new" | "workspace">("new");
  const [focusProvider, setFocusProvider] = useState<string | null>(null);

  const [providers, setProviders] = useState<ProviderStatusView[]>([]);
  const [selectedSources, setSelectedSources] = useState<string[]>([]);
  const [mode, setMode] = useState<"recommended" | "custom" | "local_only">(
    "recommended"
  );
  const [useHistoricalCache, setUseHistoricalCache] = useState(true);
  const [requiredFields, setRequiredFields] = useState<string[]>([
    "title",
    "author",
    "year",
    "venue",
  ]);
  const [llmSettings, setLlmSettings] = useState<LlmSettingsView | null>(null);
  const [enableLlmAssist, setEnableLlmAssist] = useState(false);
  const [importedRun, setImportedRun] = useState<RunOverview | null>(null);

  const [activeRun, setActiveRun] = useState<RunOverview | null>(null);
  const [entries, setEntries] = useState<EntryVerificationResult[]>([]);
  const [duplicates, setDuplicates] = useState<DuplicateGroupView[]>([]);
  const [events, setEvents] = useState<RunEvent[]>([]);
  const lastSeqRef = useRef<number>(0);
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const refreshInFlightRef = useRef<boolean>(false);
  const pendingRefreshRunIdRef = useRef<string | null>(null);
  const livePatchTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pendingFullEntriesRef = useRef<Map<string, EntryVerificationResult>>(new Map());
  const pendingStartedIdsRef = useRef<Set<string>>(new Set());
  const pendingEventsRef = useRef<RunEvent[]>([]);
  const pendingOverviewPatchRef = useRef<{
    run_id: string;
    revision: number;
    counts: RunOverview["counts"];
  } | null>(null);

  const [filteredExportIds, setFilteredExportIds] = useState<string[] | null>(
    null
  );
  const [filteredExportDesc, setFilteredExportDesc] = useState<string | null>(
    null
  );
  const [exportMenuOpen, setExportMenuOpen] = useState(false);
  const [toast, setToast] = useState<string | null>(null);
  const [inDesktop, setInDesktop] = useState<boolean>(true);

  const t = UI_TEXT[lang];
  const zh = lang === "zh-CN";

  const refreshProviders = useCallback(async () => {
    const desktop = isDesktopRuntime();
    setInDesktop(desktop);
    if (!desktop) {
      setProviders(BROWSER_PREVIEW_PROVIDERS);
      setSelectedSources((prev) =>
        prev.length > 0
          ? prev
          : BROWSER_PREVIEW_PROVIDERS.filter((p) => p.user_enabled).map(
              (p) => p.provider
            )
      );
      return;
    }
    try {
      const [list, defFields, llmCfg] = await Promise.all([
        api.getProviders(),
        api.getRequiredFieldsDefault(),
        api.getLlmSettings(),
      ]);
      setProviders(list);
      setSelectedSources((prev) =>
        prev.length > 0
          ? prev
          : list.filter((p) => p.user_enabled).map((p) => p.provider)
      );
      if (defFields && defFields.length > 0) {
        setRequiredFields((prev) => (prev.length > 0 ? prev : defFields));
      }
      setLlmSettings(llmCfg);
      if (llmCfg.available) {
        setEnableLlmAssist(true);
      } else {
        setEnableLlmAssist(false);
      }
    } catch (e: unknown) {
      setToast(`IPC Error: ${String(e)}`);
    }
  }, []);

  useEffect(() => {
    refreshProviders();
  }, [refreshProviders]);

  const loadWorkspaceSnapshot = useCallback(async (runId: string) => {
    const [ov, ents, dups] = await Promise.all([
      api.getRun(runId),
      api.listEntries(runId),
      api.listDuplicateGroups(runId),
    ]);
    if (ov) setActiveRun(ov);
    setEntries(ents);
    setDuplicates(dups);
  }, []);

  const scheduleCoalescedRefresh = useCallback(
    (runId: string, immediate = false) => {
      pendingRefreshRunIdRef.current = runId;
      const runFlush = async () => {
        if (refreshTimerRef.current) {
          clearTimeout(refreshTimerRef.current);
          refreshTimerRef.current = null;
        }
        const targetId = pendingRefreshRunIdRef.current;
        if (!targetId || refreshInFlightRef.current) return;
        refreshInFlightRef.current = true;
        pendingRefreshRunIdRef.current = null;
        try {
          await loadWorkspaceSnapshot(targetId);
        } finally {
          refreshInFlightRef.current = false;
          if (pendingRefreshRunIdRef.current) {
            refreshTimerRef.current = setTimeout(runFlush, 650);
          }
        }
      };

      if (immediate) {
        void runFlush();
      } else if (!refreshTimerRef.current) {
        refreshTimerRef.current = setTimeout(runFlush, 650);
      }
    },
    [loadWorkspaceSnapshot]
  );

  const flushLiveDeltaBatch = useCallback(() => {
    if (livePatchTimerRef.current) {
      clearTimeout(livePatchTimerRef.current);
      livePatchTimerRef.current = null;
    }

    const ovPatch = pendingOverviewPatchRef.current;
    pendingOverviewPatchRef.current = null;
    if (ovPatch) {
      setActiveRun((prev) =>
        prev && prev.run_id === ovPatch.run_id
          ? { ...prev, revision: ovPatch.revision, counts: ovPatch.counts }
          : prev
      );
    }

    if (pendingEventsRef.current.length > 0) {
      const batchEvs = pendingEventsRef.current;
      pendingEventsRef.current = [];
      setEvents((prev) => [...prev, ...batchEvs].slice(-200));
    }

    if (
      pendingFullEntriesRef.current.size > 0 ||
      pendingStartedIdsRef.current.size > 0
    ) {
      const fullMap = new Map(pendingFullEntriesRef.current);
      const startedSet = new Set(pendingStartedIdsRef.current);
      pendingFullEntriesRef.current.clear();
      pendingStartedIdsRef.current.clear();

      setEntries((prev) =>
        prev.map((item) => {
          const completed = fullMap.get(item.entry_id);
          if (completed) {
            return completed;
          }
          if (startedSet.has(item.entry_id) && item.stage === "QUEUED") {
            return { ...item, stage: "RETRIEVING" };
          }
          return item;
        })
      );
    }
  }, []);

  const openRunInWorkspace = useCallback(
    async (run: RunOverview) => {
      if (refreshTimerRef.current) {
        clearTimeout(refreshTimerRef.current);
        refreshTimerRef.current = null;
      }
      if (livePatchTimerRef.current) {
        clearTimeout(livePatchTimerRef.current);
        livePatchTimerRef.current = null;
      }
      pendingFullEntriesRef.current.clear();
      pendingStartedIdsRef.current.clear();
      pendingEventsRef.current = [];
      pendingOverviewPatchRef.current = null;

      setActiveRun(run);
      setEvents([]);
      lastSeqRef.current = 0;
      setNav("workspace");
      setReturnNav("workspace");
      await loadWorkspaceSnapshot(run.run_id);

      const highWater = await api.watchRun(run.run_id, 0, (ev) => {
        if (ev.seq <= lastSeqRef.current) return;
        lastSeqRef.current = ev.seq;

        if (ev.type === "source.finished") {
          return;
        }

        // Strip heavy inline `entry` payload before storing event in the UI log ring buffer
        const lightEv: RunEvent =
          ev.payload &&
          typeof ev.payload === "object" &&
          "entry" in (ev.payload as Record<string, unknown>)
            ? {
                ...ev,
                payload: {
                  ...(ev.payload as Record<string, unknown>),
                  entry: undefined,
                },
              }
            : ev;
        pendingEventsRef.current.push(lightEv);
        pendingOverviewPatchRef.current = {
          run_id: ev.run_id,
          revision: ev.revision,
          counts: ev.counts,
        };

        const inlineEntry =
          ev.payload && typeof ev.payload === "object"
            ? ((ev.payload as Record<string, unknown>).entry as
                | EntryVerificationResult
                | undefined)
            : undefined;

        if (ev.type === "entry.started" && ev.entry_id) {
          if (!pendingFullEntriesRef.current.has(ev.entry_id)) {
            pendingStartedIdsRef.current.add(ev.entry_id);
          }
        } else if (
          (ev.type === "entry.finished" || ev.type === "entry.revised") &&
          inlineEntry
        ) {
          pendingStartedIdsRef.current.delete(inlineEntry.entry_id);
          pendingFullEntriesRef.current.set(inlineEntry.entry_id, inlineEntry);
        }

        if (
          ev.type === "run.finished" ||
          ev.type === "run.cancelled" ||
          ev.type === "run.paused" ||
          (ev.type === "entry.revised" && !inlineEntry)
        ) {
          flushLiveDeltaBatch();
          scheduleCoalescedRefresh(ev.run_id, true);
          return;
        }

        if (ev.type === "entry.finished" && !inlineEntry) {
          // Replay fallback when event came from SQLite `events` table without inline entry delta
          scheduleCoalescedRefresh(ev.run_id, false);
        }

        if (!livePatchTimerRef.current) {
          livePatchTimerRef.current = setTimeout(flushLiveDeltaBatch, 110);
        }
      });
      lastSeqRef.current = Math.max(lastSeqRef.current, highWater);
    },
    [flushLiveDeltaBatch, loadWorkspaceSnapshot, scheduleCoalescedRefresh]
  );

  const handleExport = async (
    format: "PDF" | "HTML" | "JSON",
    useFilteredScope = false
  ) => {
    setExportMenuOpen(false);
    const targetRun = activeRun || importedRun;
    if (!targetRun) return;
    try {
      const savedPath = await api.exportReportWithDialog({
        runId: targetRun.run_id,
        fileName: targetRun.file_name,
        revision: targetRun.revision,
        format,
        filterEntryIds: useFilteredScope ? filteredExportIds : null,
        filterDescription: useFilteredScope ? filteredExportDesc : null,
        language: lang,
      });
      if (savedPath) {
        setToast(
          zh
            ? `已导出固定修订 r${targetRun.revision} ${format} 报告: ${savedPath}`
            : `Exported revision r${targetRun.revision} ${format} report: ${savedPath}`
        );
      }
    } catch (e: unknown) {
      setToast(String(e));
    }
  };

  const handleExportCorrectedBib = async () => {
    const targetRun = nav === "workspace" ? activeRun : importedRun;
    if (!targetRun) return;
    setExportMenuOpen(false);
    try {
      const savedPath = await api.exportCorrectedBibWithDialog({
        runId: targetRun.run_id,
        fileName: targetRun.file_name,
      });
      if (savedPath) {
        setToast(
          zh
            ? `已导出勘误后 .bib 文件: ${savedPath}`
            : `Exported corrected .bib file: ${savedPath}`
        );
      }
    } catch (e: unknown) {
      setToast(String(e));
    }
  };

  const handleCloneRunForNewSources = async () => {
    if (!activeRun) return;
    const cloned = await api.cloneRunForSources(activeRun.run_id);
    setImportedRun(cloned);
    setNav("new");
    setToast(
      zh
        ? `已基于原文件创建关联新任务 (${cloned.run_id})，原报告保留不变，请调整来源后点击开始核验。`
        : `Created linked run (${cloned.run_id}) preserving original report. Select new sources and start.`
    );
  };

  const exportableRun = nav === "workspace" ? activeRun : importedRun;

  return (
    <div className="min-h-screen flex flex-col bg-swiss-paper text-swiss-ink">
      {/* Swiss International Typographic Top Bar */}
      <header className="sticky top-0 z-30 bg-white border-b-2 border-swiss-ink px-6 h-14 flex items-center justify-between gap-4">
        <div className="flex items-center gap-6">
          <button
            onClick={() => setNav("new")}
            className="flex items-center gap-2.5 text-left group"
          >
            <BibTraceMark className="w-8 h-6 text-swiss-ink" />
            <div>
              <div className="font-extrabold text-base tracking-tight leading-none flex items-center gap-1.5">
                <span>BibTrace</span>
                <span className="text-[10px] font-mono font-bold px-1 py-0.5 border border-swiss-ink text-swiss-ink leading-none">
                  v0.6.4
                </span>
              </div>
              <div className="text-[10px] font-mono text-swiss-muted mt-0.5">
                {t.brandSubtitle}
              </div>
            </div>
          </button>

          <nav className="flex items-center gap-1 text-xs font-mono">
            <button
              onClick={() => {
                setNav("new");
                setReturnNav("new");
              }}
              className={`px-3 py-1.5 border transition ${
                nav === "new"
                  ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                  : "border-transparent hover:border-swiss-border"
              }`}
            >
              {t.navNew}
            </button>
            {activeRun && (
              <button
                onClick={() => {
                  setNav("workspace");
                  setReturnNav("workspace");
                }}
                className={`px-3 py-1.5 border transition ${
                  nav === "workspace"
                    ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                    : "border-transparent hover:border-swiss-border"
                }`}
              >
                {t.navWorkspace} ({activeRun.counts.processed}/
                {activeRun.counts.total})
              </button>
            )}
            <button
              onClick={() => setNav("history")}
              className={`px-3 py-1.5 border transition ${
                nav === "history"
                  ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                  : "border-transparent hover:border-swiss-border"
              }`}
            >
              {t.navHistory}
            </button>
            <button
              onClick={() => {
                setFocusProvider(null);
                setNav("settings");
              }}
              className={`px-3 py-1.5 border transition ${
                nav === "settings"
                  ? "border-swiss-ink bg-swiss-ink text-white font-bold"
                  : "border-transparent hover:border-swiss-border"
              }`}
            >
              {t.navSettings}
            </button>
          </nav>
        </div>

        {/* Right Controls: Export Corrected .bib + Export Statistical Report PDF + Bilingual Switch (中 / EN) */}
        <div className="flex items-center gap-2.5 font-mono text-xs">
          {exportableRun && (
            <>
              <button
                onClick={handleExportCorrectedBib}
                className="px-3.5 py-1.5 bg-swiss-klein text-white font-bold hover:bg-swiss-ink transition inline-flex items-center gap-1.5"
              >
                <FileDown className="w-3.5 h-3.5" />
                {t.exportBib}
              </button>

              <div className="relative inline-flex">
                <button
                  onClick={() => handleExport("PDF", false)}
                  className="px-3.5 py-1.5 bg-swiss-vermilion text-white font-bold hover:bg-swiss-ink transition inline-flex items-center gap-1.5"
                >
                  <FileDown className="w-3.5 h-3.5" />
                  {t.exportPdf}
                </button>
                <button
                  onClick={() => setExportMenuOpen(!exportMenuOpen)}
                  className="px-2 py-1.5 bg-swiss-ink text-white border-l border-white/30 hover:bg-swiss-vermilion"
                  aria-label="More export formats"
                >
                  <ChevronDown className="w-3.5 h-3.5" />
                </button>

                {exportMenuOpen && (
                  <div className="absolute right-0 top-9 w-64 bg-white border-2 border-swiss-ink shadow-lg z-50 divide-y divide-swiss-border text-xs">
                    <button
                      onClick={handleExportCorrectedBib}
                      className="w-full px-3 py-2 text-left hover:bg-swiss-paper font-bold text-swiss-klein"
                    >
                      .BIB · {zh ? "导出人工勘误后 .bib 文件" : "Export Corrected .bib File"}
                    </button>
                    <button
                      onClick={() => handleExport("PDF", false)}
                      className="w-full px-3 py-2 text-left hover:bg-swiss-paper font-bold"
                    >
                      PDF · {zh ? "核验与勘误过程统计报告" : "Verification & Errata Summary PDF"} ({exportableRun.counts.total})
                    </button>
                    {filteredExportIds && (
                      <button
                        onClick={() => handleExport("PDF", true)}
                        className="w-full px-3 py-2 text-left hover:bg-swiss-paper text-swiss-vermilion font-bold"
                      >
                        PDF · {t.exportScopeFiltered} ({filteredExportIds.length}/
                        {exportableRun.counts.total})
                      </button>
                    )}
                    <button
                      onClick={() => handleExport("HTML", false)}
                      className="w-full px-3 py-2 text-left hover:bg-swiss-paper"
                    >
                      HTML · {zh ? "独立离线统计报告" : "Standalone HTML Report"}
                    </button>
                  </div>
                )}
              </div>
            </>
          )}

          {/* Bilingual Toggle */}
          <div className="inline-flex border border-swiss-ink">
            <button
              onClick={() => setLang("zh-CN")}
              className={`px-2 py-1 font-bold ${
                lang === "zh-CN"
                  ? "bg-swiss-ink text-white"
                  : "bg-white text-swiss-ink"
              }`}
            >
              中
            </button>
            <button
              onClick={() => setLang("en-US")}
              className={`px-2 py-1 font-bold ${
                lang === "en-US"
                  ? "bg-swiss-ink text-white"
                  : "bg-white text-swiss-ink"
              }`}
            >
              EN
            </button>
          </div>
        </div>
      </header>

      {!inDesktop && (
        <div className="bg-amber-100 border-b-2 border-swiss-ink text-swiss-ink px-6 py-2 text-xs font-mono font-bold">
          {zh
            ? "注意：您当前打开的是浏览器前端预览页 (http://localhost:1420)，浏览器标签页无权访问本地 Rust/SQLite 后端。请切换到 macOS 程序坞（Dock）中自动弹出的独立桌面应用窗口「BibTrace」进行操作！（首次启动若终端仍在 Compiling Rust，编译完成后会自动弹出桌面窗口）"
            : "NOTE: You are viewing http://localhost:1420 in a regular web browser tab, which has no Tauri Rust/SQLite bridge. Please switch to the native 'BibTrace' desktop window in your Dock!"}
        </div>
      )}

      {toast && (
        <div className="bg-swiss-ink text-white px-6 py-2 text-xs font-mono flex items-center justify-between">
          <span className="truncate">{toast}</span>
          <button onClick={() => setToast(null)} className="ml-4 underline">
            ×
          </button>
        </div>
      )}

      {/* Main View Router */}
      <main className="flex-1">
        {nav === "new" && (
          <StartPage
            lang={lang}
            providers={providers}
            selectedSources={selectedSources}
            setSelectedSources={setSelectedSources}
            mode={mode}
            setMode={setMode}
            useHistoricalCache={useHistoricalCache}
            setUseHistoricalCache={setUseHistoricalCache}
            requiredFields={requiredFields}
            setRequiredFields={setRequiredFields}
            llmSettings={llmSettings}
            enableLlmAssist={enableLlmAssist}
            setEnableLlmAssist={setEnableLlmAssist}
            importedRun={importedRun}
            setImportedRun={setImportedRun}
            onRefreshProviders={refreshProviders}
            onOpenSettings={(prov) => {
              setFocusProvider(prov || null);
              setReturnNav("new");
              setNav("settings");
            }}
            onRunStarted={openRunInWorkspace}
          />
        )}

        {nav === "workspace" && activeRun && (
          <WorkspacePage
            lang={lang}
            run={activeRun}
            entries={entries}
            duplicates={duplicates}
            events={events}
            onRefreshAll={() => loadWorkspaceSnapshot(activeRun.run_id)}
            onFilteredIdsChange={(ids, desc) => {
              setFilteredExportIds(ids);
              setFilteredExportDesc(desc);
            }}
            onCloneNewSources={handleCloneRunForNewSources}
          />
        )}

        {nav === "history" && (
          <HistoryPage lang={lang} onOpenRun={openRunInWorkspace} />
        )}

        {nav === "settings" && (
          <SettingsPage
            lang={lang}
            providers={providers}
            llmSettings={llmSettings}
            focusProvider={focusProvider}
            onRefreshProviders={refreshProviders}
            onReturnToTask={() => setNav(returnNav)}
          />
        )}
      </main>
    </div>
  );
};

export default App;
