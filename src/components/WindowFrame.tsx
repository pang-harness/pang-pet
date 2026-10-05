import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Pin, PinOff, X } from "lucide-react";
import {
  hideCurrentWindow,
  isBrowserPreview,
  readAlwaysOnTop,
  startWindowDrag,
  toggleAlwaysOnTop,
} from "../core/windowActions";
import "./WindowFrame.css";
import "./pang-ui.css";

/** 功能窗口共用外框与标题栏，正文和关闭时的业务处理由各页面提供。 */
export function WindowFrame({ title, children, className = "", onClose, closeImmediately = false }: {
  title: ReactNode;
  children: ReactNode;
  className?: string;
  /** 关闭前的业务收尾（如结束录音）；隐藏窗口由外框统一完成。 */
  onClose?: () => void | Promise<void>;
  /** 语音页立即隐藏，耗时的识别/任务取消在后台收尾。 */
  closeImmediately?: boolean;
}) {
  const [pinned, setPinned] = useState(false);
  const [closing, setClosing] = useState(false);
  const closingRef = useRef(false);

  // 置顶按钮状态跟随真实窗口：重新显示窗口时不出现状态偏差。
  const syncPinned = useCallback(() => {
    void readAlwaysOnTop().then((value) => {
      if (value != null) setPinned(value);
    });
  }, []);

  useEffect(() => {
    if (isBrowserPreview()) return;
    syncPinned();
    // 窗口重新获得焦点/可见时再校准一次，覆盖 Rust 侧改动置顶的情况。
    const onVisible = () => {
      if (document.visibilityState === "visible") syncPinned();
    };
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("focus", syncPinned);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("focus", syncPinned);
    };
  }, [syncPinned]);

  const togglePin = async () => {
    const value = await toggleAlwaysOnTop(!pinned);
    if (value != null) setPinned(value);
  };

  const handleClose = async () => {
    if (closingRef.current) return;
    closingRef.current = true;
    setClosing(true);
    try {
      const cleanup = Promise.resolve(onClose?.());
      if (closeImmediately) {
        void cleanup.catch((error) => console.error("关闭窗口后的收尾失败:", error));
      } else {
        await cleanup;
      }
      // 统一关闭行为：隐藏而非销毁，重新打开保留页面状态。
      await hideCurrentWindow();
    } catch (error) {
      console.error("关闭窗口前的业务收尾失败:", error);
    } finally {
      closingRef.current = false;
      setClosing(false);
    }
  };

  return (
    <main className={`pang-window ${className}`}>
      <header
        className="pang-window-header"
        data-tauri-drag-region
        onMouseDown={(event) => {
          // 按钮、输入框及标记为不可拖动的区域不触发拖动。
          const target = event.target as Element | null;
          if (!target?.closest) return;
          if (target.closest("button, [role=button], input, select, textarea, a")) return;
          if (target.closest("[data-tauri-disable-drag-region]")) return;
          startWindowDrag(event.button);
        }}
      >
        <div className="pang-window-title">{title}</div>
        <div className="pang-window-actions">
          <button
            type="button"
            className={`pang-window-button ${pinned ? "active" : ""}`}
            title={pinned ? "取消置顶" : "窗口置顶"} aria-label={pinned ? "取消置顶" : "窗口置顶"}
            aria-pressed={pinned}
            data-tauri-disable-drag-region
            onClick={() => void togglePin()}
          >
            {pinned ? <PinOff size={17} /> : <Pin size={17} />}
          </button>
          <button
            type="button"
            className="pang-window-button"
            title="关闭"
            aria-label="关闭"
            disabled={closing}
            data-tauri-disable-drag-region
            onClick={() => void handleClose()}
          >
            <X size={18} />
          </button>
        </div>
      </header>
      <div className="pang-window-content">{children}</div>
    </main>
  );
}
