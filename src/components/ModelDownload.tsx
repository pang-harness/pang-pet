import { useCallback, useEffect, useRef, useState } from "react";
import { Check, Loader2 } from "lucide-react";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";
import appIconUrl from "../../src-tauri/icons/app-icon-128.png";
import {
  call,
  on,
  type ModelDownloadProgress,
  type ModelGroup,
  type ModelStatus,
} from "../shared/rpc";
import "./ModelDownload.css";

// 与 Rust model_manager::ModelStatus 对应；保留 ModelInfo 别名供既有引用方使用
export type ModelInfo = ModelStatus;

export type { ModelGroup };

const PROGRESS_UI_THROTTLE_MS = 240;

export type ModelDownloadPhase = "idle" | "checking" | "downloading" | "done" | "error";

export interface ModelDownloadOptions {
  /** 挂载后自动开始检查/下载，默认 true。 */
  autoStart?: boolean;
  /**
   * 下载期间临时放大当前窗口。
   * 桌宠主窗口仅 236×244 装不下下载面板，需要放开可调尺寸后放大；
   * 设置窗口本身尺寸足够，传 false。
   */
  resizeWindow?: boolean;
  /** 全部模型就绪后回调。 */
  onComplete?: () => void;
  /**
   * 下载分组：不传则下载全部。
   * 首次引导只传 "startup"（唤醒模型，约 5MB），其余由后台自愈补齐。
   */
  group?: ModelGroup;
}

export interface ModelDownloadState {
  phase: ModelDownloadPhase;
  models: ModelStatus[];
  steps: (ModelDownloadProgress | null)[];
  errorMsg: string | null;
  overallPercent: number;
  busy: boolean;
  /** 手动触发下载（Rust 侧会跳过已存在的模型）。 */
  start: () => void;
  /** 重新下载（Rust 侧会跳过已存在的模型）。 */
  retry: () => void;
}

/**
 * 模型下载状态机。
 *
 * 桌宠主窗口的覆盖层与设置页的安装引导共用同一份逻辑，
 * 差异只体现在是否自动开始、是否临时放大窗口、下载哪个分组。
 */
export function useModelDownload(options: ModelDownloadOptions = {}): ModelDownloadState {
  const { autoStart = true, resizeWindow = false, onComplete, group } = options;
  const [phase, setPhase] = useState<ModelDownloadPhase>("checking");
  const [models, setModels] = useState<ModelStatus[]>([]);
  // 每个模型一条最新进度，按下标存放（下标为 Rust 侧全局 index），保证列表结构稳定
  const [steps, setSteps] = useState<(ModelDownloadProgress | null)[]>([]);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const lastProgressPaintAt = useRef<number[]>([]);
  const [request, setRequest] = useState(0);
  const onCompleteRef = useRef(onComplete);
  onCompleteRef.current = onComplete;
  const start = useCallback(() => {
    setRequest((value) => value + 1);
  }, []);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;

    (async () => {
      try {
        setPhase("checking");
        setErrorMsg(null);
        const list = await call("list_models");
        if (cancelled) return;
        const targets = list.filter((m) => !group || m.group === group);
        if (!targets.length) throw new Error("未能获取目标模型清单，请重试");
        setModels(list);
        setSteps(new Array(list.length).fill(null));
        lastProgressPaintAt.current = new Array(list.length).fill(0);
        const ready = targets.every((m) => m.ready);
        if (!autoStart && request === 0) {
          setPhase(ready ? "done" : "idle");
          return;
        }
        if (resizeWindow && !ready) {
          try {
            const appWindow = getCurrentWindow();
            await appWindow.setResizable(true);
            await appWindow.setSize(new LogicalSize(360, 440));
            await appWindow.center();
            await appWindow.setResizable(false);
          } catch {
            // 浏览器调试环境无窗口 API，忽略。
          }
        }
        if (cancelled) return;
        setPhase("downloading");
        // 手动/自动下载共用订阅流程；只接收本分组的模型事件。
        unlisten = await on("model-download-progress", (p) => {
          const model = list[p.index];
          if (cancelled || !model || model.name !== p.modelName || (group && model.group !== group)) return;
          if (p.status === "error") {
            // 其他窗口可能正在失败重试，最终结果以本次 invoke 为准。
            setErrorMsg(p.error ?? "未知下载错误");
            return;
          }
          setErrorMsg(p.status === "retrying" ? p.error : null);
          setSteps((prev) => {
            const next = [...prev];
            const current = next[p.index];
            const currentPercent = current ? Math.round(current.progress * 100) : -1;
            const nextPercent = Math.round(p.progress * 100);
            const statusChanged = current?.status !== p.status;
            const percentChanged = currentPercent !== nextPercent;
            const now = Date.now();
            const shouldPaint =
              statusChanged ||
              p.status === "done" ||
              p.status === "extracting" ||
              p.status === "verifying" ||
              (percentChanged &&
                now - (lastProgressPaintAt.current[p.index] ?? 0) >=
                  PROGRESS_UI_THROTTLE_MS);

            if (!shouldPaint) return prev;
            lastProgressPaintAt.current[p.index] = now;
            next[p.index] = p;
            return next;
          });
        });
        if (cancelled) {
          unlisten();
          unlisten = undefined;
          return;
        }
        // 命令在本分组真正下载完成后才返回，不再接受全局完成事件。
        await call("download_models", group ? { group } : undefined);
        if (cancelled) return;
        const refreshed = await call("list_models");
        if (cancelled) return;
        const required = refreshed.filter((m) => !group || m.group === group);
        if (!required.length || required.some((m) => !m.ready)) {
          throw new Error("目标模型尚未完整下载，请重试");
        }
        setModels(refreshed);
        setPhase("done");
        setErrorMsg(null);
        onCompleteRef.current?.();
      } catch (error) {
        if (!cancelled) {
          setPhase("error");
          setErrorMsg(String(error));
        }
      } finally {
        unlisten?.();
        unlisten = undefined;
      }
    })();

    return () => {
      cancelled = true;
      unlisten?.();
      unlisten = undefined;
    };
  }, [autoStart, resizeWindow, group, request]);

  // ---------- 连续总进度 ----------
  // 每个模型占总进度的 1/N；下载阶段映射到 0~90%，预留解压(92%)/校验(97%)，完成=100%。
  function stepRatio(p: ModelDownloadProgress | null): number {
    if (!p) return 0;
    switch (p.status) {
      case "downloading":
        return Math.min(1, Math.max(0, p.progress)) * 0.9;
      case "extracting":
        return 0.92;
      case "verifying":
        return 0.97;
      case "done":
        return 1;
      default:
        return 0;
    }
  }

  const targets = models.filter((m) => !group || m.group === group);
  const total = targets.length || 1;
  const ratioSum = targets.reduce(
    (sum, m) => sum + (m.ready ? 1 : stepRatio(steps[models.indexOf(m)] ?? null)), 0,
  );
  const overall =
    phase === "done" ? 1 : phase === "checking" ? 0.03 : Math.min(1, ratioSum / total);
  const overallPercent = Math.round(overall * 100);

  const retry = useCallback(() => {
    setErrorMsg(null);
    setSteps(new Array(models.length).fill(null));
    lastProgressPaintAt.current = new Array(models.length).fill(0);
    setPhase("downloading");
    start();
  }, [start, models.length]);

  return {
    phase,
    models,
    steps,
    errorMsg,
    overallPercent,
    busy: phase === "checking" || phase === "downloading",
    retry,
    start,
  };
}

// ---------- 步骤状态 ----------
function stepState(p: ModelDownloadProgress | null): "done" | "active" | "pending" {
  if (!p) return "pending";
  if (p.status === "done") return "done";
  if (p.status === "error") return "pending";
  return "active";
}

function stepValue(p: ModelDownloadProgress | null): string {
  if (!p) return "等待中";
  switch (p.status) {
    case "downloading":
      return `${Math.round(p.progress * 100)}%`;
    case "extracting":
      return "解压中";
    case "verifying":
      return "校验中";
    case "retrying":
      return "自动重试中";
    case "done":
      return "完成";
    default:
      return "等待中";
  }
}

/** 按分组渲染下载步骤列表 */
function StepsList({
  models,
  steps,
  group,
}: {
  models: ModelStatus[];
  steps: (ModelDownloadProgress | null)[];
  group?: ModelGroup;
}) {
  const list = group ? models.filter((m) => m.group === group) : models;
  if (list.length === 0) {
    return <p className="md-foot">正在读取模型清单…</p>;
  }
  return (
    <ul className="md-steps">
      {list.map((m, i) => {
        const globalIndex = models.indexOf(m);
        const p = steps[globalIndex];
        const state = stepState(p);
        return (
          <li key={m.dirName} className={`md-step md-step-${state}`}>
            <span className="md-step-icon">
              {state === "done" ? (
                <Check size={15} strokeWidth={2.6} />
              ) : state === "active" ? (
                <Loader2 size={14} className="md-spin" />
              ) : (
                i + 1
              )}
            </span>
            <span className="md-step-name">{p?.modelName || m.name}</span>
            <span className="md-step-value">{stepValue(p)}</span>
          </li>
        );
      })}
    </ul>
  );
}

/** 下载面板（不含覆盖层），可嵌入设置页等任意容器。 */
export function ModelDownloadPanel({
  state,
  group,
}: {
  state: ModelDownloadState;
  group?: ModelGroup;
}) {
  const { phase, models, steps, errorMsg, overallPercent, busy, retry } = state;
  return (
    <div className="md-card">
      {/* 品牌标记：与应用图标保持一致 */}
      <div className="md-mark">
        <img className="md-logo" src={appIconUrl} alt="Pang" />
      </div>

      <h2 className="md-title">
        {phase === "idle" && "等待下载"}
        {phase === "checking" && "正在检查语音模型"}
        {phase === "downloading" && "首次使用 · 下载语音组件"}
        {phase === "done" && "模型准备就绪"}
        {phase === "error" && "下载出现问题"}
      </h2>

      <p className="md-desc">
        {phase === "idle" && "点击开始下载"}
        {phase === "downloading" &&
          (group === "startup"
            ? "仅下载唤醒词模型（约 5MB），其余语音组件将在后台自动下载。"
            : "语音组件支持离线使用，下载完成后即可使用完整语音功能。")}
        {phase === "checking" && "请稍候…"}
        {phase === "done" && "已完成"}
        {phase === "error" && (errorMsg ?? "请检查网络后重试")}
      </p>

      {/* 总进度 */}
      {busy && (
        <>
          <div className="md-percent">{overallPercent}%</div>
          <div className="md-bar">
            <div
              className="md-bar-fill"
              style={{ width: `${overallPercent}%` }}
            />
          </div>
        </>
      )}

      {phase === "downloading" && (
        <StepsList models={models} steps={steps} group={group} />
      )}

      {/* 错误持续展示并提供重试入口，不自动消失 */}
      {phase === "error" && (
        <button className="pang-btn primary md-btn" type="button" onClick={retry}>
          重新下载
        </button>
      )}

      {phase === "downloading" && (
        <p className="md-foot">{errorMsg || "下载过程中请保持网络连接"}</p>
      )}
    </div>
  );
}

interface Props {
  onComplete: () => void;
}

/**
 * 桌宠主窗口的模型下载覆盖层。
 *
 * 仅下载启动必需的唤醒模型（KWS），后端完成后直接启用唤醒服务；
 * 其余语音链路由后台线程补齐，不重启、不打断安装引导。
 */
export function ModelDownload({ onComplete }: Props) {
  const state = useModelDownload({
    autoStart: true,
    resizeWindow: true,
    group: "startup",
    onComplete,
  });
  return (
    <div className="md-overlay">
      <ModelDownloadPanel state={state} group="startup" />
    </div>
  );
}
