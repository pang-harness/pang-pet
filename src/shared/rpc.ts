/**
 * 前后端 RPC 契约（唯一事实来源）
 *
 * 目标：把散落在各组件里的 `invoke<...>("cmd", { ... })` 收敛到一处，
 * 让「Rust 命令签名」与「前端调用」在编译期对齐。约定：
 *
 *   1. 请求/响应类命令写在 `RpcRequests`：键是命令名，`params` 是 JS 侧入参
 *      （Tauri 会把 camelCase 转成 Rust 的 snake_case），`result` 是返回值。
 *   2. 单向推送事件写在 `RpcMessages`：键是事件名，值是 payload 类型。
 *   3. 前端一律通过 `call()` / `on()` 访问，不再直接使用 `invoke` / `listen`；
 *      新增命令必须先在这里登记类型（字段命名与 Rust serde 输出保持一致）。
 *
 * 对照实现：`src-tauri/src/lib.rs` 的 `generate_handler!` 清单，以及
 * `acp_client.rs` / `lan_transfer.rs` / `pang_pet_home.rs` / `wakeword_settings.rs`
 * 中的 `#[tauri::command]`。
 */

import { invoke } from "@tauri-apps/api/core";
import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";

// ============================================================================
// 领域类型：与 Rust serde 输出逐字段对应
// ============================================================================

/** 音频状态机状态（Rust `AudioState`，serde 为 kebab-case）。 */
export type AudioStateName =
  | "sleeping"
  | "wake-detected"
  | "listening"
  | "processing"
  | "speaking"
  | "cooldown"
  | "muted";

/** 平台信息（Rust `PlatformInfo`）。 */
export interface PlatformInfo {
  os: string;
  display_backend: string;
}

/** 皮肤列表条目（Rust `SkinInfo`）。 */
export interface SkinInfo {
  id: string;
  name: string;
  version: string;
  skin_type: string;
  author: string;
  description: string;
  path: string;
  /** builtin / downloaded / custom */
  source: string;
}

/** 动画配置（皮肤 JSON 内联，三种皮肤类型共用）。 */
export interface CssAnimationConfig {
  class: string;
}

export interface SpriteAnimationConfig {
  frames: number[];
  fps: number;
  repeat?: "loop" | "once" | "reverse";
}

export interface ImageAnimationConfig {
  image: string;
  class?: string;
}

export type AnimationConfig =
  | CssAnimationConfig
  | SpriteAnimationConfig
  | ImageAnimationConfig;

/** 皮肤 JSON（Rust `PetSkinJson`；sprite 尺寸字段缺失时由后端自动探测）。 */
export interface PetSkinJson {
  id: string;
  name: string;
  version: string;
  type: "css" | "sprite" | "image-set";
  spriteVersionNumber?: number;
  author?: string;
  description?: string;
  frame_w?: number;
  frame_h?: number;
  frames_per_row?: number;
  spritesheet?: string;
  animations: Record<string, AnimationConfig>;
}

export type ModelGroup = "startup" | "core" | "tts" | "optional";

/** 单个模型的状态（Rust `ModelStatus`，camelCase）。 */
export interface ModelStatus {
  name: string;
  group: ModelGroup;
  modelId: string;
  activeVersion: string;
  ready: boolean;
  sizeBytes: number;
}

/** 模型版本信息（Rust `ModelRevisionInfo`，camelCase）。 */
export interface ModelRevisionInfo {
  revision: string;
  upstreamVersion: string;
  downloadedAt: string;
  status: string;
  verified: boolean;
  pinned: boolean;
}

/** 模型下载进度事件（Rust `ModelDownloadProgress`，camelCase）。 */
export interface ModelDownloadProgress {
  modelName: string;
  index: number;
  total: number;
  status: "downloading" | "extracting" | "verifying" | "retrying" | "done" | "error";
  progress: number;
  error: string | null;
}

/** 桌宠本地目录（Rust `PangPetDirs`，snake_case）。 */
export interface PangPetDirs {
  root: string;
  auth_file: string;
  config_file: string;
  state_file: string;
  sherpa_models: string;
  logs_dir: string;
  pets_builtin: string;
  pets_downloaded: string;
  pets_custom: string;
  default_pet_dir: string;
}

/** 聊天配置（Rust `ChatConfig`，snake_case）。 */
export interface ChatConfig {
  auto_open: boolean;
  /** 聊天页是否显示 ACP 工具调用轨迹。 */
  show_tool_trace: boolean;
}

/** 实验功能开关（Rust `BetaFeatures`，snake_case，与字段一致）。 */
export interface BetaFeatures {
  /** 折跃门：通过屏幕（二维码/色块/音频）传文件。 */
  barrier_break: boolean;
  /** 传送门：局域网文件互传（需先连接 Pang Server）。 */
  lan_transfer: boolean;
}

/** 唤醒词配置（Rust `WakewordConfig`）。 */
export interface WakewordConfig {
  phrase: string;
  /** 唤醒敏感度，值越小越敏感。 */
  score: number;
  /** 唤醒置信度阈值，小于此值忽略。 */
  threshold: number;
  user_id: string;
}

/** 唤醒词保存结果（Rust `SaveResult`）。 */
export interface WakewordSaveResult {
  config: WakewordConfig;
  active: boolean;
}

/** 局域网设备（Rust `LanDevice`）。 */
export interface LanDevice {
  alias: string;
  fingerprint: string;
  ip: string;
  port: number;
  protocol: string;
  device_type: string;
}

/** 接收服务状态（Rust `LanReceiverStatus`，serde 为 camelCase）。 */
export interface LanReceiverStatus {
  running: boolean;
  port: number;
  saveDir: string;
  /** PairDrop 信令服务器地址（ws:// 或 wss://） */
  signalingAddr: string;
  /** 自动接受文件开关 */
  autoAccept: boolean;
}

/** 传输进度事件（Rust `LanTransferEvent`）。 */
export interface LanTransferEvent {
  event_type: string;
  file_name: string;
  message?: string;
}

/** 入站传输请求（Rust `LanIncomingRequest`，camelCase）。 */
export interface LanIncomingRequest {
  requestId: number;
  /** 发送方 peerId（即设备列表里的 fingerprint） */
  peerId: string;
  peerName: string;
  totalSize: number;
  files: { name: string; mime: string; size: number }[];
}

/** 桌宠动作语义（Rust `PetReactionPayload`）。 */
export interface PetReactionPayload {
  reaction: string;
  message?: string;
}

/** 桌宠运动状态（Rust `pet_motion_engine::MotionEvent`）。 */
export interface PetMotionState {
  moving: boolean;
  direction: "idle" | "left" | "right";
}

// ── ACP（本机 Agent 委派）事件类型 ──────────────────────────────────

export interface AcpTokenEvent {
  run_id: number;
  text: string;
}

export interface AcpToolCallEvent {
  run_id: number;
  id: string;
  title: string;
  kind: string;
  status: string;
  /** 工具入参（rawInput 的 JSON 文本，后端已按上限截断）。 */
  raw_input?: string;
}

export interface AcpToolCallUpdateEvent {
  run_id: number;
  id: string;
  title: string;
  status: string;
  /** 工具输出/结果文本（后端已按上限截断）。 */
  content?: string;
  /** 工具入参（rawInput 的 JSON 文本）。 */
  raw_input?: string;
}

export interface AcpPlanEntry {
  content: string;
  status: string;
}

export interface AcpPlanEvent {
  run_id: number;
  entries: AcpPlanEntry[];
}

export interface AcpToolCallRecord {
  id: string;
  title: string;
  kind: string;
  status: string;
  /** 工具输出/结果文本；用于 ToolCard 的 terminal/diff 展示。 */
  content?: string;
  /** 工具入参（rawInput 的 JSON 文本）。 */
  raw_input?: string;
}

export interface AcpFinalEvent {
  run_id: number;
  text: string;
  thought: string;
  stop_reason: string;
  agent: string;
  cwd: string;
  tool_calls: AcpToolCallRecord[];
}

export interface AcpErrorEvent {
  run_id: number;
  message: string;
}

export interface AcpCancelledEvent {
  run_id: number;
}

export interface AcpPermissionOption {
  option_id: string;
  kind: string;
  /** 展示文本（后端已用 kind 兜底，保证非空）。 */
  label: string;
}

export interface AcpPermissionRequestEvent {
  run_id: number;
  /** ACP 请求 id，用于回传用户决策。 */
  request_id: string | number;
  /** 触发权限请求的工具名。 */
  title: string;
  options: AcpPermissionOption[];
}

// ============================================================================
// 请求/响应契约
// ============================================================================

/** 无入参命令的占位类型。 */
export type NoParams = void;

/**
 * 最近一次 TTS 合成/播放的结构化结果（Rust `tts::TtsPlayResult`）。
 * `state` 取值见下；`errorCode` 仅失败时非空。
 */
export type TtsPlayState =
  | "idle"
  | "playing"
  | "finished"
  | "failed";

export interface TtsPlayResult {
  engine: string;
  /** 音频输出采样率（Hz），未播放过为 0。 */
  sampleRate: number;
  /** 本次播放时长（秒）。 */
  durationSecs: number;
  state: TtsPlayState;
  errorCode: string | null;
}

export interface RpcRequests {
  // ── 语音识别与音频状态 ────────────────────────────────────────
  start_stt: { params: NoParams; result: void };
  /** discard=true 时丢弃当前录音，不做离线精修。 */
  stop_stt: { params: { discard?: boolean } | undefined; result: void };
  get_audio_state: { params: NoParams; result: AudioStateName };
  set_muted: { params: { muted: boolean }; result: void };

  // ── TTS ──────────────────────────────────────────────────────
  play_tts: { params: { text: string }; result: void };
  cancel_tts: { params: NoParams; result: void };
  get_tts_engine: { params: NoParams; result: string };
  get_tts_last_result: { params: NoParams; result: TtsPlayResult };
  set_tts_engine: { params: { engine: string }; result: string };
  tts_begin_stream: { params: NoParams; result: void };
  play_tts_chunk: { params: { text: string }; result: void };
  tts_end_stream: { params: NoParams; result: void };
  set_speaker_muted: { params: { muted: boolean }; result: void };
  is_speaker_muted: { params: NoParams; result: boolean };
  get_tts_enabled: { params: NoParams; result: boolean };
  set_tts_enabled: { params: { enabled: boolean }; result: void };

  // ── 开机自启动 ───────────────────────────────────────────
  get_autostart: { params: NoParams; result: boolean };
  set_autostart: { params: { enabled: boolean }; result: void };

  // ── 桌宠窗口与漫游 ───────────────────────────────────────────
  set_ignore_cursor_events: { params: { ignore: boolean }; result: void };
  toggle_pet_motion: { params: NoParams; result: boolean };
  get_pet_motion_enabled: { params: NoParams; result: boolean };
  set_pet_motion_paused: { params: { paused: boolean }; result: void };
  set_pet_motion_busy: { params: { busy: boolean }; result: void };
  get_platform_info: { params: NoParams; result: PlatformInfo };
  /** 当前桌面环境是否支持系统托盘（GNOME 未装扩展时为 false）。 */
  tray_supported: { params: NoParams; result: boolean };
  /** 主窗口就绪后显示（初始隐藏防 Linux 黑闪），并同步托盘菜单显隐文案。 */
  show_main_window: { params: NoParams; result: void };

  // ── 功能窗口 ─────────────────────────────────────────────────
  open_function_window: { params: { label: string }; result: void };
  restart_app: { params: NoParams; result: void };
  /** 退出应用；无托盘环境下由桌宠右键菜单兜底调用。 */
  quit_app: { params: NoParams; result: void };

  // ── 皮肤 ────────────────────────────────────────────────────
  list_skins: { params: NoParams; result: SkinInfo[] };
  /** skinId 省略时返回当前皮肤。 */
  load_skin: { params: { skinId?: string | null } | undefined; result: PetSkinJson };
  set_active_skin: { params: { skinId: string }; result: PetSkinJson };
  read_skin_spritesheet: {
    params: { skinId: string; filename?: string | null };
    result: string;
  };

  // ── 模型 ────────────────────────────────────────────────────
  check_models_ready: { params: NoParams; result: boolean };
  list_models: { params: NoParams; result: ModelStatus[] };
  download_models: { params: { group?: ModelGroup | null } | undefined; result: void };
  download_tts_models: { params: { engine: string }; result: void };
  switch_model_version: { params: { modelId: string; revision: string }; result: void };
  get_model_versions: {
    params: { modelId: string };
    result: ModelRevisionInfo[];
  };

  // ── 唤醒词 ──────────────────────────────────────────────────
  get_wakeword_config: { params: NoParams; result: WakewordConfig };
  set_wakeword_config: {
    params: { phrase: string; score?: number; threshold?: number };
    result: WakewordSaveResult;
  };

  // ── 局域网传输 ──────────────────────────────────────────────
  lan_discover: { params: NoParams; result: LanDevice[] };
  lan_start_receiver: { params: NoParams; result: LanReceiverStatus };
  lan_stop_receiver: { params: NoParams; result: void };
  lan_get_status: { params: NoParams; result: LanReceiverStatus };
  lan_send_file: { params: { targetFingerprint: string; filePaths: string[] }; result: void };
  lan_send_text: { params: { targetFingerprint: string; text: string }; result: void };
  lan_set_save_dir: { params: { path: string }; result: string };
  lan_set_signaling_server: { params: { addr: string }; result: void };
  lan_set_auto_accept: { params: { flag: boolean }; result: void };
  /** 回应用户对入站传输请求的决定（配合 `lan-transfer-request` 事件）。 */
  lan_respond_request: { params: { requestId: number; accepted: boolean }; result: void };

  // ── 桌宠本地配置 ────────────────────────────────────────────
  get_pang_pet_home: { params: NoParams; result: PangPetDirs };
  get_pet_name: { params: NoParams; result: string };
  set_pet_name: { params: { name: string }; result: string };
  get_chat_config: { params: NoParams; result: ChatConfig };
  set_chat_config: {
    params: { autoOpen?: boolean; showToolTrace?: boolean };
    result: ChatConfig;
  };
  get_beta_features: { params: NoParams; result: BetaFeatures };
  set_beta_feature: {
    params: { feature: "barrier_break" | "lan_transfer"; enabled: boolean };
    result: BetaFeatures;
  };
  get_personalization: { params: NoParams; result: string };
  set_personalization: { params: { text: string }; result: string };
  is_pet_onboarded: { params: NoParams; result: boolean };
  finish_pet_onboarding: { params: NoParams; result: void };

  // ── 版本更新亮点已读状态 ──────────────────────────────────────
  get_seen_feature_reminders: { params: NoParams; result: string[] };
  mark_feature_reminder_seen: { params: { id: string }; result: void };

  // ── 桌宠配置云端同步 ────────────────────────────────────────
  get_pet_config: { params: NoParams; result: PetConfig };
  apply_pet_config: {
    params: {
      petName?: PetConfigField<string> | null;
      /** 唤醒词只传 phrase/score/threshold；user_id 由 Rust 从当前设置补全。 */
      wakeword?: PetConfigField<Partial<PetWakewordConfig>> | null;
      activeSkin?: PetConfigField<string> | null;
      personalization?: PetConfigField<string> | null;
    };
    result: PetApplyResult;
  };

  // ── ACP 本机 Agent ──────────────────────────────────────────
  acp_check_agent: { params: NoParams; result: boolean };
  acp_run: { params: { task: string; cwd?: string | null }; result: number };
  acp_cancel: { params: { runId: number }; result: void };
  /** 回传用户对某个 ACP 权限请求的决策；optionId 为空表示拒绝/取消。 */
  acp_permission_respond: {
    params: { requestId: string | number; optionId?: string | null };
    result: void;
  };
}

/**
 * 桌宠配置字段：value + 毫秒时间戳（谁新谁赢）。
 * 与 Rust `PetConfigField<T>` / Server `pet_config` 的字段形状一致。
 */
export interface PetConfigField<T = unknown> {
  value: T;
  updated_at: number;
}

/** 本机唤醒词配置（Rust `WakewordConfig`）。 */
export interface PetWakewordConfig {
  phrase: string;
  score: number;
  threshold: number;
  user_id: string;
  updated_at: number;
}

/** 本地桌宠配置四字段视图（Rust `PetConfig`）。 */
export interface PetConfig {
  schema_version: number;
  updated_at: number;
  fields: {
    pet_name: PetConfigField<string>;
    wakeword: PetConfigField<PetWakewordConfig>;
    active_skin: PetConfigField<string>;
    personalization: PetConfigField<string>;
  };
}

/** 云端合并结果里被跳过的字段（如皮肤未安装、唤醒词校验失败）。 */
export interface PetApplySkipped {
  field: string;
  reason: string;
}

/** apply_pet_config 结果：已应用 / 被跳过 / 应用后的本地配置。 */
export interface PetApplyResult {
  applied: string[];
  skipped: PetApplySkipped[];
  config: PetConfig;
}

export type RpcCommand = keyof RpcRequests;
export type RpcParams<K extends RpcCommand> = RpcRequests[K]["params"];
export type RpcResult<K extends RpcCommand> = RpcRequests[K]["result"];

/**
 * 类型安全的命令调用。
 *
 * 无入参命令可省略第二个参数；有入参命令缺少参数会直接编译报错：
 * ```ts
 * const state = await call("get_audio_state");
 * await call("set_muted", { muted: true });
 * ```
 */
export function call<K extends RpcCommand>(
  command: K,
  ...rest: undefined extends RpcParams<K>
    ? [params?: RpcParams<K>]
    : [params: RpcParams<K>]
): Promise<RpcResult<K>> {
  const [params] = rest;
  return invoke<RpcResult<K>>(command, params as Record<string, unknown> | undefined);
}

// ============================================================================
// 推送事件契约（前端 on() 订阅）
// ============================================================================

/**
 * 事件来源分两类：
 * - **后端 → 前端**：Rust 侧 `emit`，payload 由 serde 决定（见各字段注释）；
 * - **窗口 ↔ 窗口**：二维码窗口与折跃门页之间经 Tauri 事件总线互发，
 *   发送端统一用 `send()`（见文件末尾），payload 由本契约约定。
 */
export interface RpcMessages {
  // ── 后端 → 前端 ─────────────────────────────────────────────
  "audio-state-changed": AudioStateName;
  "stt-partial": string;
  "stt-result": string;
  "stt-final": string;
  /**
   * 以下两个事件目前没有 Rust 侧发送点，保留类型以备后续接回
   * （历史实现由语音链路发出，前端监听仍在）。
   */
  "stt-stopped": string;
  "stt-error": string;
  "wakeword-detected": string;
  "models-ready": boolean;
  "model-download-progress": ModelDownloadProgress;
  "pet-reaction": PetReactionPayload;
  "pet-motion-state": PetMotionState;
  "pet-name-changed": string;
  /** 云端同步/其他窗口应用了皮肤偏好后广播；payload 为新皮肤 ID，前端应重新加载皮肤。 */
  "pet-skin-changed": string;
  "lan-transfer-event": LanTransferEvent;
  /**
   * 入站传输请求待确认（自动接受关闭时由后端发出）。
   * 用户决定后前端调用 `lan_respond_request`；请求被处理或超时时为 `null`，前端应收起确认 UI。
   */
  "lan-transfer-request": LanIncomingRequest | null;
  "function-window-shown": void;
  /** 聊天配置变化（设置页保存后广播，聊天页据此更新工具调用轨迹开关）。 */
  "chat-config-changed": ChatConfig;
  /** 实验功能未开启时从托盘打开被拒绝；title 为功能窗口标题。 */
  "beta-feature-blocked": { title: string };

  // ── 窗口 ↔ 窗口（二维码传送） ───────────────────────────────
  "qr-display-ready": void;
  "qr-display-closed": void;
  "qr-stop": void;
  "qr-meta": string;
  "qr-frame": { frames: number[][]; ecc: "L" | "M" | "Q" | "H"; carrier: "qr" | "color" };

  // ── ACP 流式事件 ────────────────────────────────────────────
  "acp:started": { run_id: number };
  "acp:token": AcpTokenEvent;
  "acp:thought": AcpTokenEvent;
  "acp:tool-call": AcpToolCallEvent;
  "acp:tool-call-update": AcpToolCallUpdateEvent;
  "acp:plan": AcpPlanEvent;
  "acp:final": AcpFinalEvent;
  "acp:error": AcpErrorEvent;
  "acp:cancelled": AcpCancelledEvent;
  /** Agent 请求用户授权：前端应弹出确认并调用 acp_permission_respond 回传。 */
  "acp:permission": AcpPermissionRequestEvent;
  /** 上下文用量；当前前端未消费，登记以免契约漏项。 */
  "acp:usage": { run_id: number; used: number; size: number };
}

export type RpcEvent = keyof RpcMessages;
export type RpcEventPayload<E extends RpcEvent> = RpcMessages[E];

/** 类型安全的事件订阅；返回值是取消订阅函数。 */
export function on<E extends RpcEvent>(
  event: E,
  handler: (payload: RpcEventPayload<E>) => void,
): Promise<UnlistenFn> {
  return listen<RpcEventPayload<E>>(event, (message) => {
    handler(message.payload);
  });
}

// ============================================================================
// 窗口间事件发送（前端 emit）
// ============================================================================

/**
 * 前端作为发送方的事件。
 *
 * 只登记真正的「窗口 ↔ 窗口」消息：Rust 侧同名监听/发送不属于前端职责，
 * 因此不放进本表。
 */
export interface RpcClientMessages {
  "qr-display-ready": void;
  "qr-display-closed": void;
  "qr-stop": void;
  "qr-meta": string;
  "qr-frame": { frames: number[][]; ecc: "L" | "M" | "Q" | "H"; carrier: "qr" | "color" };
}

export type RpcClientEvent = keyof RpcClientMessages;

/** 类型安全的事件发送；无 payload 的事件可只传事件名。 */
export function send<E extends RpcClientEvent>(
  event: E,
  ...rest: undefined extends RpcClientMessages[E] ? [payload?: RpcClientMessages[E]] : [payload: RpcClientMessages[E]]
): Promise<void> {
  const [payload] = rest;
  return emit(event, payload);
}
