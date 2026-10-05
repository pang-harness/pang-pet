export interface FixedChatSessionConfig {
  key: string;
  id: string;
  title: string;
  description: string;
  admin_only: boolean;
}

export interface ClientConfig {
  version: number;
  chat: {
    model: string;
    resolved_model: string;
    models: string[];
    mode: "auto" | "chat" | "research";
    max_steps: number;
    use_memory: boolean;
    fixed_sessions: FixedChatSessionConfig[];
  };
  desktop: {
    session_key: string;
    status_poll_interval_ms: number;
    request_timeout_ms: number;
  };
}

/** 构建期注入的默认 Server 地址；用户可在设置页覆盖。 */
export const DEFAULT_SERVER_URL = (
  import.meta.env.VITE_PANG_SERVER_URL || "http://127.0.0.1:5000"
).replace(/\/+$/, "");

const CONFIG_STORAGE_KEY = "pang.desktop.client-config";
const SERVER_URL_STORAGE_KEY = "pang.desktop.server-url";

/**
 * 规范化 Server 地址：去空白、去掉结尾斜杠、补齐 http 协议。
 * 返回 null 表示非法地址。
 */
export function normalizeServerUrl(input: string): string | null {
  const trimmed = input.trim();
  if (!trimmed) return null;
  const withScheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed)
    ? trimmed
    : `http://${trimmed}`;
  try {
    const url = new URL(withScheme);
    if (url.protocol !== "http:" && url.protocol !== "https:") return null;
    return url.toString().replace(/\/+$/, "");
  } catch {
    return null;
  }
}

/** 读取用户配置的 Server 地址，未配置时回退默认值。 */
export function readServerUrl(): string {
  try {
    const stored = localStorage.getItem(SERVER_URL_STORAGE_KEY);
    if (stored) {
      const normalized = normalizeServerUrl(stored);
      if (normalized) return normalized;
    }
  } catch {
    // localStorage 不可用时回退默认值
  }
  return DEFAULT_SERVER_URL;
}

/** 当前生效的 Server 地址（每次调用都重新读取，保证改动即时生效）。 */
export function serverUrl(): string {
  return readServerUrl();
}

/** 是否使用了用户自定义地址。 */
export function hasCustomServerUrl(): boolean {
  return serverUrl() !== DEFAULT_SERVER_URL;
}

// ── 变更通知：同窗口靠订阅，跨窗口尽量靠 BroadcastChannel ──────────
type ServerUrlListener = (url: string) => void;
const listeners = new Set<ServerUrlListener>();

let channel: BroadcastChannel | null = null;
function broadcastChannel(): BroadcastChannel | null {
  if (channel !== null) return channel;
  try {
    channel = new BroadcastChannel("pang.server-url");
    channel.onmessage = () => notifyServerUrlChanged();
  } catch {
    channel = null; // 浏览器/Tauri 不支持时退化为单窗口订阅
  }
  return channel;
}

function notifyServerUrlChanged(): void {
  const url = readServerUrl();
  for (const listener of listeners) listener(url);
}

/** 订阅 Server 地址变更，返回取消订阅函数。 */
export function subscribeServerUrl(listener: ServerUrlListener): () => void {
  listeners.add(listener);
  if (broadcastChannel() === null) {
    // 没有跨窗口通道时，用 storage 事件兜底（同源的其他文档仍可收到）
    window.addEventListener("storage", notifyServerUrlChanged);
  }
  return () => {
    listeners.delete(listener);
    if (broadcastChannel() === null) {
      window.removeEventListener("storage", notifyServerUrlChanged);
    }
  };
}

/** 保存 Server 地址并通知订阅者；传入空串表示恢复默认。 */
export function writeServerUrl(input: string): string {
  const normalized = normalizeServerUrl(input);
  if (!normalized) throw new Error("请输入合法的服务器地址，如 http://192.168.1.10:5000");
  try {
    if (normalized === DEFAULT_SERVER_URL) {
      localStorage.removeItem(SERVER_URL_STORAGE_KEY);
    } else {
      localStorage.setItem(SERVER_URL_STORAGE_KEY, normalized);
    }
    // 地址变了，旧的业务配置缓存不再适用
    localStorage.removeItem(CONFIG_STORAGE_KEY);
  } catch {
    throw new Error("本地存储不可用，无法保存服务器地址");
  }
  notifyServerUrlChanged();
  try {
    broadcastChannel()?.postMessage(normalized);
  } catch {
    // 广播失败不影响本次保存
  }
  return normalized;
}

/** 恢复默认 Server 地址。 */
export function resetServerUrl(): string {
  return writeServerUrl(DEFAULT_SERVER_URL);
}

function isClientConfig(value: unknown): value is ClientConfig {
  if (!value || typeof value !== "object") return false;
  const candidate = value as Partial<ClientConfig>;
  return Boolean(
    candidate.chat
    && candidate.desktop
    && Array.isArray(candidate.chat.fixed_sessions)
    && typeof candidate.desktop.session_key === "string"
    && typeof candidate.desktop.request_timeout_ms === "number"
    && typeof candidate.desktop.status_poll_interval_ms === "number",
  );
}

/** 读取上次成功同步的配置，供 Server 暂时离线时启动。 */
export function readCachedClientConfig(): ClientConfig | null {
  try {
    const raw = localStorage.getItem(CONFIG_STORAGE_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    return isClientConfig(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

/** 从 Server 拉取并缓存非敏感客户端配置。 */
export async function fetchClientConfig(): Promise<ClientConfig> {
  const response = await fetch(`${serverUrl()}/api/v1/client/config`);
  const payload = await response.json();
  if (!response.ok || payload.code !== 0 || !isClientConfig(payload.data)) {
    throw new Error(payload.message || `配置请求失败（HTTP ${response.status}）`);
  }
  localStorage.setItem(CONFIG_STORAGE_KEY, JSON.stringify(payload.data));
  return payload.data;
}

export function desktopSessionId(config: ClientConfig): string {
  const session = config.chat.fixed_sessions.find(
    (item) => item.key === config.desktop.session_key,
  );
  if (!session) {
    throw new Error(`Server 未配置桌宠会话：${config.desktop.session_key}`);
  }
  return session.id;
}
