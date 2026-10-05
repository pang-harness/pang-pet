/**
 * deps.ts — 状态容器的生产依赖（TAP-02）
 *
 * 把「真实环境」与「纯状态逻辑」隔开：状态机与 store 不知道 localStorage、
 * Tauri invoke、fetch 的存在，这些都在这里注入。单测则注入桩。
 *
 * 同时提供 `persistMessages` / `readCachedMessages`：
 * 消息持久化原先散在组件的 debounce effect 里，逻辑本身与 UI 无关，
 * 放在此处便于独立验证。
 */

import type { ChatMessage, VoiceChatDeps } from "./voiceChatStore";
import { call, on } from "../shared/rpc";

/** localStorage 键名（集中定义，避免散落字符串拼错）。 */
export const STORAGE_KEYS = {
  apiKey: "pang.desktop.api-key",
  messages: "pang.desktop.messages",
  clearedAt: "pang.desktop.messages-cleared-at",
  chatMode: "pang.desktop.chat-mode",
  permissionMode: "pang.desktop.permission-mode",
} as const;

/** 落盘时延迟（毫秒）：流式期间每个 token 都整份序列化是 O(n²)。 */
const PERSIST_DEBOUNCE_MS = 400;

/**
 * 读取桌宠本地消息缓存；结构非法时返回空数组。
 * 与容器解耦，纯函数，便于单测。
 */
export function parseCachedMessages(raw: string | null): ChatMessage[] {
  if (!raw) return [];
  try {
    const value: unknown = JSON.parse(raw);
    if (!Array.isArray(value)) return [];
    return value.filter((item): item is ChatMessage => Boolean(
      item
      && typeof item === "object"
      && typeof (item as { id?: unknown }).id === "number"
      && ((item as { role?: unknown }).role === "user"
        || (item as { role?: unknown }).role === "pet")
      && typeof (item as { text?: unknown }).text === "string",
    ));
  } catch {
    return [];
  }
}

/**
 * 序列化待落盘的消息：剥离 `pending`（运行期字段，重启后无意义）。
 */
export function serializeMessages(messages: ChatMessage[]): string {
  return JSON.stringify(messages.map(({ pending: _pending, ...rest }) => rest));
}

/**
 * 防抖落盘。返回一个 `schedule` 函数与 `flushNow`：
 * 流式期间延迟到消息停顿时写盘，窗口卸载前 `flushNow` 兜底。
 */
export function createMessagePersister(
  write: (payload: string) => void,
  schedule: (fn: () => void, ms: number) => number = (fn, ms) =>
    window.setTimeout(fn, ms),
  cancel: (handle: number) => void = (handle) => window.clearTimeout(handle),
): {
  schedule: (messages: ChatMessage[]) => void;
  flushNow: () => void;
  cancel: () => void;
} {
  let handle: number | null = null;
  let latest: ChatMessage[] = [];

  const writeNow = () => {
    handle = null;
    write(serializeMessages(latest));
  };

  return {
    /** 记录最新消息并重置防抖窗口。 */
    schedule(messages: ChatMessage[]) {
      latest = messages;
      if (handle !== null) cancel(handle);
      handle = schedule(writeNow, PERSIST_DEBOUNCE_MS);
    },
    /** 立即落盘（窗口卸载前调用，避免最后 400ms 内的消息丢失）。 */
    flushNow() {
      if (handle !== null) {
        cancel(handle);
        handle = null;
      }
      write(serializeMessages(latest));
    },
    /** 丢弃待写内容（清空记录时用，防止旧防抖任务把记录写回来）。 */
    cancel() {
      if (handle !== null) {
        cancel(handle);
        handle = null;
      }
    },
  };
}

/** 是否运行在 Tauri 环境。 */
export function detectDesktop(): boolean {
  return "__TAURI_INTERNALS__" in window;
}

/**
 * 构造生产依赖。
 *
 * @param getClientConfig 返回当前客户端配置（可能为 null）
 */
export function createDefaultDeps(
  getClientConfig: () => unknown,
): VoiceChatDeps {
  return {
    readCachedMessages: () => parseCachedMessages(localStorage.getItem(STORAGE_KEYS.messages)),
    getClientConfig,
    fetchImpl: (...args) => fetch(...args),
    callImpl: (command, args) => call(command as never, args as never) as Promise<unknown>,
    isDesktop: detectDesktop,
    storageGet: (key) => localStorage.getItem(key),
    storageSet: (key, value) => localStorage.setItem(key, value),
    storageRemove: (key) => localStorage.removeItem(key),
  };
}

export { on };
