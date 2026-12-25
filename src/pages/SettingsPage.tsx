import React, { useState } from "react";
import {
  ExternalLink,
  Eye,
  EyeOff,
  CheckCircle2,
  Trash2,
  ArrowLeft,
  RefreshCw,
  Database,
  Sparkles,
} from "lucide-react";
import { Language, LlmSettingsView, ProviderStatusView, ProviderTestResponse } from "../types";
import { api } from "../ipc";

interface SettingsPageProps {
  lang: Language;
  providers: ProviderStatusView[];
  llmSettings: LlmSettingsView | null;
  focusProvider?: string | null;
  onRefreshProviders: () => Promise<void>;
  onReturnToTask: () => void;
}

export const SettingsPage: React.FC<SettingsPageProps> = ({
  lang,
  providers,
  llmSettings,
  focusProvider,
  onRefreshProviders,
  onReturnToTask,
}) => {
  const zh = lang === "zh-CN";
  const [inputs, setInputs] = useState<Record<string, string>>({});
  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const [testing, setTesting] = useState<Record<string, boolean>>({});
  const [testResults, setTestResults] = useState<
    Record<string, ProviderTestResponse>
  >({});
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [mailto, setMailto] = useState(
    providers.find((p) => p.provider === "crossref")?.contact_email || ""
  );
  const [banner, setBanner] = useState<string | null>(null);
  const [syncingAcl, setSyncingAcl] = useState(false);

  // Round-2 Opt-in OpenAI-Compatible LLM Settings state
  const [llmBaseUrl, setLlmBaseUrl] = useState(
    llmSettings?.base_url || "https://api.openai.com/v1"
  );
  const [llmModel, setLlmModel] = useState(llmSettings?.model || "gpt-4o-mini");
  const [llmKeyInput, setLlmKeyInput] = useState("");
  const [llmDefaultOn, setLlmDefaultOn] = useState(
    llmSettings ? llmSettings.enabled_by_default || !llmSettings.available : true
  );
  const [llmReveal, setLlmReveal] = useState(false);
  const [llmTesting, setLlmTesting] = useState(false);
  const [llmTestRes, setLlmTestRes] = useState<ProviderTestResponse | null>(null);

  React.useEffect(() => {
    if (llmSettings) {
      setLlmBaseUrl(llmSettings.base_url);
      setLlmModel(llmSettings.model);
      setLlmDefaultOn(llmSettings.available ? llmSettings.enabled_by_default : true);
    }
  }, [llmSettings]);

  const handleSaveLlm = async (clearKey = false) => {
    try {
      const effectiveDefaultOn =
        !clearKey && llmKeyInput.trim().length > 0 ? true : llmDefaultOn;
      await api.saveLlmSettings({
        enabled_by_default: effectiveDefaultOn,
        base_url: llmBaseUrl.trim(),
        model: llmModel.trim(),
        api_key: clearKey ? null : llmKeyInput.trim() || null,
        clear_api_key: clearKey,
      });
      setLlmKeyInput("");
      await onRefreshProviders();
      setBanner(
        clearKey
          ? zh
            ? "已清除本地加密保存的 LLM API Key。"
            : "Cleared stored LLM API Key."
          : zh
          ? "已加密保存第 2 轮疑难边界 LLM 接口配置。"
          : "Saved Round-2 Edge-Case LLM configuration."
      );
    } catch (e: unknown) {
      setBanner(String(e));
    }
  };

  const handleTestLlm = async () => {
    setLlmTesting(true);
    try {
      const res = await api.testLlm({
        baseUrl: llmBaseUrl.trim(),
        model: llmModel.trim(),
        apiKey: llmKeyInput.trim() || null,
      });
      setLlmTestRes(res);
      await onRefreshProviders();
    } catch (e: unknown) {
      setBanner(String(e));
    } finally {
      setLlmTesting(false);
    }
  };

  const keyManagedProviders = providers.filter((p) =>
    ["openalex", "semantic_scholar", "ieee"].includes(p.provider)
  );

  const handleTest = async (prov: string) => {
    setTesting({ ...testing, [prov]: true });
    try {
      const candidate = inputs[prov]?.trim() || null;
      const res = await api.testProvider(prov, candidate);
      setTestResults({ ...testResults, [prov]: res });
      await onRefreshProviders();
    } catch (e: unknown) {
      setBanner(String(e));
    } finally {
      setTesting({ ...testing, [prov]: false });
    }
  };

  const handleSaveKey = async (prov: string) => {
    const val = (inputs[prov] || "").trim();
    if (!val) return;
    try {
      const wasVerified = testResults[prov]?.state === "VALID";
      const fp = await api.saveCredential(prov, val, wasVerified);
      setInputs({ ...inputs, [prov]: "" });
      await onRefreshProviders();
      setBanner(
        zh
          ? `已使用系统当前用户凭据保护加密保存 ${prov} 密钥 (${fp})。注：不会自动开启您曾手动关闭的来源。`
          : `Encrypted and saved ${prov} API key (${fp}) via OS user vault.`
      );
    } catch (e: unknown) {
      setBanner(String(e));
    }
  };

  const handleDeleteKey = async (prov: string) => {
    await api.deleteCredential(prov);
    setConfirmDelete(null);
    await onRefreshProviders();
    setBanner(
      zh
        ? `已立即移除 ${prov} 密钥，后续请求不再发送该凭据。`
        : `Deleted ${prov} credential; subsequent requests will no longer use it.`
    );
  };

  const handleSaveMailto = async () => {
    const enabled = providers
      .filter((p) => p.user_enabled)
      .map((p) => p.provider);
    await api.saveDefaults(enabled, mailto);
    await onRefreshProviders();
    setBanner(
      zh
        ? "已更新 Crossref Polite Pool 联系邮箱（公开接口无需 API Key）。"
        : "Saved Crossref Polite Pool contact email."
    );
  };

  const handleSyncAcl = async () => {
    setSyncingAcl(true);
    setBanner(null);
    try {
      await api.refreshAclIndex(null);
      await onRefreshProviders();
      setBanner(
        zh
          ? "ACL Anthology 本地只读索引已下载校验并原子切换完成。"
          : "ACL Anthology local SQLite index rebuilt, verified, and swapped."
      );
    } catch (e: unknown) {
      setBanner(
        zh
          ? `索引更新失败，已保留原可用快照库：${String(e)}`
          : `Index update failed; previous working snapshot preserved: ${String(e)}`
      );
    } finally {
      setSyncingAcl(false);
    }
  };

  const handleClearCache = async () => {
    const cnt = await api.clearCache(null);
    setBanner(
      zh
        ? `已清理 ${cnt} 条检索响应缓存（未影响已保存密钥与历史报告）。`
        : `Cleared ${cnt} cached provider responses (credentials and run history untouched).`
    );
  };

  const guideSteps: Record<string, { zh: string; en: string }> = {
    openalex: {
      zh: "登录 OpenAlex → Settings → API key 复制密钥。未配置时支持匿名调用（额度较低）；配置后后端使用 Authorization: Bearer 认证。",
      en: "Sign in to OpenAlex → Settings → API key. Anonymous mode remains available with lower daily quota; configured keys use Authorization: Bearer.",
    },
    semantic_scholar: {
      zh: "前往官方 API 页提交用途申请 API Key。等待获批期间仍支持匿名补查；配置后后端通过 x-api-key 请求头按授权限速。",
      en: "Request an API Key on Semantic Scholar's API portal. Anonymous fallback remains active while awaiting approval; configured keys use x-api-key.",
    },
    ieee: {
      zh: "在 IEEE 开发者门户注册并申请 Metadata API 权限，在 My Account 获取密钥。仅在实际发送请求时注入参数，日志与报告全程脱敏移除。",
      en: "Register on IEEE Developer Portal and enable Metadata API in My Account. Injected only on outbound wire requests and redacted from all logs/reports.",
    },
  };

  return (
    <div className="max-w-5xl mx-auto px-6 py-8 space-y-8">
      <div className="flex flex-wrap items-center justify-between gap-4 border-b-2 border-swiss-ink pb-3">
        <div>
          <div className="text-[11px] font-mono uppercase tracking-widest text-swiss-muted">
            SETTINGS / PROVIDERS & PROTECTED CREDENTIALS
          </div>
          <h2 className="text-xl font-bold tracking-tight mt-0.5">
            {zh
              ? "检索服务与 API Key 安全引导"
              : "Retrieval Services & API Key Setup"}
          </h2>
        </div>
        <button
          onClick={onReturnToTask}
          className="px-4 py-2 text-xs font-mono font-bold border border-swiss-ink bg-white hover:bg-swiss-ink hover:text-white transition inline-flex items-center gap-1.5"
        >
          <ArrowLeft className="w-3.5 h-3.5" />
          {zh ? "返回任务（保留已选文件与来源）" : "Return to Task"}
        </button>
      </div>

      {banner && (
        <div className="p-3 border border-swiss-ink bg-white text-xs font-mono flex items-center justify-between">
          <span>{banner}</span>
          <button onClick={() => setBanner(null)}>×</button>
        </div>
      )}

      {/* Round-2 Opt-In OpenAI-Compatible Edge-Case LLM Card */}
      <div
        className={`border bg-white p-5 space-y-4 ${
          focusProvider === "llm_assist"
            ? "border-2 border-swiss-vermilion"
            : "border-swiss-ink"
        }`}
      >
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <div className="flex items-center gap-2.5 flex-wrap">
              <Sparkles className="w-4 h-4 text-swiss-vermilion" />
              <h3 className="text-base font-bold">
                {zh
                  ? "第 2 轮疑难边界 LLM 辅助复核（OpenAI 兼容接口 · 可选配置）"
                  : "Round-2 Edge-Case LLM Arbiter (OpenAI-Compatible · Optional)"}
              </h3>
              <span className="px-2 py-0.5 text-[11px] font-mono border border-swiss-ink">
                {llmSettings?.available
                  ? zh
                    ? "已就绪"
                    : "READY"
                  : zh
                  ? "未启用 (纯规则运行)"
                  : "OFF (Pure Rules)"}
              </span>
              {llmSettings?.key_fingerprint && (
                <span className="text-xs font-mono text-emerald-700 font-bold">
                  {zh ? "已存密文: " : "Stored: "}
                  {llmSettings.key_fingerprint}
                </span>
              )}
            </div>
            <p className="text-xs text-swiss-muted mt-1">
              {zh
                ? "规则优先、全量兜底：第 1 轮确定性规则已通过的条目 0 调用；所有第 1 轮未通过的条目均自动进入第 2 轮 LLM 结合权威数据库证据做终审裁定，输出确定性结论。支持 OpenAI、DeepSeek、硅基流动、阿里百炼及本地免密 Ollama。"
                : "Rule-first, full fallback: Zero calls when Round-1 deterministic rules pass; ALL non-passing entries automatically enter Round-2 LLM adjudication over retrieved database evidence for a definitive verdict."}
            </p>
          </div>
        </div>

        {/* Quick Endpoint Presets */}
        <div className="flex flex-wrap items-center gap-1.5 text-[11px] font-mono">
          <span className="text-swiss-muted mr-1">
            {zh ? "快捷预设:" : "Presets:"}
          </span>
          {[
            ["OpenAI", "https://api.openai.com/v1", "gpt-4o-mini"],
            ["DeepSeek", "https://api.deepseek.com/v1", "deepseek-chat"],
            ["硅基流动 SiliconFlow", "https://api.siliconflow.cn/v1", "Qwen/Qwen2.5-7B-Instruct"],
            ["阿里百炼 Bailian", "https://dashscope.aliyuncs.com/compatible-mode/v1", "qwen-plus"],
            ["Ollama (本地免 Key)", "http://localhost:11434/v1", "qwen2.5:7b"],
          ].map(([label, url, mdl]) => (
            <button
              key={label}
              type="button"
              onClick={() => {
                setLlmBaseUrl(url);
                setLlmModel(mdl);
              }}
              className="px-2 py-0.5 border border-swiss-border bg-swiss-paper hover:border-swiss-ink"
            >
              {label}
            </button>
          ))}
        </div>

        <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5 text-xs font-mono">
          <div>
            <label className="block text-[10px] text-swiss-muted uppercase mb-1">
              Base URL
            </label>
            <input
              type="text"
              value={llmBaseUrl}
              onChange={(e) => setLlmBaseUrl(e.target.value)}
              placeholder="https://api.deepseek.com/v1"
              className="w-full px-3 py-2 border border-swiss-ink outline-none"
            />
          </div>
          <div>
            <label className="block text-[10px] text-swiss-muted uppercase mb-1">
              Model Name
            </label>
            <input
              type="text"
              value={llmModel}
              onChange={(e) => setLlmModel(e.target.value)}
              placeholder="deepseek-chat"
              className="w-full px-3 py-2 border border-swiss-ink outline-none"
            />
          </div>
          <div>
            <label className="block text-[10px] text-swiss-muted uppercase mb-1">
              API Key ({zh ? "本地加密 · Ollama 免填" : "Encrypted · Optional for Ollama"})
            </label>
            <div className="relative">
              <input
                type={llmReveal ? "text" : "password"}
                value={llmKeyInput}
                onChange={(e) => setLlmKeyInput(e.target.value)}
                placeholder={
                  llmSettings?.key_fingerprint
                    ? `${zh ? "留空保持现有密钥" : "Leave empty to keep"} (${llmSettings.key_fingerprint})`
                    : "sk-..."
                }
                className="w-full pl-3 pr-8 py-2 border border-swiss-ink outline-none"
              />
              <button
                type="button"
                onClick={() => setLlmReveal(!llmReveal)}
                className="absolute right-2 top-2 text-swiss-muted hover:text-swiss-ink"
              >
                {llmReveal ? <EyeOff className="w-4 h-4" /> : <Eye className="w-4 h-4" />}
              </button>
            </div>
          </div>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-3 pt-1">
          <label className="inline-flex items-center gap-2 text-xs font-mono cursor-pointer">
            <input
              type="checkbox"
              checked={llmDefaultOn}
              onChange={(e) => setLlmDefaultOn(e.target.checked)}
              className="accent-swiss-ink"
            />
            <span>
              {zh
                ? "新建核验任务时默认勾选“第 2 轮疑难边界 LLM 复核”"
                : "Enable Round-2 Edge-Case LLM by default on new runs"}
            </span>
          </label>

          <div className="flex flex-wrap items-center gap-2 text-xs font-mono">
            <button
              disabled={llmTesting}
              onClick={handleTestLlm}
              className="px-3.5 py-2 border border-swiss-ink bg-white hover:bg-swiss-paper"
            >
              {llmTesting
                ? zh
                  ? "测试中..."
                  : "Testing..."
                : zh
                ? "测试 LLM 连接"
                : "Test LLM"}
            </button>
            <button
              onClick={() => handleSaveLlm(false)}
              className="px-4 py-2 font-bold bg-swiss-ink text-white hover:bg-swiss-vermilion inline-flex items-center gap-1"
            >
              <CheckCircle2 className="w-3.5 h-3.5" />
              {zh ? "保存 LLM 配置" : "Save LLM Config"}
            </button>
            {llmSettings?.has_api_key && (
              <button
                onClick={() => handleSaveLlm(true)}
                className="px-2.5 py-2 border border-swiss-border text-swiss-muted hover:text-swiss-vermilion"
                title={zh ? "清除已存密钥" : "Clear stored key"}
              >
                <Trash2 className="w-3.5 h-3.5" />
              </button>
            )}
          </div>
        </div>

        {(llmTestRes || llmSettings?.last_test_message) && (
          <div className="text-xs font-mono p-2.5 bg-swiss-paper border border-swiss-border">
            {llmTestRes
              ? `${llmTestRes.tested_at.slice(0, 19)} · [${llmTestRes.state}] ${
                  zh ? llmTestRes.message_zh : llmTestRes.message_en
                }`
              : `${llmSettings?.last_test_at?.slice(0, 19) || ""} · ${
                  llmSettings?.last_test_message
                }`}
          </div>
        )}
      </div>

      {/* Guided API Key Cards (Sec 2.4) */}
      <div className="space-y-4">
        {keyManagedProviders.map((p) => {
          const isFocused = focusProvider === p.provider;
          const tr = testResults[p.provider];
          return (
            <div
              key={p.provider}
              className={`border bg-white p-5 space-y-4 ${
                isFocused
                  ? "border-2 border-swiss-vermilion"
                  : "border-swiss-ink"
              }`}
            >
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div>
                  <div className="flex items-center gap-2.5">
                    <h3 className="text-base font-bold">
                      {zh ? p.display_name_zh : p.display_name_en}
                    </h3>
                    <span className="px-2 py-0.5 text-[11px] font-mono border border-swiss-ink">
                      {p.credential_state}
                    </span>
                    {p.key_fingerprint && (
                      <span className="text-xs font-mono text-emerald-700 font-bold">
                        {zh ? "已存密文: " : "Stored: "}
                        {p.key_fingerprint}
                      </span>
                    )}
                  </div>
                  <p className="text-xs text-swiss-muted mt-1">
                    {zh
                      ? guideSteps[p.provider]?.zh
                      : guideSteps[p.provider]?.en}
                  </p>
                </div>

                {p.apply_url && (
                  <button
                    onClick={() => api.openExternalUrl(p.apply_url!)}
                    className="px-3 py-1.5 text-xs font-mono border border-swiss-ink hover:bg-swiss-ink hover:text-white inline-flex items-center gap-1.5"
                  >
                    {zh ? "1. 打开官方申请页" : "1. Open Official Portal"}
                    <ExternalLink className="w-3.5 h-3.5" />
                  </button>
                )}
              </div>

              {/* Masked Input -> Test -> Save -> Delete */}
              <div className="flex flex-wrap items-center gap-2">
                <div className="relative flex-1 min-w-[240px]">
                  <input
                    type={revealed[p.provider] ? "text" : "password"}
                    value={inputs[p.provider] || ""}
                    onChange={(e) =>
                      setInputs({ ...inputs, [p.provider]: e.target.value })
                    }
                    placeholder={
                      p.key_fingerprint
                        ? zh
                          ? `粘贴新 Key 以替换现有凭据 (${p.key_fingerprint})...`
                          : `Paste new key to replace (${p.key_fingerprint})...`
                        : zh
                        ? "2. 在此粘贴官方获取的 API Key（本地加密，禁止明文回读）..."
                        : "2. Paste API Key here (encrypted locally, never readable in plaintext)..."
                    }
                    className="w-full pl-3 pr-9 py-2 text-xs font-mono border border-swiss-ink outline-none"
                  />
                  <button
                    type="button"
                    onClick={() =>
                      setRevealed({
                        ...revealed,
                        [p.provider]: !revealed[p.provider],
                      })
                    }
                    className="absolute right-2.5 top-2 text-swiss-muted hover:text-swiss-ink"
                  >
                    {revealed[p.provider] ? (
                      <EyeOff className="w-4 h-4" />
                    ) : (
                      <Eye className="w-4 h-4" />
                    )}
                  </button>
                </div>

                <button
                  disabled={testing[p.provider]}
                  onClick={() => handleTest(p.provider)}
                  className="px-3.5 py-2 text-xs font-mono border border-swiss-ink bg-white hover:bg-swiss-paper"
                >
                  {testing[p.provider]
                    ? zh
                      ? "测试中..."
                      : "Testing..."
                    : zh
                    ? "3. 测试连接"
                    : "3. Test Connection"}
                </button>

                <button
                  disabled={!inputs[p.provider]?.trim()}
                  onClick={() => handleSaveKey(p.provider)}
                  className="px-4 py-2 text-xs font-mono font-bold bg-swiss-ink text-white disabled:opacity-40 hover:bg-swiss-vermilion inline-flex items-center gap-1"
                >
                  <CheckCircle2 className="w-3.5 h-3.5" />
                  {zh ? "4. 加密保存" : "4. Encrypt & Save"}
                </button>

                {p.key_fingerprint &&
                  (confirmDelete === p.provider ? (
                    <button
                      onClick={() => handleDeleteKey(p.provider)}
                      className="px-3 py-2 text-xs font-mono font-bold bg-swiss-vermilion text-white"
                    >
                      {zh ? "确认立即删除?" : "Confirm Delete?"}
                    </button>
                  ) : (
                    <button
                      onClick={() => setConfirmDelete(p.provider)}
                      className="px-2.5 py-2 text-xs font-mono border border-swiss-border text-swiss-muted hover:text-swiss-vermilion"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  ))}
              </div>

              {(tr || p.last_test_message) && (
                <div className="text-xs font-mono p-2.5 bg-swiss-paper border border-swiss-border">
                  {tr
                    ? `${tr.tested_at.slice(0, 19)} · [${tr.state}] ${
                        zh ? tr.message_zh : tr.message_en
                      }`
                    : `${p.last_test_at?.slice(0, 19) || ""} · ${
                        p.last_test_message
                      }`}
                </div>
              )}
            </div>
          );
        })}
      </div>

      {/* Public APIs & Local ACL Index Maintenance (Sec 2.3 & 2.4) */}
      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
        <div className="border border-swiss-ink bg-white p-5 space-y-3">
          <h3 className="text-sm font-bold">
            {zh
              ? "公开免密接口 (Crossref / DBLP / DataCite / arXiv / Europe PMC / Open Library)"
              : "Public Keyless Endpoints (Crossref / DBLP / DataCite / arXiv / Europe PMC / Open Library)"}
          </h3>
          <p className="text-xs text-swiss-muted">
            {zh
              ? "上述四项公开学术接口无需注册或填写 API Key。Crossref 可选填学术联系邮箱进入官方礼貌池（Polite Pool），不与 API Key 混用。"
              : "No API Key or registration required. Optionally provide a contact email for Crossref's Polite Pool."}
          </p>
          <div className="flex items-center gap-2">
            <input
              type="email"
              value={mailto}
              onChange={(e) => setMailto(e.target.value)}
              placeholder="researcher@university.edu (Optional Crossref mailto)"
              className="flex-1 px-3 py-1.5 text-xs font-mono border border-swiss-ink outline-none"
            />
            <button
              onClick={handleSaveMailto}
              className="px-3 py-1.5 text-xs font-mono border border-swiss-ink bg-swiss-ink text-white"
            >
              {zh ? "保存邮箱" : "Save"}
            </button>
          </div>
        </div>

        <div className="border border-swiss-ink bg-white p-5 space-y-3">
          <h3 className="text-sm font-bold">
            {zh
              ? "ACL Anthology 本地索引与缓存维护"
              : "ACL Local Index & Response Cache"}
          </h3>
          <p className="text-xs text-swiss-muted">
            {zh
              ? "内置精简快照开箱即用，平时核验只读秒查不弹窗。点击“同步最新全量索引”将在临时库构建校验成功后原子替换，失败继续沿用旧库。"
              : "Read-only local SQLite snapshot runs offline without prompts. Sync rebuilds in a temp DB and swaps atomically."}
          </p>
          <div className="flex flex-wrap items-center gap-2 pt-1">
            <button
              disabled={syncingAcl}
              onClick={handleSyncAcl}
              className="px-3 py-1.5 text-xs font-mono border border-swiss-ink hover:bg-swiss-ink hover:text-white inline-flex items-center gap-1.5"
            >
              <RefreshCw
                className={`w-3.5 h-3.5 ${syncingAcl ? "animate-spin" : ""}`}
              />
              {syncingAcl
                ? zh
                  ? "正在下载构建..."
                  : "Rebuilding..."
                : zh
                ? "在线同步 ACL 全量索引"
                : "Sync Latest ACL Index"}
            </button>
            <button
              onClick={handleClearCache}
              className="px-3 py-1.5 text-xs font-mono border border-swiss-border hover:border-swiss-ink inline-flex items-center gap-1.5"
            >
              <Database className="w-3.5 h-3.5" />
              {zh ? "清空 HTTP 缓存" : "Clear HTTP Cache"}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
