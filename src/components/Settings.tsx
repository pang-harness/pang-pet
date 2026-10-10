import { useCallback, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { isTauri } from "@tauri-apps/api/core";
import { WindowFrame } from "./WindowFrame";
import { ModelDownloadPanel, useModelDownload, type ModelInfo } from "./ModelDownload";
import {
  DEFAULT_SERVER_URL,
  normalizeServerUrl,
  readServerUrl,
  resetServerUrl,
  writeServerUrl,
} from "../core/clientConfig";
import { call, on } from "../shared/rpc";
import { syncPetConfig } from "../core/petConfigSync";
import { STORAGE_KEYS } from "../state/deps";
import { useServerUrl } from "../hooks/useServerUrl";
import { hideCurrentWindow } from "../core/windowActions";
import "./Settings.css";

/** 与 Rust 侧 DEFAULT_PET_NAME 保持一致 */
const DEFAULT_PET_NAME = "蓝胖子";
const DEFAULT_PHRASE = "你好蓝胖子";

/** 字段提示：问号图标，悬停/键盘聚焦时在上方显示气泡。
 * 气泡通过 Portal 挂到 body 并用 fixed 定位，避免被 .settings-content 的
 * 滚动容器裁剪，也不会被标题栏等固定层元素覆盖。 */
function HelpTip({ text }: { text: string }) {
  const [anchor, setAnchor] = useState<{ x: number; y: number } | null>(null);

  const show = (el: HTMLElement) => {
    const rect = el.getBoundingClientRect();
    setAnchor({ x: rect.left + rect.width / 2, y: rect.top });
  };

  return (
    <span
      className="settings-help"
      tabIndex={0}
      role="img"
      aria-label={text}
      onMouseEnter={(event) => show(event.currentTarget)}
      onMouseLeave={() => setAnchor(null)}
      onFocus={(event) => show(event.currentTarget)}
      onBlur={() => setAnchor(null)}
    >
      ?
      {anchor && createPortal(
        <span
          className="settings-help-bubble"
          role="tooltip"
          style={{ left: anchor.x, top: anchor.y }}
        >
          {text}
        </span>,
        document.body,
      )}
    </span>
  );
}

/** 安装引导步骤；完成后进入常规设置页。 */
type OnboardingStep = "wakeword" | "models" | "server";

type SettingsSection = "wakeword" | "chat" | "beta" | "server";

interface SettingsProps {
  /** 关闭前的业务收尾；隐藏窗口由 WindowFrame 统一处理。 */
  onClose?: () => void | Promise<void>;
}

// 引导顺序：先设唤醒词（仅需 5MB 唤醒模型即可生效），再了解语音包后台下载，最后配置服务器。
const ONBOARDING_STEPS: { key: OnboardingStep; title: string }[] = [
  { key: "wakeword", title: "基础" },
  { key: "models", title: "语音模型" },
  { key: "server", title: "服务器配置" },
];

export function Settings({ onClose }: SettingsProps) {
  // Rust 侧 ~/.pang-pet/state.json 是引导状态的唯一来源
  const [onboarding, setOnboarding] = useState<boolean | null>(null);
  const [step, setStep] = useState<OnboardingStep>("wakeword");
  const [section, setSection] = useState<SettingsSection>("wakeword");

  useEffect(() => {
    if (!isTauri()) {
      setOnboarding(false);
      return;
    }
    let active = true;
    void call("is_pet_onboarded")
      .then((done) => { if (active) setOnboarding(!done); })
      .catch(() => { if (active) setOnboarding(false); });
    return () => { active = false; };
  }, []);

  /** 引导结束（完成或跳过）：写标记、放出桌宠并关闭设置窗口。 */
  const finishOnboarding = useCallback(async () => {
    setOnboarding(false);
    if (!isTauri()) return;
    try {
      await call("finish_pet_onboarding");
    } catch (error) {
      console.error("完成安装引导失败:", error);
    }
    await hideCurrentWindow();
  }, []);

  // 引导未完成就关闭窗口时同样收尾，避免桌宠一直藏在后台
  const handleClose = useCallback(async () => {
    if (onboarding) await finishOnboarding();
    await onClose?.();
  }, [finishOnboarding, onClose, onboarding]);

  if (onboarding === null) {
    return (
      <WindowFrame title="设置" onClose={handleClose}>
        <div className="settings">
          <div className="settings-content">
            <p className="settings-section-desc">正在加载设置…</p>
          </div>
        </div>
      </WindowFrame>
    );
  }

  if (onboarding) {
    return (
      <WindowFrame title="设置 · 安装引导" onClose={handleClose}>
        <div className="settings">
          <div className="settings-content">
            <ol className="settings-stepper">
              {ONBOARDING_STEPS.map((item, index) => {
                const current = ONBOARDING_STEPS.findIndex((s) => s.key === step);
                const state = index < current ? "done" : index === current ? "active" : "pending";
                return (
                  <li key={item.key} className={`settings-step settings-step-${state}`}>
                    <span className="settings-step-index">{index + 1}</span>
                    <span>{item.title}</span>
                  </li>
                );
              })}
            </ol>

            {step === "wakeword" && (
              <OnboardingBaseStep
                onSaved={() => setStep("models")}
                onSkip={() => setStep("models")}
              />
            )}
            {step === "models" && (
              <ModelsStep
                onDone={() => setStep("server")}
                onSkip={() => setStep("server")}
              />
            )}
            {step === "server" && (
              <ServerSection
                onDone={() => void finishOnboarding()}
                onSkip={() => void finishOnboarding()}
              />
            )}
          </div>
        </div>
      </WindowFrame>
    );
  }

  return (
    <WindowFrame title="设置" onClose={handleClose}>
      <div className="settings">
        <nav className="settings-nav" aria-label="设置分类">
          <button
            type="button"
            className={`settings-nav-item ${section === "wakeword" ? "active" : ""}`}
            aria-current={section === "wakeword"}
            onClick={() => setSection("wakeword")}
          >
            基础
          </button>
          <button
            type="button"
            className={`settings-nav-item ${section === "chat" ? "active" : ""}`}
            aria-current={section === "chat"}
            onClick={() => setSection("chat")}
          >
            聊天
          </button>
          <button
            type="button"
            className={`settings-nav-item ${section === "server" ? "active" : ""}`}
            aria-current={section === "server"}
            onClick={() => setSection("server")}
          >
            服务器
          </button>
          <button
            type="button"
            className={`settings-nav-item ${section === "beta" ? "active" : ""}`}
            aria-current={section === "beta"}
            onClick={() => setSection("beta")}
          >
            Beta
          </button>
        </nav>
        <div className="settings-content">
          {section === "wakeword" && <BaseSection />}
          {section === "chat" && <ChatSection />}
          {section === "server" && <ServerSection />}
          {section === "beta" && <BetaSection />}
        </div>
      </div>
    </WindowFrame>
  );
}

// 引导只展示唤醒模型下载，其余模型由后端后台补齐。

function ModelsStep({ onDone, onSkip }: { onDone: () => void; onSkip: () => void }) {
  const state = useModelDownload({
    autoStart: true,
    resizeWindow: false,
    group: "startup",
  });

  return (
    <section className="settings-section">
      <h2 className="pang-title">唤醒词模型</h2>
      <p className="pang-desc">
        此处仅下载唤醒词识别模型。流式语音识别与纠错模型会在后台下载，
        无需等待它们完成安装引导。语音合成默认关闭，开启后可自行选择模型下载。
      </p>

      <div className="md-inline">
        <ModelDownloadPanel state={state} group="startup" />
      </div>

      <div className="pang-actions settings-step-actions">
        <button className="pang-btn" type="button" onClick={onSkip}>
          跳过
        </button>
        <button
          className="pang-btn primary"
          type="button"
          onClick={onDone}
          disabled={state.phase !== "done"}
        >
          下一步
        </button>
      </div>
    </section>
  );
}

// ── 基础（宠物名称 + 唤醒词 + 个性化）──────────────────────

function BaseSection() {
  const [name, setName] = useState("");
  const [phrase, setPhrase] = useState("");
  const [personalization, setPersonalization] = useState("");
  const [autostart, setAutostart] = useState(false);
  const [autostartSaving, setAutostartSaving] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    if (!isTauri()) {
      setError("请在蓝胖子桌面应用中设置基础配置");
      return;
    }
    let active = true;
    void Promise.all([
      call("get_wakeword_config"),
      call("get_pet_name"),
      call("get_personalization"),
      call("get_autostart").catch(() => false),
    ])
      .then(([config, petName, personalText, autostartEnabled]) => {
        if (active) {
          setName(petName);
          setPhrase(config.phrase);
          setPersonalization(personalText);
          setAutostart(autostartEnabled);
          setLoaded(true);
        }
      })
      .catch((error) => { if (active) setError(String(error)); });
    return () => { active = false; };
  }, []);

  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    setSaving(true);
    setError("");
    setMessage("");
    try {
      const savedName = await call("set_pet_name", { name });
      setName(savedName);
      const result = await call("set_wakeword_config", { phrase });
      setPhrase(result.config.phrase);
      const savedPersonal = await call("set_personalization", { text: personalization });
      setPersonalization(savedPersonal);
      setMessage(result.active
        ? `已保存「${savedName}」与唤醒词，可以说出新唤醒词试试。`
        : `已保存「${savedName}」与唤醒词；正在后台下载唤醒模型，完成后即可使用。`);
      // 保存唤醒词后立即在后台下载唤醒模型（仅约 5MB）。
      void call("download_models", { group: "startup" }).catch((error) => setError(String(error)));
      // 连接了服务器时把本次修改推送到云端（离线则等下次连接自动同步）。
      const apiKey = localStorage.getItem(STORAGE_KEYS.apiKey);
      if (apiKey) void syncPetConfig(apiKey, { source: "settings" });
    } catch (error) {
      setError(String(error));
    } finally {
      setSaving(false);
    }
  };

  const toggleAutostart = async () => {
    const next = !autostart;
    setAutostart(next);
    setAutostartSaving(true);
    setError("");
    setMessage("");
    try {
      await call("set_autostart", { enabled: next });
      setMessage(next ? "已开启开机自启动" : "已关闭开机自启动");
    } catch (error) {
      setAutostart(!next);
      setError(`切换开机自启动失败：${String(error)}`);
    } finally {
      setAutostartSaving(false);
    }
  };

  return (
    <section className="settings-section">
      <h2 className="pang-title">基础</h2>
      <div className="pang-field settings-switch-row">
        <div className="settings-switch-text">
          <span className="pang-label">
            开机自启动
            <HelpTip text="登录 Windows、macOS 或 Linux 桌面后自动启动蓝胖子。" />
          </span>
        </div>
        <button
          type="button"
          role="switch"
          aria-label="开机自启动"
          aria-checked={autostart}
          className={`settings-switch ${autostart ? "on" : ""}`}
          disabled={!loaded || autostartSaving}
          onClick={() => void toggleAutostart()}
        >
          <span className="settings-switch-knob" />
        </button>
      </div>
      <form onSubmit={save}>
        <div className="pang-field">
          <label className="pang-label" htmlFor="pet-name">宠物名称<HelpTip text="1～12 个字，对话与身份设定都会用到。" /></label>
          <input
            id="pet-name"
            className="pang-input"
            value={name}
            maxLength={12}
            disabled={!loaded || saving}
            autoComplete="off"
            onChange={(event) => {
              setName(event.target.value);
              setMessage("");
              setError("");
            }}
          />
        </div>
        <div className="pang-field">
          <label className="pang-label" htmlFor="wakeword-phrase">唤醒词<HelpTip text="支持 2～12 个汉字，建议 4～6 个字。自动转换拼音，多音字按默认读音处理。" /></label>
          <input
            id="wakeword-phrase"
            className="pang-input"
            value={phrase}
            maxLength={12}
            disabled={!loaded || saving}
            autoComplete="off"
            onChange={(event) => {
              setPhrase(event.target.value);
              setMessage("");
              setError("");
            }}
          />
        </div>
        <div className="pang-field">
          <label className="pang-label" htmlFor="personalization-text">个性化<HelpTip text="最长 500 字，发起 ACP 任务时拼接到提示词作为用户偏好。" /></label>
          <textarea
            id="personalization-text"
            className="pang-input settings-textarea"
            value={personalization}
            rows={4}
            maxLength={500}
            disabled={!loaded || saving}
            onChange={(event) => setPersonalization(event.target.value)}
          />
        </div>
        <div className="pang-actions">
          <button
            type="button"
            className="pang-btn"
            disabled={!loaded || saving}
            onClick={() => {
              setName(DEFAULT_PET_NAME);
              setPhrase(DEFAULT_PHRASE);
              setPersonalization("");
              setMessage("");
              setError("");
            }}
          >
            恢复默认
          </button>
          <button
            type="submit"
            className="pang-btn primary"
            disabled={!loaded || saving || !name.trim() || !phrase.trim()}
          >
            {saving ? "保存中…" : "保存并应用"}
          </button>
        </div>
      </form>
      {error && <p className="pang-error settings-feedback" role="alert">{error}</p>}
      {message && <p className="pang-notice settings-feedback" role="status">{message}</p>}
    </section>
  );
}

// ── 安装引导第一步：宠物名称 + 唤醒词 + 个性化 ──────────────

function OnboardingBaseStep({ onSaved, onSkip }: {
  onSaved: () => void;
  onSkip: () => void;
}) {
  const [name, setName] = useState("");
  const [phrase, setPhrase] = useState("");
  const [personalization, setPersonalization] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    if (!isTauri()) {
      setError("请在蓝胖子桌面应用中完成引导");
      return;
    }
    let active = true;
    void Promise.all([
      call("get_wakeword_config"),
      call("get_pet_name"),
      call("get_personalization"),
    ])
      .then(([config, petName, personalText]) => {
        if (active) {
          setName(petName);
          setPhrase(config.phrase);
          setPersonalization(personalText);
          setLoaded(true);
        }
      })
      .catch((error) => { if (active) setError(String(error)); });
    return () => { active = false; };
  }, []);

  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    setSaving(true);
    setError("");
    setMessage("");
    try {
      const savedName = await call("set_pet_name", { name });
      setName(savedName);
      const result = await call("set_wakeword_config", { phrase });
      setPhrase(result.config.phrase);
      const savedPersonal = await call("set_personalization", { text: personalization });
      setPersonalization(savedPersonal);
      setMessage(result.active
        ? `已保存「${savedName}」与唤醒词，可以说出新唤醒词试试。`
        : `已保存「${savedName}」与唤醒词；正在后台下载唤醒模型，完成后即可使用。`);
      // 保存唤醒词后立即在后台下载唤醒模型（仅约 5MB），不阻塞进入下一步。
      void call("download_models", { group: "startup" }).catch((error) => setError(String(error)));
      // 首次引导保存即向服务器同步（若已连接），后续修改在常规设置页同样会推送。
      const apiKey = localStorage.getItem(STORAGE_KEYS.apiKey);
      if (apiKey) void syncPetConfig(apiKey, { source: "onboarding" });
      onSaved();
    } catch (error) {
      setError(String(error));
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="settings-section">
      <h2 className="pang-title">基础</h2>
      <form onSubmit={save}>
        <div className="pang-field">
          <label className="pang-label" htmlFor="onboarding-name">宠物名称<HelpTip text="1～12 个字，对话与身份设定都会用到。" /></label>
          <input
            id="onboarding-name"
            className="pang-input"
            value={name}
            maxLength={12}
            disabled={!loaded || saving}
            autoComplete="off"
            onChange={(event) => {
              setName(event.target.value);
              setMessage("");
              setError("");
            }}
          />
        </div>
        <div className="pang-field">
          <label className="pang-label" htmlFor="onboarding-phrase">唤醒词<HelpTip text="支持 2～12 个汉字，建议 4～6 个字。自动转换拼音，多音字按默认读音处理。" /></label>
          <input
            id="onboarding-phrase"
            className="pang-input"
            value={phrase}
            maxLength={12}
            disabled={!loaded || saving}
            autoComplete="off"
            onChange={(event) => {
              setPhrase(event.target.value);
              setMessage("");
              setError("");
            }}
          />
        </div>
        <div className="pang-field">
          <label className="pang-label" htmlFor="onboarding-personalization">个性化<HelpTip text="最长 500 字，发起 ACP 任务时拼接到提示词作为用户偏好。" /></label>
          <textarea
            id="onboarding-personalization"
            className="pang-input settings-textarea"
            value={personalization}
            rows={4}
            maxLength={500}
            disabled={!loaded || saving}
            onChange={(event) => setPersonalization(event.target.value)}
          />
        </div>
        <div className="pang-actions settings-step-actions">
          <button
            type="button"
            className="pang-btn"
            disabled={saving}
            onClick={() => {
              setName(DEFAULT_PET_NAME);
              setPhrase(DEFAULT_PHRASE);
              setPersonalization("");
              setMessage("");
              setError("");
            }}
          >
            恢复默认
          </button>
          <button type="button" className="pang-btn" disabled={saving} onClick={onSkip}>
            跳过
          </button>
          <button
            type="submit"
            className="pang-btn primary"
            disabled={!loaded || saving || !name.trim() || !phrase.trim()}
          >
            {saving ? "保存中…" : "保存并应用"}
          </button>
        </div>
      </form>
      {error && <p className="pang-error settings-feedback" role="alert">{error}</p>}
      {message && <p className="pang-notice settings-feedback" role="status">{message}</p>}
    </section>
  );
}

// ── 聊天（语音合成 + 自动打开 + 工具调用轨迹）────────────

function ChatSection() {
  const [showToolTrace, setShowToolTrace] = useState(true);
  const [autoOpen, setAutoOpen] = useState(true);
  const [ttsEngine, setTtsEngine] = useState<string>("melo");
  // 下拉为待选模型；只有下载、加载成功后才更新实际使用的引擎。
  const [activeTtsEngine, setActiveTtsEngine] = useState<string>("melo");
  const [ttsSaving, setTtsSaving] = useState(false);
  const [ttsEnabled, setTtsEnabled] = useState(false);
  const [ttsDownloading, setTtsDownloading] = useState(false);
  const [ttsModels, setTtsModels] = useState<ModelInfo[]>([]);
  const [ttsProgress, setTtsProgress] = useState("");
  // check_models_ready 仅检查 KWS，不能用于判断 TTS 是否可用。
  const requiredTtsDirs = ttsEngine === "matcha"
    ? ["matcha-icefall-zh-baker", "vocos-22khz-univ"]
    : ttsEngine === "piper" ? ["vits-piper-zh_CN-huayan-medium"] : ["vits-melo-tts-zh_en"];
  const ttsModelsReady = requiredTtsDirs.every((dir) => ttsModels.some((m) => m.dirName === dir && m.ready));
  const [loaded, setLoaded] = useState(false);
  const [saving, setSaving] = useState(false);
  const [chatSaving, setChatSaving] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  useEffect(() => {
    if (!isTauri()) {
      setError("请在蓝胖子桌面应用中设置聊天配置");
      return;
    }
    let active = true;
    void Promise.all([
      call("get_chat_config"),
      call("get_tts_engine").catch(() => "melo"),
      call("get_tts_enabled").catch(() => false),
      call("list_models").catch(() => []),
    ])
      .then(([chat, engine, enabled, modelsReady]) => {
        if (active) {
          setShowToolTrace(chat.show_tool_trace);
          setAutoOpen(chat.auto_open);
          setTtsEngine(engine || "melo");
          setActiveTtsEngine(engine || "melo");
          setTtsEnabled(enabled);
          setTtsModels(modelsReady);
          setLoaded(true);
        }
      })
      .catch((cause) => { if (active) setError(String(cause)); });
    return () => { active = false; };
  }, []);

  /** 工具调用轨迹开关：即时生效并持久化。 */
  const toggleToolTrace = async () => {
    setSaving(true);
    setError("");
    try {
      const saved = await call("set_chat_config", {
        showToolTrace: !showToolTrace,
      });
      setShowToolTrace(saved.show_tool_trace);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setSaving(false);
    }
  };

  /** 唤醒后自动打开聊天：即时生效。 */
  const toggleChatAutoOpen = async () => {
    setChatSaving(true);
    setError("");
    try {
      const result = await call("set_chat_config", { autoOpen: !autoOpen });
      setAutoOpen(result.auto_open);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setChatSaving(false);
    }
  };

  // 选择无需加载模型，未安装的模型也能选中，等待用户确认下载。
  const changeTtsEngine = (next: string) => {
    setTtsEngine(next);
    setTtsProgress("");
    setError("");
    setMessage("");
  };

  /** TTS 总开关：持久化到 state.json 并在禁用时中断所有播放。 */
  const toggleTtsEnabled = async (next: boolean) => {
    setTtsSaving(true);
    try {
      await call("set_tts_enabled", { enabled: next });
      setTtsEnabled(next);
    } catch (e) {
      setError(String(e));
    } finally {
      setTtsSaving(false);
    }
  };

  /** 下载所选引擎的 TTS 模型。 */
  const downloadTtsModels = async () => {
    setTtsDownloading(true);
    setError("");
    setMessage("");
    let unlisten: (() => void) | undefined;
    try {
      if (!ttsModelsReady) {
        setTtsProgress("等待下载…");
        const names = ttsModels.filter((m) => requiredTtsDirs.includes(m.dirName)).map((m) => m.name);
        // 先订阅再发起下载，只展示当前所选模型的进度，避免混入后台 ASR 下载。
        unlisten = await on("model-download-progress", (p) => {
          if (!names.includes(p.modelName)) return;
          const status = p.status === "downloading" ? `${Math.round(p.progress * 100)}%`
            : ({ extracting: "解压中", verifying: "校验中", done: "已下载", retrying: "重试中", error: "下载失败" }[p.status] || p.status);
          setTtsProgress(`${p.modelName} · ${status}`);
        });
        await call("download_tts_models", { engine: ttsEngine });
      }
      const models = await call("list_models");
      setTtsModels(models);
      if (!requiredTtsDirs.every((dir) => models.some((m) => m.dirName === dir && m.ready))) {
        throw new Error("所选模型尚未完整下载，请重试");
      }
      setTtsProgress("正在启用模型…");
      const saved = await call("set_tts_engine", { engine: ttsEngine });
      setActiveTtsEngine(saved);
      setTtsProgress("");
      setMessage("所选语音模型已就绪并启用");
    } catch (e) {
      setError(String(e));
      setTtsProgress("");
    } finally {
      unlisten?.();
      setTtsDownloading(false);
    }
  };

  return (
    <section className="settings-section">
      <h2 className="pang-title">聊天</h2>
      <div className="pang-field settings-switch-row">
        <div className="settings-switch-text">
          <span className="pang-label">语音合成 (TTS)<HelpTip text="开启后可选择语音模型，点击下载并使用。仅下载所选模型及其必要文件，已下载的文件会自动跳过。" /></span>
        </div>
        <button
          type="button"
          role="switch"
          aria-label="语音合成 (TTS)"
          aria-checked={ttsEnabled}
          className={`settings-switch ${ttsEnabled ? "on" : ""}`}
          disabled={!loaded || ttsSaving || ttsDownloading}
          onClick={() => void toggleTtsEnabled(!ttsEnabled)}
        >
          <span className="settings-switch-knob" />
        </button>
      </div>
      {ttsEnabled && (
        <div className="pang-field" style={{ marginTop: 8 }}>
          <label className="pang-label" htmlFor="tts-engine">TTS引擎<HelpTip text="MeloTTS 中英混读；Matcha 中文女声；Piper 中文男声。先选择，再点击下载并使用；已有模型可直接使用。" /></label>
          <div className="settings-tts-row">
            <select
              id="tts-engine"
              className="pang-input"
              value={ttsEngine}
              disabled={!loaded || ttsSaving || ttsDownloading}
              onChange={(event) => changeTtsEngine(event.target.value)}
              style={{ flex: 1 }}
            >
              <option value="melo">MeloTTS (中英混读·默认)</option>
              <option value="matcha">Matcha + Vocos (中文女声)</option>
              <option value="piper">Piper (中文男声)</option>
            </select>
            <button
              type="button"
              className="pang-btn secondary"
              disabled={!loaded || ttsSaving || ttsDownloading || (ttsModelsReady && activeTtsEngine === ttsEngine)}
              onClick={() => void downloadTtsModels()}
              style={{ whiteSpace: "nowrap", marginLeft: 8 }}
            >
              {ttsDownloading ? "处理中…" : ttsModelsReady
                ? activeTtsEngine === ttsEngine ? "使用中" : "使用此模型"
                : "下载并使用"}
            </button>
          </div>
          <p className="settings-section-desc" role="status">
            {ttsProgress || (ttsModelsReady
              ? activeTtsEngine === ttsEngine ? "当前模型已就绪" : "模型已下载，可直接切换使用"
              : "所选模型尚未下载，点击「下载并使用」后生效")}
          </p>
        </div>
      )}
      <div className="pang-field settings-switch-row">
        <div className="settings-switch-text">
          <span className="pang-label">唤醒后自动打开聊天<HelpTip text="说出唤醒词后自动弹出聊天窗口，开关即时生效。" /></span>
        </div>
        <button
          type="button"
          role="switch"
          aria-label="唤醒后自动打开聊天"
          aria-checked={autoOpen}
          className={`settings-switch ${autoOpen ? "on" : ""}`}
          disabled={!loaded || chatSaving}
          onClick={() => void toggleChatAutoOpen()}
        >
          <span className="settings-switch-knob" />
        </button>
      </div>
      <div className="pang-field settings-switch-row">
        <div className="settings-switch-text">
          <span className="pang-label">工具调用轨迹<HelpTip text="在聊天页显示助手执行任务时的工具调用过程卡片（如查资料、写文件等）；关闭后只显示最终回复。" /></span>
        </div>
        <button
          type="button"
          role="switch"
          aria-label="工具调用轨迹"
          aria-checked={showToolTrace}
          className={`settings-switch ${showToolTrace ? "on" : ""}`}
          disabled={!loaded || saving}
          onClick={() => void toggleToolTrace()}
        >
          <span className="settings-switch-knob" />
        </button>
      </div>
      <p className="settings-section-desc" role="status">
        {message || (showToolTrace ? "已开启：聊天页会展示工具调用轨迹" : "已关闭：聊天页只显示最终回复")}
      </p>
      {error && <p className="pang-error settings-feedback" role="alert">{error}</p>}
    </section>
  );
}

// ── 实验功能（Beta）────────────────────────────────

function BetaSection() {
  const [features, setFeatures] = useState<{ barrier_break: boolean; lan_transfer: boolean }>({
    barrier_break: false,
    lan_transfer: false,
  });
  const [loaded, setLoaded] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!isTauri()) {
      setError("请在蓝胖子桌面应用中设置实验功能");
      return;
    }
    let active = true;
    void call("get_beta_features")
      .then((f) => { if (active) { setFeatures(f); setLoaded(true); } })
      .catch((cause) => { if (active) setError(String(cause)); });
    return () => { active = false; };
  }, []);

  /** 切换单个实验功能开关并持久化。 */
  const toggle = async (feature: "barrier_break" | "lan_transfer") => {
    setSaving(true);
    setError("");
    try {
      const saved = await call("set_beta_feature", {
        feature,
        enabled: feature === "barrier_break" ? !features.barrier_break : !features.lan_transfer,
      });
      setFeatures(saved);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="settings-section">
      <h2 className="pang-title">Beta</h2>
      <p className="pang-desc">
        以下功能处于实验阶段，开启后才能从托盘「更多」菜单使用。
      </p>
      <div className="pang-field settings-switch-row">
        <div className="settings-switch-text">
          <span className="pang-label">折跃门<HelpTip text="通过屏幕（二维码/色块/音频）把文件「折跃」到另一台设备的扫码窗口，无需网络。" /></span>
        </div>
        <button
          type="button"
          role="switch"
          aria-label="折跃门"
          aria-checked={features.barrier_break}
          className={`settings-switch ${features.barrier_break ? "on" : ""}`}
          disabled={!loaded || saving}
          onClick={() => void toggle("barrier_break")}
        >
          <span className="settings-switch-knob" />
        </button>
      </div>
      <div className="pang-field settings-switch-row">
        <div className="settings-switch-text">
          <span className="pang-label">传送门<HelpTip text="局域网文件互传（PairDrop 协议，兼容开源客户端）。" /></span>
        </div>
        <button
          type="button"
          role="switch"
          aria-label="传送门"
          aria-checked={features.lan_transfer}
          className={`settings-switch ${features.lan_transfer ? "on" : ""}`}
          disabled={!loaded || saving}
          onClick={() => void toggle("lan_transfer")}
        >
          <span className="settings-switch-knob" />
        </button>
      </div>
      <p className="settings-section-desc">
        传送门需要连接服务器后才能使用。
      </p>
      {error && <p className="pang-error settings-feedback" role="alert">{error}</p>}
    </section>
  );
}

// ── 第三步：服务器 ────────────────────────────────────────────

function ServerSection({ onDone, onSkip }: {
  onDone?: () => void;
  onSkip?: () => void;
} = {}) {
  const current = useServerUrl();
  const [draft, setDraft] = useState(current);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  // 外部（其他窗口）改动地址后同步输入框草稿
  useEffect(() => setDraft(current), [current]);

  const dirty = draft.trim() !== current;

  const save = async (event?: React.FormEvent) => {
    event?.preventDefault();
    setSaving(true);
    setError("");
    setMessage("");
    try {
      const saved = writeServerUrl(draft);
      setDraft(saved);
      setMessage(saved === DEFAULT_SERVER_URL
        ? `已恢复默认地址 ${DEFAULT_SERVER_URL}`
        : `已保存并切换到 ${saved}`);
      onDone?.();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };

  const test = async () => {
    const target = normalizeServerUrl(draft);
    if (!target) {
      setError("请输入合法的服务器地址，如 http://192.168.1.10:5000");
      return;
    }
    setTesting(true);
    setError("");
    setMessage("");
    try {
      const response = await fetch(`${target}/health`, {
        signal: AbortSignal.timeout(4000),
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      setMessage(`可以连通 ${target}`);
    } catch (cause) {
      setError(`无法连接 ${target}：${cause instanceof Error ? cause.message : String(cause)}`);
    } finally {
      setTesting(false);
    }
  };

  return (
    <section className="settings-section">
      <h2 className="pang-title">服务器</h2>
      <p className="pang-desc">
        连接服务器，修改后立即生效并重连。
      </p>
      <form onSubmit={save}>
        <div className="pang-field">
          <label className="pang-label" htmlFor="server-url">服务地址<HelpTip text={`支持 http / https，默认 ${DEFAULT_SERVER_URL}。结尾斜杠会自动去除。`} /></label>
          <input
            id="server-url"
            className="pang-input"
            value={draft}
            disabled={saving}
            autoComplete="off"
            spellCheck={false}
            placeholder={DEFAULT_SERVER_URL}
            onChange={(event) => {
              setDraft(event.target.value);
              setMessage("");
              setError("");
            }}
          />
        </div>
        <div className="pang-actions">
          <button
            type="button"
            className="pang-btn"
            disabled={saving || testing}
            onClick={() => {
              resetServerUrl();
              setDraft(readServerUrl());
              setError("");
              setMessage(`已恢复默认地址 ${DEFAULT_SERVER_URL}`);
            }}
          >
            恢复默认
          </button>
          <button
            type="button"
            className="pang-btn"
            disabled={saving || testing}
            onClick={() => void test()}
          >
            {testing ? "测试中…" : "测试连接"}
          </button>
          {onSkip && (
            <button type="button" className="pang-btn" disabled={saving} onClick={onSkip}>
              跳过
            </button>
          )}
          <button
            type="submit"
            className="pang-btn primary"
            disabled={saving || testing || !dirty}
          >
            {saving ? "保存中…" : "保存并应用"}
          </button>
        </div>
      </form>
      {error && <p className="pang-error settings-feedback" role="alert">{error}</p>}
      {message && <p className="pang-notice settings-feedback" role="status">{message}</p>}
      <p className="pang-help settings-current">
        当前生效地址：<code>{current}</code>
      </p>
    </section>
  );
}
