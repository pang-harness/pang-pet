import { useCallback, useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Download,
  FolderOpen,
  Inbox,
  Laptop,
  Phone,
  Radio,
  Send,
  Server,
  Smartphone,
} from "lucide-react";
import {
  call,
  on,
  type LanDevice,
  type LanIncomingRequest,
  type LanReceiverStatus,
} from "../shared/rpc";
import { WindowFrame } from "./WindowFrame";
import "./LANTransfer.css";

interface LANTransferProps {
  /** 关闭前的业务收尾；隐藏窗口由 WindowFrame 统一处理（接收服务继续运行）。 */
  onClose?: () => void | Promise<void>;
}

/** 通知项 */
interface Notification {
  id: number;
  text: string;
  type: "info" | "success" | "error";
}

function deviceIcon(type: string) {
  const t = type.toLowerCase();
  if (t.includes("mobile") || t.includes("phone")) return <Smartphone size={20} />;
  if (t.includes("desktop") || t.includes("laptop")) return <Laptop size={20} />;
  return <Phone size={20} />;
}

export function LANTransfer({ onClose }: LANTransferProps) {
  // ---- 状态 ----
  const [receiverStatus, setReceiverStatus] = useState<LanReceiverStatus | null>(null);
  const [devices, setDevices] = useState<LanDevice[]>([]);
  const [discovering, setDiscovering] = useState(false);
  const [selectedDevice, setSelectedDevice] = useState<LanDevice | null>(null);
  const [sendPath, setSendPath] = useState("");
  const [sending, setSending] = useState(false);
  // 待确认的入站传输请求（自动接受关闭时由后端推送）
  const [incomingRequest, setIncomingRequest] = useState<LanIncomingRequest | null>(null);
  // 配置
  const [signalAddr, setSignalAddr] = useState("");
  const [notifications, setNotifications] = useState<Notification[]>([]);
  const notifId = useRef(0);

  /** 人类可读的文件大小（后端字段缺失时按 0 处理，避免渲染期抛错整页白屏） */
  const formatSize = (bytes: number): string => {
    const value = Number.isFinite(bytes) ? bytes : 0;
    if (value < 1024) return `${value} B`;
    if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
    return `${(value / 1024 / 1024).toFixed(1)} MB`;
  };

  // 通知
  const notify = useCallback((text: string, type: Notification["type"] = "info") => {
    const id = ++notifId.current;
    setNotifications((prev) => [...prev.slice(-4), { id, text, type }]);
    setTimeout(() => {
      setNotifications((prev) => prev.filter((n) => n.id !== id));
    }, 4000);
  }, []);

  // 加载当前状态
  const loadStatus = useCallback(async () => {
    try {
      const status = await call("lan_get_status");
      setReceiverStatus(status);
      // 兜底：字段缺失时给空串。signalAddr 会进渲染期的 .trim()，一旦是 undefined
      // 就会在 render 中抛错，整个页面崩成白屏（透明窗口看起来就是“闪退”）。
      setSignalAddr(status?.signalingAddr ?? "");
    } catch {
      // 忽略
    }
  }, []);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  // 监听传输事件
  useEffect(() => {
    const unlisten = on("lan-transfer-event", ({ event_type, file_name, message }) => {
      if (event_type === "complete") {
        notify(message ?? `${file_name} 已发送`, "success");
      } else if (event_type === "error") {
        notify(message ?? `${file_name} 发送失败`, "error");
      } else if (event_type === "received") {
        notify(message ?? `已接收: ${file_name}`, "success");
      }
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [notify]);

  // 监听入站传输请求（null = 已处理/已超时，收起确认 UI）
  useEffect(() => {
    const unlisten = on("lan-transfer-request", (req) => {
      setIncomingRequest(req);
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, []);

  // 用户接受/拒收入站请求
  const handleRespondRequest = async (accepted: boolean) => {
    const req = incomingRequest;
    if (!req) return;
    setIncomingRequest(null);
    try {
      await call("lan_respond_request", { requestId: req.requestId, accepted });
      if (!accepted) notify("已拒绝该传输请求", "info");
    } catch (err) {
      notify(`回执失败: ${err}`, "error");
    }
  };

  // 扫描设备（连接信令服务器并列出房间内设备）
  const handleDiscover = async () => {
    setDiscovering(true);
    try {
      const found = await call("lan_discover");
      setDevices(found);
      if (found.length === 0) {
        notify("未发现局域网设备，请确认 Pang Server 已启动且其他设备已打开传送门", "info");
      } else {
        notify(`发现 ${found.length} 台设备`, "success");
      }
    } catch (err) {
      notify(`扫描失败: ${err}`, "error");
    } finally {
      setDiscovering(false);
    }
  };

  // 连接信令服务器
  const handleStartReceiver = async () => {
    try {
      const status = await call("lan_start_receiver");
      setReceiverStatus(status);
      notify("已连接信令服务器", "success");
    } catch (err) {
      notify(`连接失败: ${err}`, "error");
    }
  };

  // 断开信令连接
  const handleStopReceiver = async () => {
    try {
      await call("lan_stop_receiver");
      setReceiverStatus({ running: false, port: 0, saveDir: "", signalingAddr: signalAddr, autoAccept: receiverStatus?.autoAccept ?? false });
      notify("已断开信令连接", "info");
    } catch (err) {
      notify(`断开失败: ${err}`, "error");
    }
  };

  // 自动接受开关
  const handleToggleAutoAccept = async () => {
    const next = !(receiverStatus?.autoAccept ?? false);
    try {
      await call("lan_set_auto_accept", { flag: next });
      setReceiverStatus((prev) => (prev ? { ...prev, autoAccept: next } : prev));
      notify(next ? "已开启自动接受" : "已关闭自动接受", "info");
    } catch (err) {
      notify(`设置失败: ${err}`, "error");
    }
  };

  // 保存信令地址并重连
  const handleSaveSignalAddr = async () => {
    const addr = signalAddr.trim();
    if (!addr) {
      notify("信令地址不能为空", "error");
      return;
    }
    try {
      await call("lan_set_signaling_server", { addr });
      // 断开后重连，让新地址生效
      await call("lan_stop_receiver");
      const status = await call("lan_start_receiver");
      setReceiverStatus(status);
      notify("信令地址已保存并重连", "success");
    } catch (err) {
      notify(`保存失败: ${err}`, "error");
    }
  };

  // 选择保存目录
  const handleChooseSaveDir = async () => {
    try {
      const selected = await open({
        multiple: false,
        directory: true,
        title: "选择接收文件保存目录",
      });
      if (typeof selected === "string") {
        const abs = await call("lan_set_save_dir", { path: selected });
        setReceiverStatus((prev) => (prev ? { ...prev, saveDir: abs } : prev));
        notify(`保存目录已更新: ${abs}`, "success");
      }
    } catch (err) {
      notify(`设置目录失败: ${err}`, "error");
    }
  };

  // 发送文件
  const handleChooseFile = async () => {
    try {
      const selected = await open({
        multiple: false,
        directory: false,
        title: "选择要发送的文件",
      });
      if (typeof selected === "string") {
        setSendPath(selected);
      }
    } catch (err) {
      notify(`选择文件失败: ${err}`, "error");
    }
  };

  const handleSend = async () => {
    if (!selectedDevice || !sendPath.trim()) return;
    setSending(true);
    try {
      await call("lan_send_file", {
        targetFingerprint: selectedDevice.fingerprint,
        filePaths: [sendPath.trim()],
      });
      setSendPath("");
    } catch (err) {
      notify(`发送失败: ${err}`, "error");
    } finally {
      setSending(false);
    }
  };

  return (
    <WindowFrame title="传送门" onClose={onClose}>
      <div className="lan-transfer">
        {/* 信令连接区 */}
        <section className="pang-section">
          <div className="pang-section-header">
            <Server size={18} />
            <span>信令连接</span>
          </div>
          <div className="lan-receiver-status">
            <span className={`pang-dot ${receiverStatus?.running ? "active" : ""}`} />
            <span className="lan-status-text">
              {receiverStatus?.running
                ? "已连接 · 等待其他设备"
                : "未连接"}
            </span>
          </div>
          {receiverStatus?.running && (
            <div className="lan-save-dir" title={receiverStatus.signalingAddr}>
              <Radio size={14} />
              <span>{receiverStatus.signalingAddr}</span>
            </div>
          )}
          {receiverStatus?.running && receiverStatus.saveDir && (
            <div className="lan-save-dir" title={receiverStatus.saveDir}>
              <Download size={14} />
              <span>{receiverStatus.saveDir}</span>
            </div>
          )}
          <div className="lan-receiver-actions">
            {!receiverStatus?.running ? (
              <button
                className="pang-btn primary"
                type="button"
                onClick={() => void handleStartReceiver()}
              >
                连接服务器
              </button>
            ) : (
              <button
                className="pang-btn danger"
                type="button"
                onClick={() => void handleStopReceiver()}
              >
                断开连接
              </button>
            )}
            <button
              className={`pang-btn small ${receiverStatus?.autoAccept ? "active-toggle" : ""}`}
              type="button"
              aria-pressed={receiverStatus?.autoAccept ?? false}
              onClick={() => void handleToggleAutoAccept()}
              title="开启后收到文件自动保存，无需确认"
            >
              自动接受{receiverStatus?.autoAccept ? "开" : "关"}
            </button>
          </div>
        </section>

        {/* 入站接收确认 */}
        {incomingRequest && (
          <section className="pang-section lan-incoming">
            <div className="pang-section-header">
              <Inbox size={18} />
              <span>接收请求</span>
            </div>
            <p className="lan-incoming-text">
              <strong>{incomingRequest.peerName || incomingRequest.peerId}</strong>
              {" 想发送 "}
              {incomingRequest.files.length} 个文件（{formatSize(incomingRequest.totalSize)}）
            </p>
            <ul className="lan-incoming-files">
              {incomingRequest.files.map((f, i) => (
                <li key={`${f.name}-${i}`}>
                  <span className="lan-incoming-file-name" title={f.name}>
                    {f.name}
                  </span>
                  <span className="lan-incoming-file-size">{formatSize(f.size)}</span>
                </li>
              ))}
            </ul>
            <div className="lan-send-form">
              <button
                className="pang-btn danger"
                type="button"
                onClick={() => void handleRespondRequest(false)}
              >
                拒绝
              </button>
              <button
                className="pang-btn primary"
                type="button"
                onClick={() => void handleRespondRequest(true)}
              >
                接收
              </button>
            </div>
          </section>
        )}

        {/* 设备发现区 */}
        <section className="pang-section">
          <div className="pang-section-header">
            <Radio size={18} />
            <span>附近设备</span>
            <button
              className="pang-btn small"
              type="button"
              disabled={discovering}
              onClick={() => void handleDiscover()}
            >
              {discovering ? "扫描中..." : "扫描"}
            </button>
          </div>
          {devices.length === 0 ? (
            <div className="pang-empty">暂无设备，请点击“扫描”连接信令并搜索房间内的设备</div>
          ) : (
            <ul className="lan-device-list">
              {devices.map((d) => (
                <li
                  key={d.fingerprint}
                  className={`pang-list-item lan-device-item ${selectedDevice?.fingerprint === d.fingerprint ? "selected" : ""}`}
                  role="button"
                  tabIndex={0}
                  aria-pressed={selectedDevice?.fingerprint === d.fingerprint}
                  onClick={() => setSelectedDevice(d)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      setSelectedDevice(d);
                    }
                  }}
                >
                  <span className="lan-device-icon">{deviceIcon(d.device_type)}</span>
                  <span className="pang-list-name">{d.alias}</span>
                  <span className="pang-list-meta">{d.device_type || d.protocol}</span>
                </li>
              ))}
            </ul>
          )}
        </section>

        {/* 发送区 */}
        {selectedDevice && (
          <section className="pang-section">
            <div className="pang-section-header">
              <Send size={18} />
              <span>发送到 {selectedDevice.alias}</span>
            </div>
            <div className="lan-send-form">
              <button
                className="pang-btn"
                type="button"
                disabled={sending}
                onClick={() => void handleChooseFile()}
                title="选择要发送的文件"
              >
                <FolderOpen size={16} />
                选择文件
              </button>
              <label className="pang-label lan-visually-hidden" htmlFor="lan-send-path">
                文件路径
              </label>
              <input
                id="lan-send-path"
                className="pang-input"
                type="text"
                placeholder="请选择文件，也可以输入完整路径"
                value={sendPath}
                onChange={(e) => setSendPath(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void handleSend();
                }}
              />
              <button
                className="pang-btn primary"
                type="button"
                disabled={!sendPath.trim() || sending}
                onClick={() => void handleSend()}
              >
                {sending ? "发送中..." : "发送"}
              </button>
            </div>
          </section>
        )}

        {/* 配置区 */}
        <section className="pang-section">
          <div className="pang-section-header">
            <Server size={18} />
            <span>配置</span>
          </div>
          <div className="lan-send-form">
            <label className="pang-label lan-visually-hidden" htmlFor="lan-signal-addr">
              信令服务器地址
            </label>
            <input
              id="lan-signal-addr"
              className="pang-input"
              type="text"
              placeholder="ws://127.0.0.1:5000/pairdrop/server"
              value={signalAddr}
              onChange={(e) => setSignalAddr(e.target.value)}
            />
            <button
              className="pang-btn"
              type="button"
              disabled={!signalAddr.trim()}
              onClick={() => void handleSaveSignalAddr()}
            >
              保存并重连
            </button>
          </div>
          <div className="lan-send-form">
            <button
              className="pang-btn"
              type="button"
              onClick={() => void handleChooseSaveDir()}
              title="选择接收文件的保存目录"
            >
              <Download size={16} />
              接收目录
            </button>
            <span className="lan-config-hint" title={receiverStatus?.saveDir}>
              {receiverStatus?.saveDir ?? "默认: 应用数据目录/lan_received"}
            </span>
          </div>
        </section>

        {/* 通知 */}
        {notifications.length > 0 && (
          <div className="lan-notifications" role="status" aria-live="polite">
            {notifications.map((n) => (
              <div key={n.id} className={`pang-notice lan-notification ${n.type}`}>
                {n.text}
              </div>
            ))}
          </div>
        )}
      </div>
    </WindowFrame>
  );
}
