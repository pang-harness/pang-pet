import { useEffect, useRef, useState } from "react";
import { WindowFrame } from "./WindowFrame";
import { LTEncoder } from "../core/fountain";
import { makeFrameHeader, packFrame, packTransfer } from "../core/protocol";
import { type QrEcc } from "../core/qr";
import { encodeAudioFrame, audioFrameDurationMs, type AudioProfile, AUDIO_SAMPLE_RATE } from "../core/audio";
import { on, send } from "../shared/rpc";
import { openFunctionWindow } from "../core/windowActions";
import "./BarrierBreak.css";

type CarrierMode = "qr" | "color" | "audio";

const BLOCK_OPTIONS = [800, 1200, 1600, 2000, 2300] as const;
const AUDIO_BLOCK_OPTIONS = [64, 96, 128] as const;
const MAX_FILE_SIZE = 64 * 1024 * 1024;
const AUDIO_MAX_FILE_SIZE = 64 * 1024;

interface LiveTransfer {
  encoder: LTEncoder;
  header: ReturnType<typeof makeFrameHeader>;
  fileName: string;
  fileSize: number;
  containerSize: number;
}

export function BarrierBreak({ onClose }: { onClose?: () => void | Promise<void> }) {
  const [carrier, setCarrier] = useState<CarrierMode>("color");
  const [file, setFile] = useState<File | null>(null);
  const [blockSize, setBlockSize] = useState(1200);
  const [fps, setFps] = useState(20);
  const [ecc, setEcc] = useState<QrEcc>("L");
  const [audioProfile, setAudioProfile] = useState<AudioProfile>("stable");
  const [transfer, setTransfer] = useState<LiveTransfer | null>(null);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState("");
  const audioContextRef = useRef<AudioContext | null>(null);
  const audioSourceRef = useRef<AudioBufferSourceNode | null>(null);
  const audioSequenceRef = useRef(0);
  const stopEmittedRef = useRef(false);

  // QR 模式：编码帧并通过事件发送到独立窗口
  useEffect(() => {
    if (carrier === "audio") return;
    if (!running || !transfer) return;
    stopEmittedRef.current = false;
    let animationFrame = 0;
    let sequence = 0;
    let nextFrameAt = performance.now();
    const interval = 1000 / fps;

    const tick = (now: number) => {
      if (now >= nextFrameAt) {
        try {
          const channelCount = carrier === "color" ? 3 : 1;
          const frames = Array.from({ length: channelCount }, (_v, i) => {
            const frameSequence = sequence + i;
            const block = transfer.encoder.encode(frameSequence);
            return packFrame({ ...transfer.header, sequence: frameSequence }, block);
          });
          // 发送帧数据到 QR 展示窗口
          send("qr-frame", {
            frames: frames.map((f) => Array.from(f)),
            ecc,
            carrier,
          });
          sequence += channelCount;
          nextFrameAt = Math.max(nextFrameAt + interval, now + interval * 0.35);
        } catch (cause) {
          setError(cause instanceof Error ? cause.message : String(cause));
          setRunning(false);
          return;
        }
      }
      animationFrame = requestAnimationFrame(tick);
    };
    animationFrame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(animationFrame);
  }, [carrier, ecc, fps, running, transfer]);

  // 音频播放循环
  useEffect(() => {
    if (carrier !== "audio") return;
    if (!running || !transfer) return;

    let stopped = false;
    let sequence = 0;
    const ctx = audioContextRef.current;
    if (!ctx) {
      setError("声音引擎未启动，请停止后重试");
      setRunning(false);
      return;
    }

    const loop = async () => {
      while (!stopped) {
        const block = transfer.encoder.encode(sequence);
        const frame = packFrame({ ...transfer.header, sequence }, block);
        const pcm = encodeAudioFrame(frame, audioProfile, ctx.sampleRate);
        const buffer = ctx.createBuffer(1, pcm.length, ctx.sampleRate);
        buffer.copyToChannel(new Float32Array(pcm), 0);
        const source = ctx.createBufferSource();
        source.buffer = buffer;
        source.connect(ctx.destination);
        audioSourceRef.current = source;
        await new Promise<void>((resolve) => {
          source.onended = () => resolve();
          source.start();
        });
        if (stopped) break;
        sequence++;
        audioSequenceRef.current = sequence;
      }
    };

    void loop().catch((cause) => {
      if (stopped) return;
      setError(cause instanceof Error ? cause.message : String(cause));
      setRunning(false);
    });

    return () => {
      stopped = true;
      try { audioSourceRef.current?.stop(); } catch { /* ignore */ }
      audioSourceRef.current = null;
    };
  }, [carrier, audioProfile, running, transfer]);

  // QR 展示窗口关闭时自动停止传输
  useEffect(() => {
    if (carrier === "audio" || !running) return;
    const unlisten = on("qr-display-closed", () => {
      setRunning(false);
      if (!stopEmittedRef.current) {
        send("qr-stop");
        stopEmittedRef.current = true;
      }
    });
    return () => { unlisten.then((fn) => fn()); };
  }, [carrier, running]);

  async function startTransfer() {
    setError("");
    try {
      if (!file) throw new Error("请选择文件");

      // 声音模式下在用户手势内创建/恢复 AudioContext，满足浏览器自动播放策略
      if (carrier === "audio") {
        const ctx = audioContextRef.current ?? new AudioContext({ sampleRate: AUDIO_SAMPLE_RATE });
        audioContextRef.current = ctx;
        await ctx.resume();
      }

      const bytes = new Uint8Array(await file.arrayBuffer());

      if (carrier === "audio" && bytes.length > AUDIO_MAX_FILE_SIZE) {
        throw new Error("声音模式约为每秒 8–12 字节，仅适合 64 KB 内的短数据；较大内容请使用 QR 模式");
      }

      const payload = await packTransfer(file.name, file.type || "application/octet-stream", bytes);
      const sessionId = crypto.getRandomValues(new Uint32Array(1))[0]! || 1;

      const actualBlockSize = blockSize;

      const encoder = new LTEncoder(payload.container, actualBlockSize, sessionId);
      if (encoder.blockCount > 0xffff) throw new Error("当前帧容量不足，请提高每帧字节数");
      const header = makeFrameHeader(payload.container, actualBlockSize, sessionId, 0);
      setTransfer({
        encoder,
        header,
        fileName: payload.fileName,
        fileSize: payload.originalBytes.length,
        containerSize: payload.container.length,
      });

      // QR 模式：打开独立展示窗口并发送元信息
      if (carrier !== "audio") {
        let notifyReady!: () => void;
        const ready = new Promise<void>((resolve) => {
          notifyReady = resolve;
        });
        // 必须先监听再打开窗口，避免新窗口加载很快时错过 ready 事件。
        const unlistenReady = await on("qr-display-ready", notifyReady);
        try {
          await openFunctionWindow("qr-display");
          await ready;
          await send("qr-meta", `${encoder.blockCount.toLocaleString()} 块 · ${formatBytes(payload.container.length)} · ~${estimatedRate} KB/s`);
        } finally {
          unlistenReady();
        }
      }

      setRunning(true);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }

  function stopTransfer() {
    if (!stopEmittedRef.current && carrier !== "audio") {
      send("qr-stop");
      stopEmittedRef.current = true;
    }
    setRunning(false);
  }

  function chooseFile(f: File | undefined) {
    if (!f) return;
    const limit = carrier === "audio" ? AUDIO_MAX_FILE_SIZE : MAX_FILE_SIZE;
    if (f.size > limit) {
      setError(carrier === "audio" ? "声音模式文件不能超过 64 KB" : "文件不能超过 64 MB");
      return;
    }
    setError("");
    setFile(f);
    setTransfer(null);
    setRunning(false);
  }

  const estimatedRate = Math.round((blockSize * fps * (carrier === "color" ? 3 : 1)) / 1.2 / 1024);

  function audioRateText() {
    const bytesPerSec = Math.round((blockSize * 1000) / audioFrameDurationMs(blockSize, audioProfile));
    if (bytesPerSec < 1024) return `${bytesPerSec} B/s`;
    return `${(bytesPerSec / 1024).toFixed(1)} KB/s`;
  }

  return (
    <WindowFrame className="barrier-break" title="折跃门" onClose={onClose}>

      <div className="bb-body">
        {/* 载体选择 */}
        <div className="bb-carrier">
          {(["color", "qr", "audio"] as const).map((mode) => (
            <label key={mode} className={`bb-carrier-option${carrier === mode ? " checked" : ""}`}>
              <input
                type="radio"
                name="carrier"
                value={mode}
                checked={carrier === mode}
                onChange={() => {
                  setCarrier(mode);
                  setBlockSize(mode === "audio" ? 64 : 1200);
                  setTransfer(null);
                  setRunning(false);
                  if (mode === "audio" && file && file.size > AUDIO_MAX_FILE_SIZE) {
                    setError("当前文件超过声音模式的 64 KB 限制，请改用 QR 模式");
                  } else {
                    setError("");
                  }
                }}
                disabled={running}
              />
              <span>{mode === "color" ? "彩色" : mode === "qr" ? "黑白" : "声音"}</span>
            </label>
          ))}
        </div>

        {/* 文件选择 */}
        <label className="bb-file-drop">
          <span className="bb-file-name">
            {file ? file.name : "拖入或选择文件"}
          </span>
          <span className="bb-file-size">
            {file ? formatBytes(file.size) : carrier === "audio" ? "最大 64 KB" : "最大 64 MB"}
          </span>
          <input
            type="file"
            disabled={running}
            onChange={(e) => chooseFile(e.target.files?.[0])}
          />
        </label>

        {/* 设置项 */}
        <div className="bb-settings">
          {carrier === "audio" ? (
            <>
              <label>
                <span>每帧字节</span>
                <select
                  value={blockSize}
                  onChange={(e) => setBlockSize(Number(e.target.value))}
                  disabled={running}
                >
                  {AUDIO_BLOCK_OPTIONS.map((v) => (
                    <option key={v} value={v}>{v}</option>
                  ))}
                </select>
              </label>
              <label>
                <span>音质</span>
                <select
                  value={audioProfile}
                  onChange={(e) => setAudioProfile(e.target.value as AudioProfile)}
                  disabled={running}
                >
                  <option value="stable">稳定</option>
                  <option value="fast">快速</option>
                </select>
              </label>
            <span className="bb-rate">~{audioRateText()}</span>
            </>
          ) : (
            <>
              <label>
                <span>每帧字节</span>
                <select
                  value={blockSize}
                  onChange={(e) => setBlockSize(Number(e.target.value))}
                  disabled={running}
                >
                  {BLOCK_OPTIONS.map((v) => (
                    <option key={v} value={v}>{v}</option>
                  ))}
                </select>
              </label>
              <label>
                <span>播放帧率</span>
                <select
                  value={fps}
                  onChange={(e) => setFps(Number(e.target.value))}
                  disabled={running}
                >
                  {[10, 15, 20, 24, 30].map((v) => (
                    <option key={v} value={v}>{v} fps</option>
                  ))}
                </select>
              </label>
              <label>
                <span>纠错等级</span>
                <select
                  value={ecc}
                  onChange={(e) => setEcc(e.target.value as QrEcc)}
                  disabled={running}
                >
                  <option value="L">L · 快速</option>
                  <option value="M">M · 稳定</option>
                </select>
              </label>
            </>
          )}
        </div>

        {error && <div className="pang-error bb-error" role="alert">{error}</div>}

        {/* 操作按钮 */}
        <div className="bb-actions">
          {!running ? (
            <button
              className="pang-btn primary bb-start block"
              type="button"
              onClick={startTransfer}
              disabled={!file}
            >
              ▶
            </button>
          ) : (
            <button
              className="pang-btn danger bb-stop block"
              type="button"
              onClick={stopTransfer}
            >
              ■
            </button>
          )}
        </div>
      </div>
    </WindowFrame>
  );
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
