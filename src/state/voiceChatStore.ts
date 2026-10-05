/**
 * voiceChatStore.ts — 聊天窗口状态容器（TAP-02）
 *
 * ## 为什么要「每窗口独立」
 *
 * 桌宠是 Tauri 多窗口应用：主宠窗口、聊天窗口、传送门窗口、设置窗口
 * 各自是独立 webview。状态若挂在模块顶层的单例上：
 *   - 开发期同页挂两个实例会互相污染；
 *   - 单元测试无法造出干净实例，跑一条用例污染下一条；
 *   - 窗口被复用（`show_function_window` 只隐藏不销毁）时状态生命周期
 *     与组件生命周期脱节。
 *
 * 因此这里导出**工厂** `createVoiceChatStore()`：调用一次得一份独立实例。
 * 组件内用 `useRef` 惰性创建，天然做到「一个窗口一份状态」。
 *
 * ## 分层
 *
 *   - 纯逻辑（可单测、无 React）：`conversationMachine` / `frameThrottle`
 *   - 本文件：把两者与 I/O（fetch / Tauri invoke）接起来的状态容器
 *   - 组件：只读状态、发动作，不含状态流转判断
 *
 * 状态机管「能不能推进」，本文件管「推进了要做什么 I/O」。
 */

import { createStore, type StoreApi } from "zustand/vanilla";
import {
  initialConversationState,
  isBusy,
  reduceConversation,
  type ConversationEffect,
  type ConversationEvent,
  type ConversationPhase,
  type ConversationState,
} from "./conversationMachine";
import type { AcpToolCallRecord } from "../shared/rpc";
import {
  createFrameThrottle,
  createTimedThrottle,
  type FrameThrottle,
  type TimedThrottle,
} from "./frameThrottle";
import { STORAGE_KEYS } from "./deps";

/** 聊天消息。 */
export interface ChatMessage {
  id: number;
  role: "user" | "pet";
  text: string;
  /** 消息创建时间（ISO 8601）；旧缓存可能没有该字段。 */
  createdAt?: string;
  /** 等待助手回复中。 */
  pending?: boolean;
  /** ACP 委派模式下附加的执行元数据。 */
  acpData?: {
    thought: string;
    toolCalls: AcpToolCallRecord[];
    agent: string;
  };
}

/** 消息反馈。 */
export type Feedback = "up" | "down";

/** 聊天通道路由方式。 */
export type ChatMode = "auto" | "server" | "acp";

/** Server 连接状态：null=检测中, true=在线, false=离线。 */
export type OnlineState = boolean | null;

/**
 * 状态容器的依赖注入项。
 *
 * 全部可选且都有安全默认值：单测可只注入 `fetchImpl` 与 `callImpl`，
 * 生产环境由 `createDefaultDeps()` 从真实实现构造。
 */
export interface VoiceChatDeps {
  /** 读取本地缓存消息。 */
  readCachedMessages: () => ChatMessage[];
  /** 客户端配置；null 表示尚未从服务器取得。 */
  getClientConfig: () => unknown;
  /** 发起 HTTP 请求。 */
  fetchImpl: typeof fetch;
  /** 调用后端命令（Tauri invoke 的薄封装）。 */
  callImpl: (command: string, args?: Record<string, unknown>) => Promise<unknown>;
  /** 当前是否运行在 Tauri 环境。 */
  isDesktop: () => boolean;
  /** 读取本地存储。 */
  storageGet: (key: string) => string | null;
  /** 写入本地存储。 */
  storageSet: (key: string, value: string) => void;
  /** 移除本地存储项。 */
  storageRemove: (key: string) => void;
}

export interface VoiceChatState extends ConversationState {
  // ── 会话数据 ────────────────────────────────────────────────
  messages: ChatMessage[];
  /** 顶部折叠未渲染的旧消息条数。 */
  headOmitted: number;
  inputText: string;
  error: string;
  feedback: Record<number, Feedback>;
  /** 刚被复制的消息 id；用于图标切换。 */
  copiedId: number | null;
  /** 消息 id 游标。 */
  nextMessageId: number;
  /** 会话是否被挂起（关窗/清空中）。 */
  confirmClear: boolean;
  isClearing: boolean;
  /** Server 在线状态。 */
  serverOnline: OnlineState;
  /** 登录状态：null=检测中, true=已登录, false=未登录。 */
  robotLoggedIn: boolean | null;
  loggingIn: boolean;
  petName: string;
  chatMode: ChatMode;
  modeMenuOpen: boolean;
  showToolTrace: boolean;
  /** 是否正在录音（UI 展示「正在聆听」）。 */
  isListening: boolean;
  /** 显示「回到最新」悬浮按钮。 */
  showLatestButton: boolean;
}

export interface VoiceChatActions {
  /** 施加状态机事件，并执行转移声明的副作用。 */
  dispatch: (event: ConversationEvent) => void;
  /** 记录本轮 STT 中间文本（时间窗节流 120ms）。 */
  pushPartial: (text: string) => void;
  /** 立即刷出待写的中间文本（终态用）。 */
  flushPartial: () => void;
  /** 丢弃中间文本：清掉节流缓冲与已显示文本，不再刷出（识别结束/出错/停止时用）。 */
  discardPartial: () => void;
  /** 追加 token 增量（帧节流）。 */
  appendStream: (messageId: number, chunk: string) => void;
  /** 终态：把累积的流式文本落到消息上并结束流式。 */
  settleMessage: (messageId: number, text: string) => void;
  /** 直接设置某条消息的完整文本。 */
  setMessageText: (messageId: number, text: string) => void;
  /** 标记消息不再处于 pending；文本为空时填入兜底文案。 */
  finishMessage: (messageId: number, fallbackText?: string) => void;
  /** 替换整份消息列表。 */
  setMessages: (messages: ChatMessage[]) => void;
  /** 清空全部会话状态（清空记录用）。 */
  resetConversation: () => void;
  /** 标记所有 pending 消息已结束（取消时用）。 */
  cancelPendingMessages: () => void;
  /** 取下一个消息 id。 */
  allocateMessageId: () => number;
  setInputText: (value: string) => void;
  setError: (value: string) => void;
  setHeadOmitted: (value: number) => void;
  setFeedback: (messageId: number, value: Feedback) => void;
  clearFeedback: () => void;
  setCopiedId: (value: number | null) => void;
  setConfirmClear: (value: boolean) => void;
  setIsClearing: (value: boolean) => void;
  setServerOnline: (value: OnlineState) => void;
  setRobotLoggedIn: (value: boolean | null) => void;
  setLoggingIn: (value: boolean) => void;
  setPetName: (value: string) => void;
  setChatMode: (value: ChatMode) => void;
  setModeMenuOpen: (value: boolean) => void;
  setShowToolTrace: (value: boolean) => void;
  setIsListening: (value: boolean) => void;
  setShowLatestButton: (value: boolean) => void;
  /** 释放帧/时间窗节流器（窗口卸载时调用）。 */
  dispose: () => void;
}

export type VoiceChatStore = VoiceChatState & VoiceChatActions;

/**
 * 状态容器的**句柄**：state + actions + zustand 的 `getState`/`setState`/`subscribe`。
 *
 * 组件里两种访问都要有，因此对外暴露句柄而非裸 state：
 *   - 渲染期：`useVoiceChatState(store)` 订阅；
 *   - 回调 / 事件监听：`store.getState().xxx` 读最新值
 *     （监听器只注册一次，闭包捕获的 state 会过期）。
 */
export type VoiceChatStoreApi = StoreApi<VoiceChatStore>;

/** 首次进入聊天页只展示最近 N 条。 */
export const INITIAL_BATCH = 6;

/** STT 中间文本的最小刷新间隔（毫秒）。 */
const PARTIAL_THROTTLE_MS = 120;

/** 运行期持有的依赖（不进入 state，避免无谓重渲染）。 */
interface Runtime {
  deps: VoiceChatDeps;
  /** 流式 token 的帧节流器。 */
  streamThrottle: FrameThrottle;
  /** STT 中间文本的时间窗节流器。 */
  partialThrottle: TimedThrottle<string>;
  /** 流式 token 的帧缓冲：messageId → 待追加文本。 */
  buffer: Map<number, string>;
}

/**
 * 创建一个独立的聊天状态实例。
 *
 * @param deps 依赖注入；生产用 `createDefaultDeps()`，测试可注入桩
 */
export function createVoiceChatStore(deps: VoiceChatDeps): {
  store: VoiceChatStoreApi;
  runtime: Runtime;
} {
  const initialMessages = deps.readCachedMessages();

  const runtime: Runtime = {
    deps,
    streamThrottle: null as unknown as FrameThrottle,
    partialThrottle: null as unknown as TimedThrottle<string>,
    buffer: new Map(),
  };

  // 先建 store（帧节流回调里要用 set），再回填节流器 —— 闭包引用 store 变量。
  const store = createStore<VoiceChatStore>((set, get) => {
    const patchMessage = (messageId: number, patch: (message: ChatMessage) => ChatMessage) => {
      set((state) => ({
        messages: state.messages.map((message) =>
          message.id === messageId ? patch(message) : message,
        ),
      }));
    };

    /** 执行状态机转移声明的副作用（I/O 集中在状态机之外）。 */
    const runEffects = (effects: ConversationEffect[]) => {
      for (const effect of effects) {
        if (effect === "stop_stt" && deps.isDesktop()) {
          void deps.callImpl("stop_stt", { discard: true }).catch(console.error);
        } else if (effect === "cancel_tts" && deps.isDesktop()) {
          void deps.callImpl("cancel_tts").catch(console.error);
        }
        // reset_tts_stream 只清理本地缓冲，由下方 buffer 清空统一处理
      }
    };

    return {
      ...initialConversationState(),
      messages: initialMessages,
      headOmitted: Math.max(0, initialMessages.length - INITIAL_BATCH),
      inputText: "",
      error: "",
      feedback: {},
      copiedId: null,
      nextMessageId: initialMessages.reduce(
        (max, message) => Math.max(max, message.id),
        0,
      ) + 1,
      confirmClear: false,
      isClearing: false,
      serverOnline: null,
      robotLoggedIn: null,
      loggingIn: false,
      petName: "蓝胖子",
      chatMode: readChatMode(deps),
      modeMenuOpen: false,
      showToolTrace: true,
      isListening: false,
      showLatestButton: false,

      dispatch(event) {
        const { next, effects } = reduceConversation(get(), event);
        if (effects.includes("reset_tts_stream")) {
          runtime.buffer.clear();
          runtime.streamThrottle.cancel();
        }
        runEffects(effects);
        // 状态机可能返回同一引用（非法转移），此时跳过 set 避免无谓渲染
        if (next !== get()) set(next);
      },

      pushPartial(text) {
        runtime.partialThrottle.push(text);
      },

      flushPartial() {
        runtime.partialThrottle.flush();
      },

      discardPartial() {
        runtime.partialThrottle.cancel();
        set({ partialText: "" });
      },

      appendStream(messageId, chunk) {
        runtime.buffer.set(messageId, (runtime.buffer.get(messageId) ?? "") + chunk);
        runtime.streamThrottle.schedule();
      },

      settleMessage(messageId, text) {
        runtime.streamThrottle.flush();
        const pending = runtime.buffer.get(messageId) ?? "";
        runtime.buffer.delete(messageId);
        patchMessage(messageId, (message) => ({
          ...message,
          // 终态自带全文；为空时用累积增量兜底（终态先于最后几个 token 到达）
          text: text || message.text + pending,
          pending: false,
        }));
      },

      setMessageText(messageId, text) {
        patchMessage(messageId, (message) => ({ ...message, text }));
      },

      finishMessage(messageId, fallbackText) {
        patchMessage(messageId, (message) => ({
          ...message,
          pending: false,
          text: message.text || fallbackText || "",
        }));
      },

      setMessages(messages) {
        set({ messages });
      },

      resetConversation() {
        runtime.buffer.clear();
        runtime.streamThrottle.cancel();
        runtime.partialThrottle.cancel();
        set({
          messages: [],
          headOmitted: 0,
          feedback: {},
          copiedId: null,
          inputText: "",
          error: "",
          nextMessageId: 1,
        });
      },

      cancelPendingMessages() {
        set((state) => ({
          messages: state.messages.map((message) =>
            message.pending
              ? { ...message, pending: false, text: message.text || "已取消" }
              : message,
          ),
        }));
      },

      allocateMessageId() {
        const id = get().nextMessageId;
        set({ nextMessageId: id + 1 });
        return id;
      },

      setInputText: (inputText) => set({ inputText }),
      setError: (error) => set({ error }),
      setHeadOmitted: (headOmitted) => set({ headOmitted }),
      setFeedback: (messageId, value) =>
        set((state) => {
          const feedback = { ...state.feedback };
          // 再次点击同一项 = 取消反馈
          if (feedback[messageId] === value) delete feedback[messageId];
          else feedback[messageId] = value;
          return { feedback };
        }),
      clearFeedback: () => set({ feedback: {} }),
      setCopiedId: (copiedId) => set({ copiedId }),
      setConfirmClear: (confirmClear) => set({ confirmClear }),
      setIsClearing: (isClearing) => set({ isClearing }),
      setServerOnline: (serverOnline) => set({ serverOnline }),
      setRobotLoggedIn: (robotLoggedIn) => set({ robotLoggedIn }),
      setLoggingIn: (loggingIn) => set({ loggingIn }),
      setPetName: (petName) => set({ petName }),
      setChatMode: (chatMode) => set({ chatMode }),
      setModeMenuOpen: (modeMenuOpen) => set({ modeMenuOpen }),
      setShowToolTrace: (showToolTrace) => set({ showToolTrace }),
      setIsListening: (isListening) => set({ isListening }),
      setShowLatestButton: (showLatestButton) => set({ showLatestButton }),

      dispose() {
        runtime.streamThrottle.cancel();
        runtime.partialThrottle.cancel();
        runtime.buffer.clear();
      },
    };
  });

  // 节流器需要回写 store，因此在 store 建好后回填
  runtime.streamThrottle = createFrameThrottle(() => {
    const snapshot = runtime.buffer;
    if (snapshot.size === 0) return;
    // 先取出再 set：set 回调内再读 buffer 会拿到已清空的快照
    const entries = Array.from(snapshot.entries());
    snapshot.clear();
    store.setState((state) => ({
      messages: state.messages.map((message) => {
        const entry = entries.find(([id]) => id === message.id);
        return entry ? { ...message, text: message.text + entry[1] } : message;
      }),
    }));
  });

  runtime.partialThrottle = createTimedThrottle<string>(
    PARTIAL_THROTTLE_MS,
    (text) => store.setState({ partialText: text }),
  );

  return { store, runtime };
}

/** 从本地存储读取聊天通道；缺省或非法值回落 `auto`。 */
function readChatMode(deps: VoiceChatDeps): ChatMode {
  const stored = deps.storageGet(STORAGE_KEYS.chatMode);
  return stored === "server" || stored === "acp" ? stored : "auto";
}

/**
 * 新一轮用户发言在消息列表中的**锚点下标**。
 *
 * 助手还在回复上一轮时（最后一条用户消息之后存在 `pending` 消息），
 * 新识别的这一轮属于「用户侧」：它应当紧跟在那条用户消息之后、AI 回复之前，
 * 而不是被正在流式输出的回复压到列表最末尾——否则同一条提问被拆到了
 * 助手回复的两侧，看起来像两个来回。尾部没有待完成的回复时（上一轮已答完）
 * 返回 `messages.length`，即普通追加。
 *
 * 无用户消息时也返回 `messages.length`。
 */
export function userTurnAnchorIndex(messages: ChatMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i].role !== "user") continue;
    const replying = messages.slice(i + 1).some((message) => message.pending);
    return replying ? i + 1 : messages.length;
  }
  return messages.length;
}

/** 在指定下标处插入消息；下标越界时退化为追加到末尾。 */
export function insertMessageAt(
  messages: ChatMessage[],
  index: number,
  message: ChatMessage,
): ChatMessage[] {
  if (index < 0 || index > messages.length) return [...messages, message];
  return [...messages.slice(0, index), message, ...messages.slice(index)];
}

/** 当前是否处于「助手正在产出」，供 UI 决定按钮可用性。 */
export function selectBusy(state: VoiceChatState): boolean {
  return isBusy(state);
}

/** 供 UI 读取的阶段语义（避免组件里出现裸字符串比较）。 */
export function selectPhase(state: VoiceChatState): ConversationPhase {
  return state.phase;
}
