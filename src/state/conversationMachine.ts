/**
 * conversationMachine.ts — 语音会话状态机（TAP-02）
 *
 * 语音链路是强异步、可打断的：唤醒 → 识别 → 大模型流式回复 → 播报，
 * 任何一步都可能被新唤醒词或用户操作打断。原先这些约束散落成一堆
 * `useRef` 布尔位（`sendingRef` / `suspendedRef` / `clearingRef` /
 * `ttsStreamRunIdRef` …），彼此之间的合法组合不可枚举，非法组合
 * （如「TTS 未结束又发一轮」「已清空时旧请求回写」）只能靠散落的
 * `if` 逐处堵。
 *
 * 本模块把「当前处于哪一步、什么事件能推进到哪一步」显式化：
 *   - 转移表是纯数据，可枚举、可单测，不依赖渲染；
 *   - 非法转移**返回原状态**（而不是抛错），调用方无需 try/catch；
 *   - 每个转移附带副作用提示（`effects`），由 store 统一解释执行
 *     （如发 `cancel_tts`），组件里不再散落副作用。
 *
 * 状态语义（与 UI 表现一一对应）：
 *   - `idle`        空闲，等唤醒词或键盘输入
 *   - `preparing`   语音识别中（已唤醒，STT 正在出字，尚未拿到有效文本）
 *   - `running`     助手正在回复（LLM 流式 + TTS 播报）
 */

/** 会话状态机的三个状态。 */
export type ConversationPhase = "idle" | "preparing" | "running";

/**
 * 驱动状态机的事件。
 *
 * - `wake`         唤醒词命中 / 用户点下录音
 * - `speech`       STT 出字（不改 phase，只更新 partial 文本）
 * - `speech_empty` STT 只识别到噪声（纯标点/空串），退回 idle
 * - `send`         发起一轮回复（文本输入或有效识别结果）
 * - `stream_end`   本轮回复正常结束
 * - `failed`       本轮出错
 * - `cancel`       用户打断 / 关窗 / 清空
 * - `suspend`      窗口隐藏或清空中：封住事件入口，防止回写
 * - `resume`       窗口重新获得焦点，恢复事件入口
 */
export type ConversationEvent =
  | { type: "wake" }
  | { type: "speech"; text: string }
  | { type: "speech_empty" }
  | { type: "send" }
  | { type: "stream_end" }
  | { type: "failed" }
  | { type: "cancel" }
  | { type: "suspend" }
  | { type: "resume" };

/** 事件类型全集（不含 payload）。 */
export type ConversationEventType = ConversationEvent["type"];

/** 状态机的完整状态。 */
export interface ConversationState {
  phase: ConversationPhase;
  /**
   * 会话纪元：每次 cancel / suspend 自增。
   * 异步回调用它判断「我还是当前这一轮吗」——这替换了原先散落在
   * 组件里的 `conversationEpochRef`，成为显式状态的一部分。
   */
  epoch: number;
  /** 是否挂起：挂起时所有产出类事件被拒绝（除 resume）。 */
  suspended: boolean;
  /** STT 中间识别文本。 */
  partialText: string;
  /** 本轮是否正在流式产出（UI 区分「思考中」与「已完成」）。 */
  streaming: boolean;
}

/** 转移的副作用提示；由 store 解释执行，状态机本身不碰 I/O。 */
export type ConversationEffect =
  /** 取消后端 TTS 队列并丢弃未播句子。 */
  | "cancel_tts"
  /** 停止 STT（丢弃未识别音频）。 */
  | "stop_stt"
  /** 重置流式 TTS 会话句柄。 */
  | "reset_tts_stream";

export interface Transition {
  next: ConversationState;
  effects: ConversationEffect[];
}

/** 初始状态。 */
export function initialConversationState(): ConversationState {
  return {
    phase: "idle",
    epoch: 0,
    suspended: false,
    partialText: "",
    streaming: false,
  };
}

type Handler = (state: ConversationState, event: ConversationEvent) => Transition;

/** 保持原状态（非法转移的默认结果）。 */
const stay: Handler = (state) => ({ next: state, effects: [] });

const SUSPEND_EFFECTS: ConversationEffect[] = ["stop_stt", "cancel_tts", "reset_tts_stream"];
const INTERRUPT_EFFECTS: ConversationEffect[] = ["cancel_tts", "reset_tts_stream"];

type TransitionKey = `${ConversationPhase}|${"active" | "suspended"}|${ConversationEventType}`;

/**
 * 转移表：`(phase, suspended, event) -> 新状态 + 副作用`。
 *
 * 抽成模块级常量而非 switch，是为了让「哪些组合合法」成为可枚举的数据：
 * 测试遍历全表，断言未登记的组合都退化为「保持原状态」。
 */
const TRANSITIONS: Record<TransitionKey, Handler> = {
  // ── idle ───────────────────────────────────────────────────────
  // 唤醒 / 点录音 → 进入识别
  "idle|active|wake": (state) => ({ next: { ...state, phase: "preparing" }, effects: [] }),
  // 直接发消息（键盘输入）→ 进入运行
  "idle|active|send": (state) => ({
    next: { ...state, phase: "running", streaming: true },
    effects: [],
  }),
  // 从 idle 收到中间识别结果：说明唤醒事件已漏过，补推进到 preparing
  "idle|active|speech": (state, event) => ({
    next: { ...state, phase: "preparing", partialText: textOf(event) },
    effects: [],
  }),
  "idle|active|speech_empty": stay,
  "idle|active|stream_end": stay,
  "idle|active|failed": stay,
  "idle|active|cancel": stay,
  "idle|active|resume": stay,
  "idle|active|suspend": stay,

  // ── preparing ──────────────────────────────────────────────────
  "preparing|active|speech": (state, event) => ({
    next: { ...state, partialText: textOf(event) },
    effects: [],
  }),
  // 只听到噪声 → 退回空闲（没开始过回复，纪元不变）
  "preparing|active|speech_empty": (state) => ({
    next: { ...state, phase: "idle", partialText: "" },
    effects: [],
  }),
  // 拿到有效文本发起回复
  "preparing|active|send": (state) => ({
    next: { ...state, phase: "running", streaming: true, partialText: "" },
    effects: [],
  }),
  // 再次唤醒：重入识别，并打断可能正在进行的播报
  "preparing|active|wake": (state) => ({
    next: { ...state, phase: "preparing", partialText: "" },
    effects: INTERRUPT_EFFECTS,
  }),
  "preparing|active|stream_end": stay,
  "preparing|active|failed": (state) => ({
    next: { ...state, partialText: "" },
    effects: [],
  }),
  // 识别中被取消：纪元自增，让在途的 STT 回调作废
  "preparing|active|cancel": (state) => ({
    next: { ...state, phase: "idle", epoch: state.epoch + 1, partialText: "", streaming: false },
    effects: SUSPEND_EFFECTS,
  }),
  "preparing|active|resume": stay,
  "preparing|active|suspend": stay,

  // ── running ────────────────────────────────────────────────────
  "running|active|stream_end": (state) => ({
    next: { ...state, phase: "idle", streaming: false, partialText: "" },
    effects: [],
  }),
  "running|active|failed": (state) => ({
    next: { ...state, phase: "idle", streaming: false, partialText: "" },
    effects: [],
  }),
  // 新一轮唤醒打断当前播报：语音场景最常见的路径
  "running|active|wake": (state) => ({
    next: { ...state, phase: "preparing", partialText: "", streaming: false },
    effects: INTERRUPT_EFFECTS,
  }),
  // 文本输入不打断语音轮次：running 中收到 send 视为重复提交，拒绝
  "running|active|send": stay,
  "running|active|speech": (state, event) => ({
    next: { ...state, partialText: textOf(event) },
    effects: [],
  }),
  "running|active|speech_empty": (state) => ({ next: { ...state, partialText: "" }, effects: [] }),
  // 打断运行中的回复：纪元自增，在途的 LLM 流回写被拒
  "running|active|cancel": (state) => ({
    next: { ...state, phase: "idle", epoch: state.epoch + 1, streaming: false, partialText: "" },
    effects: SUSPEND_EFFECTS,
  }),
  "running|active|resume": stay,
  "running|active|suspend": stay,

  // ── 挂起态：除 resume 外一律拒绝，旧请求不得回写 ────────────────
  // 逐个显式登记（而非运行时兜底）：让「新增事件忘了处理挂起态」变成编译错误。
  "idle|suspended|resume": (state) => ({ next: { ...state, suspended: false }, effects: [] }),
  "preparing|suspended|resume": (state) => ({ next: { ...state, suspended: false }, effects: [] }),
  "running|suspended|resume": (state) => ({ next: { ...state, suspended: false }, effects: [] }),
  "idle|suspended|suspend": stay,
  "preparing|suspended|suspend": stay,
  "running|suspended|suspend": stay,
  "idle|suspended|wake": stay,
  "preparing|suspended|wake": stay,
  "running|suspended|wake": stay,
  "idle|suspended|speech": stay,
  "preparing|suspended|speech": stay,
  "running|suspended|speech": stay,
  "idle|suspended|speech_empty": stay,
  "preparing|suspended|speech_empty": stay,
  "running|suspended|speech_empty": stay,
  "idle|suspended|send": stay,
  "preparing|suspended|send": stay,
  "running|suspended|send": stay,
  "idle|suspended|stream_end": stay,
  "preparing|suspended|stream_end": stay,
  "running|suspended|stream_end": stay,
  "idle|suspended|failed": stay,
  "preparing|suspended|failed": stay,
  "running|suspended|failed": stay,
  "idle|suspended|cancel": stay,
  "preparing|suspended|cancel": stay,
  "running|suspended|cancel": stay,
};

/** 取 speech 事件的文本；其余事件返回空串。 */
function textOf(event: ConversationEvent): string {
  return event.type === "speech" ? event.text : "";
}

/**
 * 挂起（关窗 / 清空）：纪元自增封住在途异步，并取消后端播报。
 * `phase` 保持不变——挂起是「门禁」而非「阶段」，resume 后仍能接着收尾。
 *
 * 幂等：已挂起时重复 suspend 不改变状态。关窗与清空都会调 suspend，
 * 不幂等会让纪元在同一次收尾里被抬两次，白白作废本应有效的回写。
 */
function applySuspend(state: ConversationState): Transition {
  if (state.suspended) return { next: state, effects: [] };
  return {
    next: {
      ...state,
      suspended: true,
      streaming: false,
      partialText: "",
      epoch: state.epoch + 1,
    },
    effects: SUSPEND_EFFECTS,
  };
}

/**
 * 施加一个事件。非法转移返回 `{ next: 原状态, effects: [] }`——
 * 调用方无需先判断是否合法，状态机本身就是唯一的守门人。
 */
export function reduceConversation(
  state: ConversationState,
  event: ConversationEvent,
): Transition {
  if (event.type === "suspend") return applySuspend(state);

  // 挂起态只放行 resume
  if (state.suspended && event.type !== "resume") {
    return { next: state, effects: [] };
  }

  const key: TransitionKey = `${state.phase}|${state.suspended ? "suspended" : "active"}|${event.type}`;
  const handler = TRANSITIONS[key];
  if (!handler) return { next: state, effects: [] };
  return handler(state, event);
}

/**
 * 当前状态下某事件是否合法（会改变状态或产生副作用）。
 * 供 UI 决定按钮可用性（如「回复中禁用重新生成」），避免 UI 复刻状态机规则。
 */
export function canAccept(state: ConversationState, event: ConversationEvent): boolean {
  const { next, effects } = reduceConversation(state, event);
  return next !== state || effects.length > 0;
}

/** 事件类型全集，供测试遍历（新增事件忘了登记转移会立刻被测出来）。 */
export const ALL_EVENT_TYPES: ConversationEventType[] = [
  "wake", "speech", "speech_empty", "send", "stream_end",
  "failed", "cancel", "suspend", "resume",
];

/** 状态全集，供测试遍历。 */
export const ALL_PHASES: ConversationPhase[] = ["idle", "preparing", "running"];

/**
 * 是否处于「本轮助手正在产出」的状态。
 * 挂起态下不算忙：关窗/清空中 UI 不应继续显示忙碌指示。
 */
export function isBusy(state: ConversationState): boolean {
  if (state.suspended) return false;
  return state.phase === "running" || state.phase === "preparing";
}
