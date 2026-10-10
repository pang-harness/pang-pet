import { Fragment, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  Bot,
  Check,
  ChevronDown,
  Copy,
  Hand,
  Lock,
  Mic,
  MicOff,
  RefreshCw,
  Send,
  Shield,
  ThumbsDown,
  ThumbsUp,
  Trash2,
  Wifi,
  WifiOff,
  Zap,
} from "lucide-react";
import { isTauri } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  desktopSessionId,
  fetchClientConfig,
  readCachedClientConfig,
  serverUrl,
  type ClientConfig,
} from "../core/clientConfig";
import { call, on } from "../shared/rpc";
import { readSseStream } from "../shared/stream";
import { useAcpAgent } from "../hooks/useAcpAgent";
import { useServerUrl } from "../hooks/useServerUrl";
import { useTypewriter } from "../hooks/useTypewriter";
import {
  buildTraceTurn,
  latestTraceMessageId,
  turnIndexByMessageId,
} from "../core/trace";
import { isBusy } from "../state/conversationMachine";
import { createMessagePersister, createDefaultDeps, STORAGE_KEYS } from "../state/deps";
import { useVoiceChatState, useVoiceChatStore } from "../state/useVoiceChatStore";
import type { ChatMessage as Message, ChatMode } from "../state/voiceChatStore";
import { insertMessageAt, userTurnAnchorIndex } from "../state/voiceChatStore";
import { AgentTrace } from "./AgentTrace";
import "./VoiceChat.css";
import { WindowFrame } from "./WindowFrame";

interface VoiceChatProps {
  /** 关闭前的业务收尾（结束录音）；隐藏窗口由 WindowFrame 统一处理。 */
  onClose?: () => void | Promise<void>;
}

/** 首次进入聊天页时只展示最近 N 条，旧消息通过上划懒加载 */
const INITIAL_BATCH = 6;
/** 每次上划触发加载的旧消息数量 */
const LOAD_MORE_BATCH = 15;

// 复用格式化器，避免流式更新时为每条消息反复构造 Intl 对象。
const messageTimeFormatter = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit", minute: "2-digit", hourCycle: "h23",
});
const messageTimeDetailFormatter = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric", month: "2-digit", day: "2-digit",
  hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23",
});

/** 时间作为消息下方的悬停内容；旧记录没有有效时间时不显示。 */
function MessageTime({ value }: { value?: string }) {
  if (typeof value !== "string") return null;
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) return null;
  const detail = messageTimeDetailFormatter.format(timestamp);
  return (
    <time className="vc-message-time" dateTime={value} title={detail} aria-label={detail}>
      {messageTimeFormatter.format(timestamp)}
    </time>
  );
}

/**
 * 判断识别文本是否包含有效语音内容。
 * STT 常把停顿、呼吸等噪声识别成「。」「，」「？」等纯标点（甚至空串），
 * 去掉所有空白、标点（\p{P}）和符号（\p{S}）后若为空，说明没有实际内容，
 * 这类结果应直接忽略，避免把「。」当成用户消息发送出去。
 */
function hasSpeechContent(text: string): boolean {
  return text.replace(/[\s\p{P}\p{S}]/gu, "").length > 0;
}

/**
 * 判断识别文本是否仅由无意义的填充词/语气词组成。
 * 去掉标点/空白后，若为「嗯」「啊」「哦」「呃」等单字或重复（最多 3 字），
 * 视为无效语音消息，避免触发不必要的 AI 回复。
 */
function isFiller(text: string): boolean {
  const cleaned = text.replace(/[\s\p{P}\p{S}]/gu, "");
  if (cleaned.length === 0) return false;
  return /^[嗯啊哦呃唔呵哈嘿哎呀哟唉嗨喂]{1,3}$/.test(cleaned);
}

/** 解析 Pang API 响应，并把服务端错误转换为可展示的异常。 */
async function readApiResponse(response: Response) {
  const payload = await response.json();
  if (!response.ok || payload.code !== 0) {
    throw new Error(payload.message || `请求失败（HTTP ${response.status}）`);
  }
  return payload.data;
}

/** 逐块解析 fetch 返回的 SSE 响应，委托给共享 transport 抽象 `readSseStream`。 */
async function readSse(
  response: Response,
  onEvent: (eventType: string, data: Record<string, unknown>) => void,
) {
  if (!response.ok) {
    throw new Error(`回复流连接失败（HTTP ${response.status}）`);
  }
  for await (const event of readSseStream<Record<string, unknown>>(
    response.body,
  )) {
    onEvent(event.type, event.data);
  }
}

export function VoiceChat({ onClose }: VoiceChatProps) {
  // 设置页改动 Server 地址后自动重连并重拉配置
  const serverAddress = useServerUrl();

  // ── 状态容器（TAP-02）────────────────────────────────
  // 每个窗口一份独立实例：桌宠是多窗口应用，状态不能挂在模块级单例上。
  // clientConfig 仍留在组件内（它驱动 fetch 重拉，且不参与状态机流转）。
  const [clientConfig, setClientConfig] = useState<ClientConfig | null>(
    readCachedClientConfig,
  );
  const clientConfigRef = useRef(clientConfig);
  clientConfigRef.current = clientConfig;

  // 依赖工厂：每次渲染新对象，hook 内部按 ref 判空只创建一次 store
  const store = useVoiceChatStore(createDefaultDeps(() => clientConfigRef.current));
  const state = useVoiceChatState(store);
  const {
    messages: storeMessages,
    headOmitted,
    inputText,
    error,
    feedback,
    copiedId,
    confirmClear,
    isClearing,
    serverOnline,
    robotLoggedIn,
    loggingIn,
    petName,
    chatMode,
    modeMenuOpen,
    isListening,
    showLatestButton,
    partialText,
    showToolTrace,
  } = state;
  /** 对 pending 状态的 assistant 消息应用打字机效果（30 字/秒）。 */
  const messages = useTypewriter(storeMessages);
  /** 本轮是否正在产出（UI 决定按钮可用性）。 */
  const busy = isBusy(state);

  // ── ACP 权限模式（持久化到 localStorage） ───────────────────
  type PermissionMode = "manual" | "auto" | "full_access";
  const [permissionMode, setPermissionMode] = useState<PermissionMode>(() => {
    const stored = localStorage.getItem(STORAGE_KEYS.permissionMode);
    return stored === "auto" || stored === "full_access" ? stored : "manual";
  });
  const persistPermissionMode = (mode: PermissionMode) => {
    setPermissionMode(mode);
    localStorage.setItem(STORAGE_KEYS.permissionMode, mode);
  };
  const [permMenuOpen, setPermMenuOpen] = useState(false);

  // 记录展开前的可见消息及其位置；在布局提交后还原，避免历史插入导致跳动。
  const historyAnchorRef = useRef<{ element: HTMLElement; top: number } | null>(null);
  // 仅渲染尾部可见消息
  const visibleMessages = messages.slice(headOmitted);
  /**
   * 语音草稿气泡在可见列表中的插入下标。
   *
   * 助手还在回复上一轮时，草稿属于「用户侧」，应紧跟在那条用户消息之后、
   * AI 回复之前，而不是被流式输出的回复压到列表最末尾。识别完成后正式消息
   * 用同一锚点入列（见 `sendMessage`），草稿不会在发送瞬间跳到 AI 回复下面。
   * 减去折叠条数换成可见切片下标；越界时退化为末尾追加。
   */
  const partialSlot = useMemo(() => {
    const visible = Math.max(0, messages.length - headOmitted);
    const anchor = userTurnAnchorIndex(messages) - headOmitted;
    return Math.min(Math.max(anchor, 0), visible);
  }, [messages, headOmitted]);
  // Turn 编号基于全量消息计算：懒加载旧消息时轮次数字不会跳变。
  const messageTurns = useMemo(() => turnIndexByMessageId(messages), [messages]);
  /** 最新一轮 Trace 默认展开，历史轮次折叠。 */
  const latestTraceId = useMemo(() => latestTraceMessageId(messages), [messages]);
  const messagesContentRef = useRef<HTMLDivElement>(null);
  const scrollContainerRef = useRef<HTMLDivElement>(null);
  const lastScrollTopRef = useRef(0);
  /** 用户是否手动向上滚动查看历史（此时暂停自动滚到底） */
  const userScrollingUpRef = useRef(false);
  const statusCheckInFlight = useRef(false);
  const listeningTogglePendingRef = useRef(false);
  const requestAbortRef = useRef<AbortController | null>(null);
  const latestServerTurnRef = useRef<{ key: string; turn: number } | null>(null);
  /** 最新一轮清空时服务端返回的 turn，用于按轮次边界屏蔽旧记录。 */
  /** 本轮识别结束：丢弃中间文本。flush 会把缓冲值刷回状态，
      在 send 清空之后再 flush 反而会复活旧草稿，因此终态一律用 discard。 */
  const discardPartial = useCallback(() => {
    store.getState().discardPartial();
  }, [store]);
  /** 消息落盘器：流式期间延迟到停顿时写盘，避免 O(n²) 序列化。 */
  const persisterRef = useRef(createMessagePersister((payload) => {
    localStorage.setItem(STORAGE_KEYS.messages, payload);
  }));

  useEffect(() => {
    const resume = () => {
      // 清空流程尚未结束时保持挂起，避免旧请求在清理中途回写
      if (!store.getState().isClearing) store.getState().dispatch({ type: "resume" });
    };
    window.addEventListener("focus", resume);
    return () => window.removeEventListener("focus", resume);
  }, [store]);

  // 拉取宠物名称；设置保存后广播 pet-name-changed 即时同步，窗口聚焦时再兜底重拉
  useEffect(() => {
    if (!isTauri()) return;
    const load = () =>
      void call("get_pet_name")
        .then((name) => store.getState().setPetName(name as string))
        .catch(() => {});
    load();
    const unlisten = on("pet-name-changed", (name) => {
      if (name) store.getState().setPetName(name);
    });
    window.addEventListener("focus", load);
    return () => {
      window.removeEventListener("focus", load);
      unlisten.then((fn) => fn());
    };
  }, [store]);

  // ── ACP Agent（离线委派）─────────────────────────────
  const {
    currentRun,
    agentAvailable,
    run: acpRun,
    cancel: acpCancel,
    respondPermission: acpRespondPermission,
    reset: acpReset,
  } = useAcpAgent();

  /**
   * 发送按钮可用性与禁用原因。禁用时把原因写进按钮 title，
   * 否则「服务器离线且本机助手未就绪」这类双不可用场景只有一个灰按钮，
   * 用户无从知道为什么发不出去。
   */
  const sendState = (() => {
    if (!inputText.trim()) return { disabled: true, reason: "输入内容后发送" };
    // 仅 running 时拦截手动发送；preparing 时放开，允许用户用文本输入
    // 覆盖等待中的语音输入（sendMessage 内部也会做同款检查）。
    if (state.phase === "running" || state.suspended) return { disabled: true, reason: "回复生成中，请稍候" };
    if (isClearing) return { disabled: true, reason: "正在清空会话" };
    if (chatMode === "acp") {
      return agentAvailable !== true
        ? { disabled: true, reason: "本机 ACP 助手不可用" }
        : { disabled: false, reason: "发送（走本机 ACP）" };
    }
    if (chatMode === "server") {
      if (serverOnline !== true) return { disabled: true, reason: "服务器离线" };
      return robotLoggedIn !== true
        ? { disabled: true, reason: "请先登录服务器（点击左上角状态徽标）" }
        : { disabled: false, reason: "发送（走服务器）" };
    }
    // 自动：在线走服务器（需登录），离线走 ACP
    if (serverOnline === true) {
      return robotLoggedIn !== true
        ? { disabled: true, reason: "请先登录服务器（点击左上角状态徽标）" }
        : { disabled: false, reason: "发送（走服务器）" };
    }
    return agentAvailable !== true
      ? {
          disabled: true,
          reason: "服务器离线且本机助手未就绪，暂无法发送；"
            + "可在设置中检查服务器地址，服务器恢复后可自动重连",
        }
      : { disabled: false, reason: "发送（服务器离线，走本机助手）" };
  })();

  /** 当前 ACP 运行对应的消息 ID */
  const acpMessageIdRef = useRef<number | null>(null);
  /** 防重复捕获：已处理过的 ACP run ID */
  const lastAcpRunIdRef = useRef<number | null>(null);
  /** ACP 流式 TTS：按句切片状态（跨 token 事件累积，直到遇到句末标点或长度阈值） */
  const ttsStreamRunIdRef = useRef<number | null>(null);
  const ttsSentenceBufferRef = useRef("");

  /**
   * 流式切句器。把 ACP token 增量拼成"自然句"后推给后端 play_tts_chunk，
   * 让 TTS 边合成边播。规则：
   *   - 中英文句末标点（。！？；.!?;:）或换行即视为切分点
   *   - 超过 20 字（约 2-3s 播报）仍未遇到句末，优先在逗号处切，否则硬切
   *   - 都没有则缓存等待下一次 token
   * `flush=true` 时强制把剩余缓存送出（通常在 run complete/cancel 时）。
   */
  const pumpTtsSentences = useCallback((flush: boolean) => {
    const buf = ttsSentenceBufferRef.current;
    if (!buf) return;
    const terminators = /[。！？；.!?;:\n]/;
    const softBreakers = /[，、,]/;
    let remaining = buf;
    const chunks: string[] = [];
    while (remaining.length > 0) {
      // 优先在硬句末切
      const hardIdx = remaining.search(terminators);
      if (hardIdx !== -1) {
        chunks.push(remaining.slice(0, hardIdx + 1));
        remaining = remaining.slice(hardIdx + 1);
        continue;
      }
      // 超过 20 字阈值时强制切割，确保首句延迟 ≤2-3s
      const MAX_CHUNK = 20;
      if (remaining.length >= MAX_CHUNK) {
        // 优先从后往前找逗号/顿号，找不到则在 MAX_CHUNK 处切断
        let cut = MAX_CHUNK;
        for (let i = MAX_CHUNK - 1; i >= 10; i--) {
          if (softBreakers.test(remaining[i])) { cut = i + 1; break; }
        }
        chunks.push(remaining.slice(0, cut).trim());
        remaining = remaining.slice(cut);
        continue;
      }
      break; // 缓冲等更多 token
    }
    if (flush && remaining.trim().length > 0) {
      chunks.push(remaining);
      remaining = "";
    }
    ttsSentenceBufferRef.current = remaining;
    if (chunks.length === 0 || !("__TAURI_INTERNALS__" in window)) return;
    for (const text of chunks) {
      const trimmed = text.trim();
      if (!trimmed) continue;
      call("play_tts_chunk", { text: trimmed }).catch(console.error);
    }
  }, []);

  const loadDesktopSession = useCallback(async (resetHistory = true) => {
    const snapshot = store.getState();
    if (snapshot.suspended) return;
    // 纪元快照：await 之后据此判断本次加载是否已被取消/清空作废
    const epochAtStart = snapshot.epoch;
    const config = clientConfigRef.current;
    if (!config) return;
    const apiKey = localStorage.getItem(STORAGE_KEYS.apiKey);
    if (!apiKey) return;
    const sessionId = desktopSessionId(config);

    const response = await fetch(
      `${serverUrl()}/api/v1/chat/sessions/${encodeURIComponent(sessionId)}`,
      {
        headers: { Authorization: `Bearer ${apiKey}` },
        signal: AbortSignal.timeout(config.desktop.request_timeout_ms),
      },
    );
    if (epochAtStart !== store.getState().epoch) return;
    if (response.status === 404) {
      store.getState().setMessages([]);
      store.getState().setHeadOmitted(0);
      historyAnchorRef.current = null;
      return;
    }

    const session = await readApiResponse(response);
    if (epochAtStart !== store.getState().epoch) return;
    const clearedAt = Number(localStorage.getItem(STORAGE_KEYS.clearedAt) || 0);
    const turnKey = `${STORAGE_KEYS.clearedAt}:${serverUrl()}:${sessionId}:turn`;
    const clearedTurnValue = localStorage.getItem(turnKey);
    const clearedTurn = clearedTurnValue === null ? null : Number(clearedTurnValue);
    const serverMessages = Array.isArray(session.messages) ? session.messages : [];
    const turns = serverMessages.map((message: { turn?: number }) => message.turn)
      .filter((turn: unknown): turn is number => typeof turn === "number");
    latestServerTurnRef.current = turns.length ? { key: turnKey, turn: Math.max(...turns) } : null;
    const history = serverMessages
      .filter((message: { role?: string }) =>
        message.role === "user" || message.role === "assistant")
      // 固定服务器会话不允许删除；本机清理后按时间边界屏蔽旧记录，防止同步复现。
      .filter((message: { created_at?: string; turn?: number }) =>
        !clearedAt || (clearedTurn !== null && typeof message.turn === "number"
          ? message.turn > clearedTurn
          : Date.parse(message.created_at || "") > clearedAt))
      .map((message: { role: string; content?: string; created_at?: string }, index: number) => ({
        id: index + 1,
        role: message.role === "user" ? "user" as const : "pet" as const,
        text: String(message.content || ""),
        createdAt: message.created_at,
      }));
    store.getState().setMessages(history);
    // 续号：历史消息按 1..n 重新编号，游标必须跳过整段历史
    store.setState({ nextMessageId: history.length + 1 });
    // 明确区分首次加载与发送后的同步，不再通过消息数量猜测是否替换会话。
    if (resetHistory) {
      historyAnchorRef.current = null;
      userScrollingUpRef.current = false;
      store.getState().setHeadOmitted(Math.max(0, history.length - INITIAL_BATCH));
    } else {
      store.setState((current) => ({
        headOmitted: Math.min(
          current.headOmitted,
          Math.max(0, history.length - INITIAL_BATCH),
        ),
      }));
    }
  }, [store]);

  const sendMessage = useCallback(async (text: string) => {
    const cleaned = text.trim();
    const before = store.getState();
    // 仅阻止 running 状态（LLM 正在生成）的重复发送；preparing 状态
    // 是 STT 结果的标准入口（state machine 允许 preparing|active|send → running）。
    if (!cleaned || before.phase === "running" || before.suspended) return;
    // 纪元快照：本次发送期间若被取消/清空，后续所有回写都作废
    const epochAtStart = before.epoch;

    if ("__TAURI_INTERNALS__" in window) {
      call("cancel_tts").catch(console.error);
    }

    // ── 聊天通道路由 ────────────────────────────────────
    // auto：服务器在线走服务器，离线且 ACP 可用走本机 ACP；
    // acp：无论服务器状态都走本机 ACP；server：强制走服务器。
    const online = store.getState().serverOnline;
    const mode = store.getState().chatMode;
    const useAcp = agentAvailable === true
      && (mode === "acp" || (mode === "auto" && online === false));
    if (useAcp) {
      if (
        currentRun
        && (currentRun.status === "initializing" || currentRun.status === "running")
      ) {
        store.getState().setError("ACP Agent 正在执行中，请等待完成");
        return;
      }
      if (!agentAvailable) {
        store.getState().setError("本地 ACP Agent 不可用");
        return;
      }

      userScrollingUpRef.current = false;
      historyAnchorRef.current = null;
      store.getState().dispatch({ type: "send" });
      store.getState().setError("");
      const userMessage: Message = {
        id: store.getState().allocateMessageId(),
        role: "user",
        text: cleaned,
        createdAt: new Date().toISOString(),
      };
      const acpMsgId = store.getState().allocateMessageId();
      acpMessageIdRef.current = acpMsgId;

      store.setState((current) => ({
        messages: [
          // 新一轮发言按锚点入列：助手还在回复上一轮时，紧跟在那条用户消息之后；
          // 助手自己的 pending 回复仍追加到末尾，保持「提问在上、回答在下」的阅读顺序。
          ...insertMessageAt(current.messages, userTurnAnchorIndex(current.messages), userMessage),
          { id: acpMsgId, role: "pet", text: "", pending: true, createdAt: userMessage.createdAt },
        ],
      }));

      try {
        // 启动流式 TTS 会话：先清空旧队列并把 AudioService 切到 Speaking；
        // token 监听会判定 run_id 后开始边切句边喂给 play_tts_chunk。
        if ("__TAURI_INTERNALS__" in window) {
          call("tts_begin_stream").catch(console.error);
        }
        ttsSentenceBufferRef.current = "";
        const runId = await acpRun(cleaned);
        if (epochAtStart !== store.getState().epoch) {
          await acpCancel(runId);
          acpReset();
          return;
        }
        ttsStreamRunIdRef.current = runId;
      } catch (acpErr) {
        if (epochAtStart !== store.getState().epoch) return;
        if ("__TAURI_INTERNALS__" in window) {
          call("cancel_tts").catch(() => {});
        }
        ttsStreamRunIdRef.current = null;
        ttsSentenceBufferRef.current = "";
        const message = acpErr instanceof Error ? acpErr.message : "ACP 启动失败";
        store.getState().settleMessage(acpMsgId, message);
        acpMessageIdRef.current = null;
        store.getState().dispatch({ type: "failed" });
        store.getState().setError(message);
      }
      return;
    }

    // ── 在线模式：通过 Pang Server ──────────────────────
    if (online === false && mode === "server") {
      store.getState().setError("服务器离线，无法使用服务器聊天；请切换为「本机 ACP」或「自动」");
      return;
    }
    const config = clientConfigRef.current;
    if (!config) {
      store.getState().setError("尚未从服务器获取客户端配置");
      return;
    }

    const apiKey = localStorage.getItem(STORAGE_KEYS.apiKey);
    if (!apiKey) {
      store.getState().setRobotLoggedIn(false);
      store.getState().setError("请先登录服务器");
      return;
    }

    userScrollingUpRef.current = false;
    historyAnchorRef.current = null;
    store.getState().dispatch({ type: "send" });
    store.getState().setError("");
    const userMessage: Message = {
      id: store.getState().allocateMessageId(),
      role: "user",
      text: cleaned,
      createdAt: new Date().toISOString(),
    };
    const assistantId = store.getState().allocateMessageId();
    const controller = new AbortController();
    requestAbortRef.current = controller;
    store.setState((current) => ({
      messages: [
        // 同 ACP 分支：用户消息按锚点插入，助手 pending 回复追加到末尾
        ...insertMessageAt(current.messages, userTurnAnchorIndex(current.messages), userMessage),
        { id: assistantId, role: "pet", text: "", pending: true, createdAt: userMessage.createdAt },
      ],
    }));

    try {
      const sessionId = desktopSessionId(config);
      const sendResponse = await fetch(
        `${serverUrl()}/api/v1/chat/sessions/${encodeURIComponent(sessionId)}/messages`,
        {
          method: "POST",
          signal: controller.signal,
          headers: {
            Authorization: `Bearer ${apiKey}`,
            "Content-Type": "application/json",
          },
          body: JSON.stringify({
            content: cleaned,
            model: config.chat.model,
            mode: config.chat.mode,
            max_steps: config.chat.max_steps,
            use_memory: config.chat.use_memory,
          }),
        },
      );
      await readApiResponse(sendResponse);
      if (epochAtStart !== store.getState().epoch) return;

      const streamResponse = await fetch(
        `${serverUrl()}/api/v1/chat/sessions/${encodeURIComponent(sessionId)}/events?after=0`,
        {
          signal: controller.signal,
          headers: {
            Authorization: `Bearer ${apiKey}`,
            Accept: "text/event-stream",
          },
        },
      );

      let finalReply = "";
      await readSse(streamResponse, (eventType, data) => {
        if (epochAtStart !== store.getState().epoch) return;
        if (eventType === "token") {
          const chunk = String(data.content || "");
          finalReply += chunk;
          // 帧节流：一轮回复上百个 token，逐个 setState 会打爆渲染
          store.getState().appendStream(assistantId, chunk);
        } else if (eventType === "final_answer") {
          finalReply = String(data.content || finalReply);
          store.getState().setMessageText(assistantId, finalReply);
        } else if (eventType === "error") {
          throw new Error(String(data.message || "回复生成失败"));
        }
      });

      if (epochAtStart !== store.getState().epoch) return;
      // 终态全文优先；为空时用累积增量兜底，并结束 pending
      store.getState().settleMessage(assistantId, finalReply);
      store.getState().dispatch({ type: "stream_end" });
      await loadDesktopSession(false);
      if (epochAtStart !== store.getState().epoch) return;
      if (finalReply && "__TAURI_INTERNALS__" in window) {
        call("play_tts", { text: finalReply }).catch(console.error);
      }
    } catch (sendError) {
      if (epochAtStart !== store.getState().epoch) return;
      const message = sendError instanceof Error ? sendError.message : "发送失败";
      store.getState().setError(message);
      store.getState().finishMessage(assistantId, message);
      store.getState().dispatch({ type: "failed" });
      if (message.includes("401") || message.includes("Unauthorized")) {
        if (localStorage.getItem(STORAGE_KEYS.apiKey) === apiKey) {
          localStorage.removeItem(STORAGE_KEYS.apiKey);
          store.getState().setRobotLoggedIn(false);
        }
      }
    } finally {
      if (epochAtStart === store.getState().epoch) {
        store.getState().finishMessage(assistantId);
        requestAbortRef.current = null;
      }
    }
  }, [store, loadDesktopSession, agentAvailable, currentRun, acpRun, acpCancel, acpReset]);

  // ── 聊天配置：工具调用轨迹开关（设置页可关）────────────
  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    void call("get_chat_config")
      .then((config) => { if (active) store.getState().setShowToolTrace(config.show_tool_trace); })
      .catch(() => { /* 读取失败时保持默认开启 */ });
    const unlisten = on("chat-config-changed", (config) => {
      if (active && config) store.getState().setShowToolTrace(config.show_tool_trace);
    });
    return () => {
      active = false;
      void unlisten.then((dispose) => dispose()).catch(console.error);
    };
  }, [store]);

  // ── localStorage 持久化（防抖 400ms）─────────────────
  // 流式期间每个 token 都整份序列化写盘是 O(n²)；延迟到消息流停顿时落盘。
  useEffect(() => {
    persisterRef.current.schedule(messages);
  }, [messages]);

  // 窗口卸载前强制落盘一次，避免最后 400ms 窗口内的消息丢失
  useEffect(() => () => persisterRef.current.flushNow(), []);

  // ── 历史分批展示：只有用户上划到顶或点击入口才展开 ──────────
  const loadMoreHistory = useCallback(() => {
    if (historyAnchorRef.current) return;
    const remaining = store.getState().headOmitted;
    if (remaining <= 0) return;
    const container = scrollContainerRef.current;
    if (!container) return;
    const top = container.getBoundingClientRect().top;
    const anchor = Array.from(container.querySelectorAll<HTMLElement>(".vc-message")).find(
      (element) => element.getBoundingClientRect().bottom > top,
    );
    if (!anchor) return;
    historyAnchorRef.current = { element: anchor, top: anchor.getBoundingClientRect().top };
    userScrollingUpRef.current = true;
    store.getState().setHeadOmitted(Math.max(0, remaining - LOAD_MORE_BATCH));
  }, [store]);

  // 在浏览器绘制前恢复锚点；同时增长的回复文本不会影响上方阅读位置。
  useLayoutEffect(() => {
    const container = scrollContainerRef.current;
    if (!container) return;
    const anchor = historyAnchorRef.current;
    if (anchor) {
      container.scrollTop += anchor.element.getBoundingClientRect().top - anchor.top;
      historyAnchorRef.current = null;
    } else if (!userScrollingUpRef.current) {
      container.scrollTop = container.scrollHeight;
      store.getState().setShowLatestButton(false);
    }
    lastScrollTopRef.current = container.scrollTop;
  }, [store, headOmitted, messages, partialText]);

  // ── 内容高度变化时跟随最新消息（含展开详情、窗口缩放）───────
  const scrollRafRef = useRef<number | null>(null);
  const scrollToBottom = useCallback(() => {
    if (scrollRafRef.current !== null) return;
    scrollRafRef.current = requestAnimationFrame(() => {
      scrollRafRef.current = null;
      // 排队之后用户可能已上划，执行时必须再次检查。
      const container = scrollContainerRef.current;
      if (!container) return;
      if (userScrollingUpRef.current || historyAnchorRef.current) {
        store.getState().setShowLatestButton(
          container.scrollHeight - container.clientHeight - container.scrollTop > 48,
        );
        return;
      }
      container.scrollTop = container.scrollHeight;
      lastScrollTopRef.current = container.scrollTop;
      store.getState().setShowLatestButton(false);
    });
  }, [store]);

  const returnToLatest = useCallback(() => {
    historyAnchorRef.current = null;
    userScrollingUpRef.current = false;
    store.getState().setShowLatestButton(false);
    scrollToBottom();
  }, [store, scrollToBottom]);

  useEffect(() => {
    // 关闭时滚动可能发生在隐藏视图中；收到原生显示通知后重新定位。
    // 仅当窗口从隐藏→可见过渡时才重置消息视图；已可见时唤醒不触发重置，
    // 避免用户正在翻看历史消息被意外打断。
    const wasHiddenRef = { current: false };
    const onShown = () => {
      if (!wasHiddenRef.current) return;
      wasHiddenRef.current = false;
      const current = store.getState();
      current.setHeadOmitted(Math.max(0, current.messages.length - INITIAL_BATCH));
      returnToLatest();
    };
    const onVisible = () => {
      if (document.visibilityState === "visible") {
        wasHiddenRef.current = false;
        scrollToBottom();
      } else {
        wasHiddenRef.current = true;
      }
    };
    window.addEventListener("focus", scrollToBottom);
    document.addEventListener("visibilitychange", onVisible);
    const unlisten = isTauri() ? on("function-window-shown", onShown) : null;
    return () => {
      window.removeEventListener("focus", scrollToBottom);
      document.removeEventListener("visibilitychange", onVisible);
      void unlisten?.then((dispose) => dispose()).catch(console.error);
    };
  }, [store, returnToLatest, scrollToBottom]);

  useEffect(() => {
    const container = scrollContainerRef.current;
    const content = messagesContentRef.current;
    if (!container || !content) return;
    // 滚动视口高度固定，必须同时观察随消息增长的内层元素。
    const ro = new ResizeObserver(scrollToBottom);
    ro.observe(container);
    ro.observe(content);
    return () => {
      ro.disconnect();
      if (scrollRafRef.current !== null) cancelAnimationFrame(scrollRafRef.current);
      // StrictMode 会重新执行 effect，取消后不清空会永久阻塞后续调度。
      scrollRafRef.current = null;
    };
  }, [scrollToBottom]);

  useEffect(() => {
    const container = scrollContainerRef.current;
    if (!container) return;

    const handleScroll = () => {
      if (historyAnchorRef.current) return;
      const { scrollTop, scrollHeight, clientHeight } = container;
      // WebKit 触控板回弹可能给出负值或超过底部的值，先限定在可滚动范围。
      const maxTop = Math.max(0, scrollHeight - clientHeight);
      const top = Math.max(0, Math.min(scrollTop, maxTop));
      const movingUp = top < lastScrollTopRef.current - 1;
      const nearBottom = maxTop - top <= 48;
      if (nearBottom) userScrollingUpRef.current = false;
      else if (movingUp) userScrollingUpRef.current = true;
      store.getState().setShowLatestButton(!nearBottom);
      lastScrollTopRef.current = top;
      if (movingUp && top < 40) loadMoreHistory();
    };
    // 滚轮本身不代表列表发生滚动：短内容或内嵌思考面板滚动不得暂停跟随。
    // 内容不足一屏时没有 scroll 事件，仍允许在顶部向上滚轮展开历史。
    const handleWheel = (event: WheelEvent) => {
      if (event.deltaY >= 0) return;
      // Trace 面板（思考文本、工具卡片正文）内部滚动不应触发历史加载。
      if (event.target instanceof Element && event.target.closest(".agent-trace, .tool-card")) {
        return;
      }
      if (container.scrollTop < 40) loadMoreHistory();
    };

    container.addEventListener("scroll", handleScroll, { passive: true });
    container.addEventListener("wheel", handleWheel, { passive: true });
    return () => {
      container.removeEventListener("scroll", handleScroll);
      container.removeEventListener("wheel", handleWheel);
    };
  }, [store, loadMoreHistory]);

  // ── ACP 生命周期：流式文本 → 消息 ────────────────────
  useEffect(() => {
    if (!currentRun || acpMessageIdRef.current === null) return;
    if (currentRun.status === "initializing" || currentRun.status === "running") {
      // 记录当前 run ID 用于后续捕获
      lastAcpRunIdRef.current = currentRun.runId;
      // useAcpAgent 内部已做 rAF 合帧，这里拿到的是整段文本，直接覆盖
      store.getState().setMessageText(acpMessageIdRef.current, currentRun.text);
    }
  }, [store, currentRun?.text, currentRun?.status]);

  // ── ACP 流式 TTS：独立监听原始 token 事件，按句切片喂给后端 TTS 队列 ─
  // 不复用 currentRun.text 作增量源，因为 useAcpAgent 内 rAF 合帧后拿不到纯增量；
  // 这里只在当前 run 的生命周期内累积，并在 complete/cancel 时 flush 一次。
  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    const unlistens: Array<() => void> = [];
    let disposed = false;
    (async () => {
      const un = await on("acp:token", (payload) => {
        // acpRun 返回与首个 token 之间存在竞态：若 ref 尚未锁定且本次 ACP 消息仍在进行，
        // 把当前 token 的 run_id 作为流式会话 id，避免丢字。
        if (ttsStreamRunIdRef.current === null) {
          if (acpMessageIdRef.current !== null) {
            ttsStreamRunIdRef.current = payload.run_id;
          } else {
            return;
          }
        }
        if (ttsStreamRunIdRef.current !== payload.run_id) return;
        ttsSentenceBufferRef.current += payload.text;
        pumpTtsSentences(false);
      });
      if (disposed) un();
      else unlistens.push(un);
    })().catch(console.error);
    return () => {
      disposed = true;
      unlistens.forEach((fn) => fn());
      // 组件卸载：丢弃缓冲，取消后端队列（终态 effect 可能来不及执行）
      ttsStreamRunIdRef.current = null;
      ttsSentenceBufferRef.current = "";
      if ("__TAURI_INTERNALS__" in window) {
        call("cancel_tts").catch(() => {});
      }
    };
  }, [pumpTtsSentences]);

  // ── ACP 生命周期：完成/失败/取消 → 固化消息 ─────────
  useEffect(() => {
    if (
      !currentRun
      || acpMessageIdRef.current === null
      || lastAcpRunIdRef.current !== currentRun.runId
    ) return;

    const terminal = currentRun.status === "complete"
      || currentRun.status === "error"
      || currentRun.status === "cancelled";
    if (!terminal) return;

    const msgId = acpMessageIdRef.current;
    lastAcpRunIdRef.current = null;
    acpMessageIdRef.current = null;

    // 终态收尾：把切句缓冲里残留的尾句送出，再关闭流式会话
    if (ttsStreamRunIdRef.current === currentRun.runId) {
      if (currentRun.status === "complete") {
        pumpTtsSentences(true);
      } else if ("__TAURI_INTERNALS__" in window) {
        // 错误/取消：队列里尚未播的句子作废
        call("cancel_tts").catch(console.error);
      }
      if ("__TAURI_INTERNALS__" in window) {
        call("tts_end_stream").catch(console.error);
      }
      ttsStreamRunIdRef.current = null;
      ttsSentenceBufferRef.current = "";
    }

    store.setState((prev) => ({
      messages: prev.messages.map((m) => {
        if (m.id !== msgId) return m;
        if (currentRun.status === "error") {
          return { ...m, text: currentRun.error || "ACP 执行失败", pending: false };
        }
        if (currentRun.status === "cancelled") {
          return { ...m, text: m.text || "已取消", pending: false };
        }
        // complete：TTS 已在流式阶段分片播出，这里不再触发整段 play_tts
        return {
          ...m,
          text: currentRun.text,
          pending: false,
          acpData: {
            thought: currentRun.thought,
            toolCalls: Array.from(currentRun.toolCalls.values()),
            agent: currentRun.agent,
          },
        };
      }),
    }));

    store.getState().dispatch({
      type: currentRun.status === "complete" ? "stream_end" : "failed",
    });
    acpReset();
  }, [store, currentRun?.status, pumpTtsSentences]);

  // Server 地址变更（设置页保存）后立即重拉配置，无需重启窗口
  // 回调读取最新发送逻辑；监听器只注册一次，避免流式更新触发反复 IPC 解绑/绑定。
  const sendMessageRef = useRef(sendMessage);
  sendMessageRef.current = sendMessage;
  useEffect(() => {
    let disposed = false;
    void fetchClientConfig()
      .then((config) => {
        if (!disposed) {
          setClientConfig(config);
          store.getState().setServerOnline(true);
        }
      })
      .catch(() => {
        if (!disposed) store.getState().setServerOnline(false);
      });
    return () => {
      disposed = true;
    };
  }, [store, serverAddress]);

  useEffect(() => {
    if (robotLoggedIn) {
      void loadDesktopSession().catch((loadError) => {
        store.getState().setError(
          loadError instanceof Error ? loadError.message : "加载桌宠对话失败",
        );
      });
    }
  }, [store, loadDesktopSession, robotLoggedIn]);

  useEffect(() => {
    let disposed = false;
    let disposeListeners: (() => void)[] = [];
    const listeners: Promise<() => void>[] = [
      on("stt-partial", (payload) => {
        const current = store.getState();
        if (current.suspended) return;
        const text = payload.trim();
        // 时间窗节流 120ms；最终识别结果不节流（走 stt-result / stt-final）
        current.pushPartial(hasSpeechContent(text) ? text : "");
      }),
      on("stt-result", (payload) => {
        if (store.getState().suspended) return;
        const text = payload.trim();
        // 先丢弃中间文本再发送：send 会清 partialText，若之后 flush 会把旧草稿复活
        discardPartial();
        // 空串、纯标点、或纯语气词（如「嗯。」）视为噪声，直接忽略
        if (hasSpeechContent(text) && !isFiller(text)) void sendMessageRef.current(text);
      }),
      on("stt-final", (payload) => {
        const current = store.getState();
        if (current.suspended) return;
        const text = payload.trim();
        discardPartial();
        // 空串、纯标点、或纯语气词（如「嗯。」）视为噪声，直接忽略
        if (hasSpeechContent(text) && !isFiller(text)) void sendMessageRef.current(text);
        else current.dispatch({ type: "speech_empty" });
        current.setIsListening(false);
      }),
      on("stt-stopped", () => {
        discardPartial();
        store.getState().setIsListening(false);
      }),
      on("stt-error", (payload) => {
        const current = store.getState();
        if (current.suspended) return;
        current.setError(payload);
        discardPartial();
        current.setIsListening(false);
      }),
      on("audio-state-changed", (payload) => {
        const current = store.getState();
        if (current.suspended) return;
        const listening = payload === "listening";
        current.setIsListening(listening);
        // 唤醒词命中：idle/preparing 推进；running 则是打断当前轮次
        if (listening) current.dispatch({ type: "wake" });
      }),
    ];

    void Promise.all(listeners)
      .then((disposers) => {
        if (disposed) {
          disposers.forEach((dispose) => dispose());
          return;
        }
        disposeListeners = disposers;
      })
      .catch((listenError) => {
        if ("__TAURI_INTERNALS__" in window) {
          console.error("注册语音事件监听失败:", listenError);
        }
      });

    return () => {
      disposed = true;
      store.getState().discardPartial();
      disposeListeners.forEach((dispose) => dispose());
    };
  }, [store, discardPartial]);

  /** 定期检测 Server 健康状态和桌宠登录状态 */
  useEffect(() => {
    // 首次打开且无缓存配置时 clientConfig 为 null：必须用与服务端一致的
    // 兜底值继续检测。否则离线期间轮询不会启动，Server 恢复后本页
    // 永远停在「离线」，只能关掉聊天页重开才能恢复。
    const requestTimeoutMs = clientConfig?.desktop.request_timeout_ms ?? 5_000;
    const pollIntervalMs = clientConfig?.desktop.status_poll_interval_ms ?? 10_000;

    const checkStatus = async () => {
      if (statusCheckInFlight.current) return;
      statusCheckInFlight.current = true;
      const checkedApiKey = localStorage.getItem(STORAGE_KEYS.apiKey);

      try {
        const healthResponse = await fetch(`${serverUrl()}/health`, {
          signal: AbortSignal.timeout(requestTimeoutMs),
        });
        if (!healthResponse.ok) throw new Error(`HTTP ${healthResponse.status}`);
        store.getState().setServerOnline(true);

        if (localStorage.getItem(STORAGE_KEYS.apiKey) !== checkedApiKey) return;
        if (!checkedApiKey) {
          store.getState().setRobotLoggedIn(false);
          return;
        }

        const sessionResponse = await fetch(`${serverUrl()}/api/v1/auth/session`, {
          headers: { Authorization: `Bearer ${checkedApiKey}` },
          signal: AbortSignal.timeout(requestTimeoutMs),
        });
        // 登录流程可能在请求期间换入新 Token，旧请求不得覆盖新登录状态。
        if (localStorage.getItem(STORAGE_KEYS.apiKey) !== checkedApiKey) return;

        if (sessionResponse.status === 401) {
          localStorage.removeItem(STORAGE_KEYS.apiKey);
          store.getState().setRobotLoggedIn(false);
          return;
        }
        if (!sessionResponse.ok) {
          throw new Error(`HTTP ${sessionResponse.status}`);
        }
        const session = await sessionResponse.json();
        if (session.code === 0) {
          store.getState().setRobotLoggedIn(true);
        }
      } catch {
        if (localStorage.getItem(STORAGE_KEYS.apiKey) === checkedApiKey) {
          store.getState().setServerOnline(false);
        }
      } finally {
        statusCheckInFlight.current = false;
      }
    };

    // 首次立即检查，后续周期由 Server 配置（无配置时用兜底值）
    checkStatus();
    const timer = setInterval(
      checkStatus,
      pollIntervalMs,
    );
    return () => clearInterval(timer);
  }, [store, clientConfig]);

  /** 设备码授权登录 */
  const startDeviceLogin = async () => {
    if (loggingIn) return;
    const config = clientConfigRef.current;
    if (!config) {
      store.getState().setError("尚未从服务器获取客户端配置");
      return;
    }
    store.getState().setLoggingIn(true);
    store.getState().setError("");

    try {
      // Step 1：申请设备码
      const codeResp = await fetch(`${serverUrl()}/api/v1/auth/device/code`, {
        method: "POST",
        signal: AbortSignal.timeout(config.desktop.request_timeout_ms),
      });
      if (!codeResp.ok) throw new Error("获取设备码失败");
      const codeData = await codeResp.json();
      if (codeData.code !== 0) throw new Error(codeData.message || "获取设备码失败");
      const code = codeData.data.code;
      const verificationUrl = codeData.data.verification_uri_complete;
      const expiresIn = Number(codeData.data.expires_in);
      const pollInterval = Number(codeData.data.interval);
      if (typeof verificationUrl !== "string" || !verificationUrl) {
        throw new Error("Server 未返回设备授权地址");
      }
      if (!(expiresIn > 0) || !(pollInterval > 0)) {
        throw new Error("Server 返回的设备授权时序配置无效");
      }

      // Step 2：打开系统浏览器
      await openUrl(verificationUrl);

      // Step 3：轮询设备码状态
      const deadline = Date.now() + expiresIn * 1000;
      while (Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, pollInterval * 1000));
        try {
          const pollResp = await fetch(
            `${serverUrl()}/api/v1/auth/device/token?code=${code}`,
            {
              signal: AbortSignal.timeout(
                config.desktop.request_timeout_ms,
              ),
            },
          );
          if (!pollResp.ok) continue;
          const pollData = await pollResp.json();
          if (pollData.code !== 0) continue;
          if (pollData.data.status === "authorized") {
            const apiKey = pollData.data.api_key;
            if (typeof apiKey !== "string" || !apiKey) {
              throw new Error("Server 未返回登录凭据");
            }

            const sessionResponse = await fetch(`${serverUrl()}/api/v1/auth/session`, {
              headers: { Authorization: `Bearer ${apiKey}` },
              signal: AbortSignal.timeout(
                config.desktop.request_timeout_ms,
              ),
            });
            const session = await sessionResponse.json();
            if (!sessionResponse.ok || session.code !== 0) {
              throw new Error("登录凭据验证失败");
            }

            localStorage.setItem(STORAGE_KEYS.apiKey, apiKey);
            const online = store.getState();
            online.setServerOnline(true);
            online.setRobotLoggedIn(true);
            online.setLoggingIn(false);
            return;
          }
          if (pollData.data.status === "expired") {
            throw new Error("设备码已过期，请重试");
          }
        } catch (pollErr) {
          if (pollErr instanceof Error && pollErr.message === "设备码已过期，请重试") {
            throw pollErr;
          }
          // 网络抖动，继续轮询
        }
      }
      throw new Error("登录超时，请重试");
    } catch (err) {
      const current = store.getState();
      current.setError(err instanceof Error ? err.message : "登录失败");
      current.setLoggingIn(false);
      current.setServerOnline(false);
      current.setRobotLoggedIn(false);
    }
  };

  /**
   * 先同步封住事件入口，再后台停止任务，防止收尾结果重新产生消息。
   *
   * 「封住入口」现在由状态机的 `suspend` 表达：它自增纪元并置挂起，
   * 所有在途 await 回来后比对纪元即自动作废，不再需要手动维护 suspendedRef。
   */
  const stopChatActivities = useCallback(() => {
    const hadServerRequest = requestAbortRef.current !== null;
    requestAbortRef.current?.abort();
    requestAbortRef.current = null;
    // suspend 幂等：重复调用（如关窗后又清空）不会重复抬纪元
    store.getState().dispatch({ type: "suspend" });
    discardPartial();
    store.getState().setIsListening(false);
    ttsStreamRunIdRef.current = null;
    ttsSentenceBufferRef.current = "";
    acpMessageIdRef.current = null;
    lastAcpRunIdRef.current = null;
    store.getState().cancelPendingMessages();
    const stops: Promise<unknown>[] = [];
    if (
      currentRun
      && (currentRun.status === "initializing" || currentRun.status === "running")
    ) {
      stops.push(acpCancel(currentRun.runId));
    }
    acpReset();
    const apiKey = localStorage.getItem(STORAGE_KEYS.apiKey);
    const config = clientConfigRef.current;
    if (hadServerRequest && config && apiKey) {
      stops.push(fetch(
        `${serverUrl()}/api/v1/chat/sessions/${encodeURIComponent(desktopSessionId(config))}/cancel`,
        {
          method: "POST",
          headers: { Authorization: `Bearer ${apiKey}` },
          signal: AbortSignal.timeout(config.desktop.request_timeout_ms),
        },
      ).then(readApiResponse));
    }
    return Promise.allSettled(stops).then((results) => {
      for (const result of results) {
        if (result.status === "rejected") console.error("停止聊天任务失败:", result.reason);
      }
    });
    // 注：stop_stt / cancel_tts 已由状态机 suspend 的 effects 发出，此处不再重复调用
  }, [store, discardPartial, currentRun, acpCancel, acpReset]);

  const handleClose = useCallback(() => {
    const stopping = stopChatActivities();
    store.getState().setConfirmClear(false);
    // Tauri 关闭时只是隐藏窗口；下次进入仍应从最近一批消息开始。
    historyAnchorRef.current = null;
    userScrollingUpRef.current = false;
    const current = store.getState();
    current.setHeadOmitted(Math.max(0, current.messages.length - INITIAL_BATCH));
    scrollToBottom();
    return stopping.then(() => onClose?.());
  }, [store, stopChatActivities, onClose, scrollToBottom]);

  const clearChat = async () => {
    const before = store.getState();
    if (before.isClearing) return;
    before.setIsClearing(true);
    before.setConfirmClear(false);
    const stopping = stopChatActivities();
    // 清空自身的纪元快照：期间若又发生 cancel，视为别的操作发起的
    const clearEpoch = store.getState().epoch;
    try {
      // 撤销待写任务，防止旧防抖把记录写回来
      persisterRef.current.cancel();
      localStorage.setItem(STORAGE_KEYS.clearedAt, String(Date.now()));
      const lastTurn = latestServerTurnRef.current;
      if (lastTurn) {
        // 服务端时间精确到秒，使用轮次边界，避免同一秒内的新消息被时间过滤掉。
        localStorage.setItem(lastTurn.key, String(lastTurn.turn));
      }
      localStorage.removeItem(STORAGE_KEYS.messages);
      store.getState().resetConversation();
      historyAnchorRef.current = null;
      userScrollingUpRef.current = false;
      await stopping;
      const apiKey = localStorage.getItem(STORAGE_KEYS.apiKey);
      const config = clientConfigRef.current;
      const online = store.getState().serverOnline;
      if (online && config && apiKey) {
        const sessionId = desktopSessionId(config);
        const address = serverUrl();
        const response = await fetch(
          `${address}/api/v1/chat/sessions/${encodeURIComponent(sessionId)}`,
          {
            headers: { Authorization: `Bearer ${apiKey}` },
            signal: AbortSignal.timeout(config.desktop.request_timeout_ms),
          },
        );
        if (response.status !== 404) {
          const session = await readApiResponse(response);
          const turns = (Array.isArray(session.messages) ? session.messages : [])
            .map((message: { turn?: number }) => message.turn)
            .filter((turn: unknown): turn is number => typeof turn === "number");
          if (turns.length) {
            localStorage.setItem(
              `${STORAGE_KEYS.clearedAt}:${address}:${sessionId}:turn`, String(Math.max(...turns)),
            );
          }
        }
      }
      // 取消服务端任务的收尾回复也属于本次清理范围。
      localStorage.setItem(STORAGE_KEYS.clearedAt, String(Date.now()));
    } catch (clearError) {
      store.getState().setError(
        clearError instanceof Error ? clearError.message : "清理聊天记录失败",
      );
    } finally {
      const current = store.getState();
      // 纪元未被其它操作抬高，说明本次清理仍是当前这一轮：解除挂起
      if (clearEpoch === current.epoch) current.dispatch({ type: "resume" });
      current.setIsClearing(false);
    }
  };

  const submitMessage = () => {
    if (!inputText.trim() || state.phase === "running" || state.suspended) return;
    void sendMessage(inputText);
    store.getState().setInputText("");
  };

  const toggleListening = async () => {
    if (listeningTogglePendingRef.current) return;

    const current = store.getState();
    const wasListening = current.isListening;
    listeningTogglePendingRef.current = true;
    current.setError("");
    // 后端停止时会等待识别模型收尾；先更新按钮，避免点击后长时间没有反馈。
    current.setIsListening(!wasListening);
    try {
      if (wasListening) {
        await call("stop_stt");
      } else {
        // 用户主动开麦：解除挂起并推进到 preparing
        current.dispatch({ type: "resume" });
        current.dispatch({ type: "wake" });
        discardPartial();
        await call("start_stt");
      }
    } catch (invokeError) {
      const latest = store.getState();
      latest.setError(
        invokeError instanceof Error ? invokeError.message : String(invokeError),
      );
      try {
        latest.setIsListening((await call("get_audio_state")) === "listening");
      } catch {
        latest.setIsListening(wasListening);
      }
    } finally {
      listeningTogglePendingRef.current = false;
    }
  };

  const copyMessage = async (message: Message) => {
    await navigator.clipboard.writeText(message.text);
    store.getState().setCopiedId(message.id);
    window.setTimeout(() => store.getState().setCopiedId(null), 1200);
  };

  const regenerateMessage = (messageId: number) => {
    const current = store.getState().messages;
    const messageIndex = current.findIndex((message) => message.id === messageId);
    const previousUserMessage = current
      .slice(0, messageIndex)
      .reverse()
      .find((message) => message.role === "user");
    if (previousUserMessage) void sendMessage(previousUserMessage.text);
  };

  // ACP 权限请求（弹窗用）；单独取出便于在 JSX/回调中稳定引用。
  const pendingPermission =
    currentRun && currentRun.status === "running" ? currentRun.permissionRequest : null;

  // ── 自动响应权限请求（非手动模式下跳过弹窗） ───────────────
  useEffect(() => {
    if (!pendingPermission || permissionMode === "manual") return;
    const options = pendingPermission.options;
    if (options.length === 0) {
      void acpRespondPermission(pendingPermission.request_id, null);
      return;
    }
    // 完全访问：优先 allow_always，次选 allow_once
    if (permissionMode === "full_access") {
      const always = options.find((o) => o.kind === "allow_always");
      const once = options.find((o) => o.kind === "allow_once");
      const chosen = always ?? once;
      if (chosen) {
        void acpRespondPermission(pendingPermission.request_id, chosen.option_id);
        return;
      }
    }
    // 自动审批：仅自动放行 allow_always
    if (permissionMode === "auto") {
      const always = options.find((o) => o.kind === "allow_always");
      if (always) {
        void acpRespondPermission(pendingPermission.request_id, always.option_id);
        return;
      }
      // 无 allow_always 时退回到弹窗，不做任何处理
    }
  }, [pendingPermission, permissionMode, acpRespondPermission]);

  /**
   * 语音识别草稿气泡（未发送，文本仍会被后续识别修正）。
   * 空会话时列表里没有可挂载的消息，partialSlot 为 0，需在列表最前单独渲染。
   */
  const partialBubble = partialText ? (
    <article className="vc-message vc-message--user partial">
      <div className="vc-user-bubble">{partialText}<span className="vc-caret" /></div>
    </article>
  ) : null;

  return (
    <WindowFrame className="vc-window" onClose={handleClose} closeImmediately title={
        <div className="vc-title">
          <svg className="vc-logo" viewBox="0 0 1024 1024" width="19" height="19" aria-hidden="true">
            <defs>
              <mask id="vc-logo-hide">
                <rect width="1024" height="1024" fill="#fff" />
                <ellipse cx="512" cy="461" rx="438" ry="357" fill="#000" />
              </mask>
            </defs>
            <g fill="none" stroke="currentColor">
              <ellipse cx="452" cy="512" rx="384" ry="303" strokeWidth="66" mask="url(#vc-logo-hide)" />
              <ellipse cx="512" cy="461" rx="394" ry="314" strokeWidth="87" />
            </g>
            <circle cx="380" cy="461" r="81" fill="currentColor" />
            <circle cx="644" cy="461" r="81" fill="currentColor" />
          </svg>
          <span>{petName}</span>
          <button
            type="button"
            className={`vc-status ${
              serverOnline === null ? "checking"
              : serverOnline && robotLoggedIn ? "online"
              : loggingIn ? "checking"
              : serverOnline ? "logged-out"
              : "offline"
            } ${serverOnline && !robotLoggedIn && !loggingIn ? "clickable" : ""}`}
            title={
              serverOnline === null ? "正在检测连接状态…"
              : loggingIn ? "已打开浏览器，请在页面中确认授权…"
              : serverOnline && robotLoggedIn ? "已登录服务器"
              : serverOnline ? "点击登录服务器"
              : "服务器离线"
            }
            disabled={!serverOnline || robotLoggedIn || loggingIn}
            onClick={() => void startDeviceLogin()}
          >
            {loggingIn ? (
              <Wifi size={14} className="vc-status-icon vc-spin" />
            ) : serverOnline === null ? (
              <Wifi size={14} className="vc-status-icon" />
            ) : serverOnline ? (
              <Wifi size={14} className="vc-status-icon" />
            ) : (
              <WifiOff size={14} className="vc-status-icon" />
            )}
            <span className="vc-status-label">
              {serverOnline === null ? "检测中"
              : loggingIn ? "登录中…"
              : serverOnline && robotLoggedIn ? "已登录"
              : serverOnline ? "点击登录"
              : "离线"}
            </span>
          </button>
          {agentAvailable === true && (chatMode === "acp" || (chatMode === "auto" && serverOnline === false)) && (
            <span className="vc-acp-indicator" title="本地 ACP Agent 就绪">
              <Zap size={11} />
              <span>ACP</span>
            </span>
          )}
        </div>
      }>

      <section className="vc-content" aria-live="polite" ref={scrollContainerRef}>
        <div className="vc-messages" ref={messagesContentRef}>
        {/* 懒加载提示：顶部还有已折叠的旧消息 */}
        {headOmitted > 0 && (
          <button
            type="button"
            className="vc-load-more"
            onClick={loadMoreHistory}
          >
            {`上划或点击加载更早的消息 (${headOmitted} 条)`}
          </button>
        )}
        {partialSlot === 0 && partialBubble}
        {visibleMessages.map((message, index) => {
          const acpData = message.acpData;
          const turnIndex = acpData ? messageTurns.get(message.id) : undefined;
          return (
          <Fragment key={message.id}>
          <article
            className={`vc-message vc-message--${message.role}`}
          >
            {message.role === "user" ? (
              <div className="vc-user-bubble">{message.text}</div>
            ) : (
              <div className="vc-assistant-block">
                <div className="vc-assistant-heading">
                  <strong>{petName}</strong>
                  {acpData ? (
                    <span className="vc-acp-agent-label">ACP · {acpData.agent || "traecli"}</span>
                  ) : (
                    <span>本地助手</span>
                  )}
                </div>
                <div className="vc-assistant-text">
                  {message.text || (message.pending ? "正在思考…" : "")}
                  {message.pending && message.text ? <span className="vc-caret" /> : null}
                </div>

                {/* ACP 执行过程：按 Turn/Step 分段，工具调用渲染为独立卡片 */}
                {showToolTrace && acpData && turnIndex ? (
                  <AgentTrace
                    turn={buildTraceTurn(acpData, turnIndex, !message.pending)}
                    defaultOpen={message.id === latestTraceId}
                  />
                ) : null}

                {!message.pending && <div className="vc-message-actions">
                  <button type="button" title="复制" aria-label="复制回复" onClick={() => void copyMessage(message)}>
                    {copiedId === message.id ? <Check size={16} /> : <Copy size={16} />}
                  </button>
                  <button
                    type="button"
                    title="重新生成"
                    aria-label="重新生成回复"
                    disabled={busy}
                    onClick={() => regenerateMessage(message.id)}
                  >
                    <RefreshCw size={16} />
                  </button>
                  <button
                    type="button"
                    className={feedback[message.id] === "up" ? "selected" : ""}
                    title="有帮助"
                    aria-label="有帮助"
                    onClick={() => store.getState().setFeedback(message.id, "up")}
                  >
                    <ThumbsUp size={16} />
                  </button>
                  <button
                    type="button"
                    className={feedback[message.id] === "down" ? "selected" : ""}
                    title="需改进"
                    aria-label="需改进"
                    onClick={() => store.getState().setFeedback(message.id, "down")}
                  >
                    <ThumbsDown size={16} />
                  </button>
                  <span className="vc-generated-label">由 AI 生成</span>
                </div>}
              </div>
            )}
            <MessageTime value={message.createdAt} />
          </article>
            {/* 识别草稿：插在锚点位置（见 partialSlot），不在列表末尾 */}
            {index + 1 === partialSlot && partialBubble}
          </Fragment>
          );
        })}
        </div>
      </section>

      <footer className="vc-composer-wrap">
        {showLatestButton && (
          <button type="button" className="vc-return-latest" onClick={returnToLatest}>
            <ChevronDown size={14} /> 回到最新
          </button>
        )}
        {confirmClear && (
          <div className="vc-clear-confirm" role="alert">
            <span>清空本机聊天记录并停止当前任务？服务器会话会保留。</span>
            <button type="button" onClick={() => store.getState().setConfirmClear(false)}>取消</button>
            <button type="button" onClick={() => void clearChat()}>确认清空</button>
          </div>
        )}
        {error && <div className="vc-error" role="alert">{error}</div>}
        {isListening && (
          <div className="vc-listening-status">
            <span className="vc-listening-dot" />
            正在聆听
          </div>
        )}
        <div className={`vc-composer ${isListening ? "listening" : ""}`}>
          <textarea
            name="message"
            value={inputText}
            rows={2}
            placeholder={isListening ? "请开始说话…" : `发消息给${petName}`}
            aria-label="消息"
            onChange={(event) => store.getState().setInputText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                submitMessage();
              }
            }}
          />
          <div className="vc-composer-toolbar">
            <div className="vc-mode-wrap">
              <button
                className="vc-model-selector"
                type="button"
                title="选择聊天通道：自动 / 服务器 / 本机 ACP"
                aria-haspopup="menu"
                aria-expanded={modeMenuOpen}
                onClick={() => store.getState().setModeMenuOpen(!modeMenuOpen)}
              >
                {agentAvailable === true && (chatMode === "acp" || (chatMode === "auto" && serverOnline === false)) ? (
                  <Zap size={14} />
                ) : (
                  <Bot size={16} />
                )}
                <span>
                  {chatMode === "auto" ? "自动"
                    : chatMode === "server" ? "服务器"
                    : "本机 ACP"}
                </span>
                <ChevronDown size={14} />
              </button>
              {modeMenuOpen && (
                <>
                  <div
                    className="vc-mode-backdrop"
                    onClick={() => store.getState().setModeMenuOpen(false)}
                  />
                  <div className="vc-mode-menu" role="menu" aria-label="聊天通道">
                    {(["auto", "server", "acp"] as ChatMode[]).map((mode) => {
                      const unavailable = mode === "server"
                        ? serverOnline === false
                        : mode === "acp" ? !agentAvailable : false;
                      const hint = mode === "auto"
                        ? "在线走服务器，离线走 ACP"
                        : mode === "server" ? (serverOnline === false ? "服务器离线" : "始终走服务器")
                        : !agentAvailable ? "ACP 不可用" : "始终走本机 ACP";
                      return (
                        <button
                          key={mode}
                          type="button"
                          role="menuitem"
                          className={`vc-mode-option ${chatMode === mode ? "active" : ""} ${unavailable ? "disabled" : ""}`}
                          disabled={unavailable}
                          onClick={() => {
                            store.getState().setChatMode(mode);
                            localStorage.setItem(STORAGE_KEYS.chatMode, mode);
                            store.getState().setModeMenuOpen(false);
                          }}
                        >
                          <span className="vc-mode-option-label">
                            {mode === "auto" ? "自动" : mode === "server" ? "服务器" : "本机 ACP"}
                          </span>
                          <span className="vc-mode-option-hint">{hint}</span>
                        </button>
                      );
                    })}
                  </div>
                </>
              )}
            </div>
            <div className="vc-send-actions">
              {/* ── 授权方式下拉（紧凑图标按钮） ────────────── */}
              <div className="vc-mode-wrap vc-perm-wrap">
                <button
                  className="vc-mic-button vc-perm-btn"
                  type="button"
                  title={`授权方式：${permissionMode === "manual" ? "手动审批" : permissionMode === "auto" ? "自动审批" : "完全访问"}`}
                  aria-haspopup="menu"
                  aria-expanded={permMenuOpen}
                  onClick={() => setPermMenuOpen(!permMenuOpen)}
                >
                  <Shield size={16} />
                </button>
                {permMenuOpen && (
                  <>
                    <div className="vc-mode-backdrop" onClick={() => setPermMenuOpen(false)} />
                    <div className="vc-mode-menu vc-perm-menu" role="menu" aria-label="默认授权方式">
                      <div className="vc-perm-menu-title">如何批准 Agent 的操作？</div>
                      {([
                        { mode: "manual" as PermissionMode, icon: <Hand size={15} />, label: "手动审批", hint: "重要操作由你确认" },
                        { mode: "auto" as PermissionMode, icon: <Shield size={15} />, label: "自动审批", hint: "由 AI 审核，必要时再询问你" },
                        { mode: "full_access" as PermissionMode, icon: <Lock size={15} />, label: "完全访问", hint: "不经审批，直接在本机运行" },
                      ]).map(({ mode, icon, label, hint }) => (
                        <button
                          key={mode}
                          type="button"
                          role="menuitemradio"
                          aria-checked={permissionMode === mode}
                          className={`vc-perm-option ${permissionMode === mode ? "active" : ""}`}
                          onClick={() => {
                            persistPermissionMode(mode);
                            setPermMenuOpen(false);
                          }}
                        >
                          <span className="vc-perm-option-icon">{icon}</span>
                          <span className="vc-perm-option-text">
                            <span className="vc-perm-option-label">{label}</span>
                            <span className="vc-perm-option-hint">{hint}</span>
                          </span>
                          {permissionMode === mode && <Check size={14} className="vc-perm-check" />}
                        </button>
                      ))}
                    </div>
                  </>
                )}
              </div>
              <button
                className="vc-mic-button"
                type="button"
                title="清空本机聊天记录"
                aria-label="清空本机聊天记录"
                disabled={isClearing || (messages.length === 0 && !partialText && !busy)}
                onClick={() => store.getState().setConfirmClear(true)}
              >
                <Trash2 size={18} />
              </button>
              <button
                className={`vc-mic-button ${isListening ? "active" : ""}`}
                type="button"
                title={isListening ? "停止录音" : "开始录音"}
                aria-label={isListening ? "停止录音" : "开始录音"}
                disabled={isClearing}
                onClick={() => void toggleListening()}
              >
                {isListening ? <MicOff size={19} /> : <Mic size={19} />}
              </button>
              <button
                className="vc-send-button"
                type="button"
                title={sendState.reason}
                aria-label={`发送消息：${sendState.reason}`}
                disabled={sendState.disabled}
                onClick={submitMessage}
              >
                <Send size={18} />
              </button>
            </div>
          </div>
        </div>
      </footer>

      {/* ACP 权限拦截：Agent 请求敏感操作授权时的确认弹窗。
          决策后立即收起，由 acp_permission_respond 回传给 Agent（后端有超时降级）。 */}
      {pendingPermission && currentRun && (() => {
        // 将选项按类别分组，提升视觉层次
        const denyOpts = pendingPermission.options.filter(
          (o) => o.kind === "reject_once" || o.kind === "reject_always"
        );
        const allowOnceOpts = pendingPermission.options.filter(
          (o) => o.kind === "allow_once"
        );
        const allowAlwaysOpts = pendingPermission.options.filter(
          (o) => o.kind === "allow_always"
        );
        const otherOpts = pendingPermission.options.filter(
          (o) => !["reject_once", "reject_always", "allow_once", "allow_always"].includes(o.kind)
        );
        return (
          <div className="vc-permission-overlay" role="alertdialog" aria-modal="true">
            <div className="vc-permission-card">
              <div className="vc-permission-header">
                <Shield size={20} className="vc-permission-icon" />
                <div className="vc-permission-title">授权请求</div>
              </div>
              <div className="vc-permission-desc">
                Agent 需要执行
                <code className="vc-permission-tool">
                  {pendingPermission.title || "未知工具"}
                </code>
                ，请选择如何处理。
              </div>
              <div className="vc-permission-body">
                {/* 放行选项 — 按粒度从细到粗 */}
                {allowOnceOpts.length > 0 && (
                  <div className="vc-permission-group">
                    <div className="vc-permission-group-label">本次放行</div>
                    {allowOnceOpts.map((opt) => (
                      <button
                        key={opt.option_id}
                        type="button"
                        className="vc-permission-btn vc-permission-btn--once"
                        onClick={() =>
                          void acpRespondPermission(pendingPermission.request_id, opt.option_id)
                        }
                      >
                        <Check size={15} />
                        <span>{opt.label}</span>
                      </button>
                    ))}
                  </div>
                )}
                {allowAlwaysOpts.length > 0 && (
                  <div className="vc-permission-group">
                    <div className="vc-permission-group-label">始终允许</div>
                    {allowAlwaysOpts.map((opt) => (
                      <button
                        key={opt.option_id}
                        type="button"
                        className="vc-permission-btn vc-permission-btn--always"
                        onClick={() =>
                          void acpRespondPermission(pendingPermission.request_id, opt.option_id)
                        }
                      >
                        <Shield size={15} />
                        <span>{opt.label}</span>
                      </button>
                    ))}
                  </div>
                )}
                {/* 其他未分类选项（兜底） */}
                {otherOpts.length > 0 && (
                  <div className="vc-permission-group">
                    {otherOpts.map((opt) => (
                      <button
                        key={opt.option_id}
                        type="button"
                        className="vc-permission-btn vc-permission-btn--other"
                        onClick={() =>
                          void acpRespondPermission(pendingPermission.request_id, opt.option_id)
                        }
                      >
                        <span>{opt.label}</span>
                      </button>
                    ))}
                  </div>
                )}
                {/* 拒绝选项 */}
                <div className="vc-permission-divider" />
                <div className="vc-permission-group vc-permission-group--deny">
                  {denyOpts.length > 0 ? (
                    denyOpts.map((opt) => (
                      <button
                        key={opt.option_id}
                        type="button"
                        className="vc-permission-btn vc-permission-btn--deny"
                        onClick={() =>
                          void acpRespondPermission(pendingPermission.request_id, opt.option_id)
                        }
                      >
                        <span>{opt.label}</span>
                      </button>
                    ))
                  ) : (
                    <button
                      type="button"
                      className="vc-permission-btn vc-permission-btn--deny"
                      onClick={() =>
                        void acpRespondPermission(pendingPermission.request_id, null)
                      }
                    >
                      拒绝
                    </button>
                  )}
                </div>
              </div>
            </div>
          </div>
        );
      })()}
    </WindowFrame>
  );
}
