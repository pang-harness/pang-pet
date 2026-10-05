/**
 * Reaction 语义管线
 *
 * 理念（借鉴 OpenPets）：
 *   触发源只说「正在发生什么」（Reaction），由映射表决定「怎么渲染」（CSS class + 气泡）。
 *   用户/Server 可覆盖映射表，无需改动触发逻辑。
 */

// ---- 类型定义 ----

/** 语义 Reaction：描述宠物的当前状态，与 CSS 动画解耦 */
export type Reaction =
  | "idle"       // 空闲
  | "walking"    // 自主漫游
  | "waving"     // 挥手 / 打招呼
  | "listening"  // 正在听用户说话（STT 录音中）
  | "thinking"   // LLM 推理中
  | "speaking"   // TTS 播报中
  | "happy"      // 开心
  | "sleepy"     // 困倦
  | "error";     // 出错

/** 每个 Reaction 对应的渲染配置 */
export interface ReactionConfig {
  /** CSS class 后缀，对应 .pet.{cssClass} 选择器 */
  cssClass: string;
  /** 气泡文字，undefined 表示不显示气泡 */
  bubble?: string;
  /**
   * 持续时间 (ms)，过后自动回 idle。
   * undefined 表示需要手动调用 `resetReaction()` 恢复。
   */
  duration?: number;
}

// ---- 默认映射表 ----

/**
 * 可通过 Server `/api/v1/client/config` 下发 `reactionMap` 字段覆盖。
 * 前端启动时合并：`DEFAULT_REACTION_MAP` 作为兜底，Server 配置覆盖同 key。
 */
export const DEFAULT_REACTION_MAP: Record<Reaction, ReactionConfig> = {
  idle:      { cssClass: "idle" },
  walking:   { cssClass: "idle" },
  waving:    { cssClass: "wave",   bubble: "嗨!",         duration: 1500 },
  listening: { cssClass: "idle",   bubble: "在听..." },
  thinking:  { cssClass: "idle",   bubble: "思考中..." },
  speaking:  { cssClass: "happy" },
  happy:     { cssClass: "happy",  bubble: "你好呀~",      duration: 2000 },
  sleepy:    { cssClass: "sleepy", bubble: "zzZ", duration: 4000 },
  error:     { cssClass: "idle",   bubble: "出错了...",    duration: 3000 },
};

// ---- 类型守卫 ----

const REACTION_SET = new Set<string>(Object.keys(DEFAULT_REACTION_MAP));

export function isReaction(value: string): value is Reaction {
  return REACTION_SET.has(value);
}

// ---- PetReaction 事件负载 ----

/** Rust `pet-reaction` 事件携带的负载 */
export interface PetReactionPayload {
  reaction: string;
  message?: string;
}
