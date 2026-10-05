import { useEffect, useRef, useState } from "react";
import { WindowFrame } from "./WindowFrame";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { renderQr } from "../core/qr";
import { renderColorQr } from "../core/colorQr";
import { on, send } from "../shared/rpc";
import "./QrDisplay.css";

export function QrDisplay({ onClose }: { onClose?: () => void | Promise<void> }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [meta, setMeta] = useState("");
  const [frameNum, setFrameNum] = useState(0);

  useEffect(() => {
    let disposed = false;
    let listenersReady = false;
    let unlisteners: (() => void)[] = [];

    const setupListeners = async () => {
      const registered = await Promise.all([
        on("qr-frame", ({ frames, ecc, carrier }) => {
          const canvas = canvasRef.current;
          if (!canvas) return;
          try {
            const data = frames.map((f) => new Uint8Array(f));
            if (carrier === "color") {
              renderColorQr(canvas, data, ecc);
            } else {
              renderQr(canvas, data[0]!, ecc);
            }
            setFrameNum((n) => n + 1);
          } catch (err) {
            console.error("[QrDisplay] 渲染失败:", err);
          }
        }),
        on("qr-meta", (payload) => {
          setMeta(payload);
        }),
        on("qr-stop", () => {
          getCurrentWindow().hide().catch(() => {});
        }),
        // 隐藏窗口会被复用，不会重新挂载；再次显示时重新完成握手。
        on("function-window-shown", () => {
          if (listenersReady) void send("qr-display-ready");
        }),
      ]);

      if (disposed) {
        registered.forEach((unlisten) => unlisten());
        return;
      }
      unlisteners = registered;
      listenersReady = true;
      // 所有数据监听器均已就绪，发送端此后再发送 qr-meta 和帧数据。
      await send("qr-display-ready");
    };

    void setupListeners().catch((error) => {
      console.error("[QrDisplay] 事件监听器初始化失败:", error);
    });

    return () => {
      disposed = true;
      unlisteners.forEach((unlisten) => unlisten());
    };
  }, []);

  function handleClose() {
    send("qr-display-closed");
    onClose?.();
  }

  return (
    <WindowFrame title="" className="qr-display" onClose={handleClose}>
      <div className="qr-display-body">
        <canvas ref={canvasRef} className="qr-display-canvas" />
        <div className="qr-display-footer">
          <span className="qr-display-meta">{meta || "等待数据..."}</span>
          <span className="qr-display-frame">#{frameNum.toLocaleString()}</span>
        </div>
      </div>
    </WindowFrame>
  );
}
