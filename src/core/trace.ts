/**
 * Agent Trace 的 Turn / Step 模型
 *
 * 一轮 ACP 执行（Turn）= 一次用户请求触发的一段 Agent 过程；过程内部按
 * 事件顺序切成若干 Step：先「思考」，随后每次工具调用各占一步，最终回复
 * 由消息正文呈现，因此不重复进 Trace。
 *
 * 纯函数、无 React 依赖：`components/AgentTrace.tsx` 只负责渲染，
 * Turn/Step 的切分规则可以单独单测。
 */

import type { AcpToolCallRecord } from "../shared/rpc";

export type TraceStepKind = "thought" | "tool";

export interface TraceTextStep {
  kind: "thought";
  /** 该 Step 在 Turn 内的序号（从 1 开始）。 */
  index: number;
  text: string;
}

export interface TraceToolStep {
  kind: "tool";
  index: number;
  record: AcpToolCallRecord;
}

export type TraceStep = TraceTextStep | TraceToolStep;

export interface TraceTurn {
  /** 轮次编号，从 1 开始（跨整个会话递增）。 */
  index: number;
  agent: string;
  steps: TraceStep[];
  /** 该轮内的工具调用次数，便于在折叠标题里直接展示。 */
  toolCount: number;
  /** 该轮是否已结束（执行中的轮次默认展开）。 */
  completed: boolean;
}

/** 与 `Message.acpData` 同构的输入形状。 */
export interface TraceInput {
  thought: string;
  toolCalls: AcpToolCallRecord[];
  agent: string;
}

/** 思考内容超过该长度时，Step 内折叠展示，避免撑爆消息列表。 */
export const THOUGHT_COLLAPSE_THRESHOLD = 240;

/** 把一轮 ACP 数据切成 Turn/Step。 */
export function buildTraceTurn(
  data: TraceInput,
  index: number,
  completed = true,
): TraceTurn {
  const steps: TraceStep[] = [];
  const thought = (data.thought ?? "").trim();
  if (thought.length > 0) {
    steps.push({ kind: "thought", index: steps.length + 1, text: thought });
  }
  let toolCount = 0;
  for (const record of data.toolCalls ?? []) {
    toolCount += 1;
    steps.push({ kind: "tool", index: steps.length + 1, record });
  }
  return {
    index,
    agent: data.agent ?? "",
    steps,
    toolCount,
    completed,
  };
}

/** Step 的展示名：思考 / 工具名。 */
export function traceStepLabel(step: TraceStep): string {
  if (step.kind === "thought") return "思考";
  const title = (step.record.title ?? "").trim();
  return title || "工具调用";
}

/** 折叠标题里的概要，例如「第 2 轮 · 3 步 · 2 次工具调用」。 */
export function traceTurnSummary(turn: TraceTurn): string {
  const parts = [`第 ${turn.index} 轮`, `${turn.steps.length} 步`];
  if (turn.toolCount > 0) parts.push(`${turn.toolCount} 次工具调用`);
  return parts.join(" · ");
}

/**
 * 为会话里的消息编号 Turn。
 *
 * 只有携带 `acpData` 的助手消息算一轮 ACP 执行；编号基于全量消息（而不是
 * 当前可见的懒加载切片），因此上划加载旧消息不会让轮次数字跳变。
 */
export function turnIndexByMessageId(
  messages: { id: number; acpData?: unknown }[],
): Map<number, number> {
  const turns = new Map<number, number>();
  let index = 0;
  for (const message of messages) {
    if (message.acpData) {
      index += 1;
      turns.set(message.id, index);
    }
  }
  return turns;
}

/** 最后一条带 Trace 的消息 id；该轮默认展开，其余折叠。 */
export function latestTraceMessageId(
  messages: { id: number; acpData?: unknown }[],
): number | null {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i]!.acpData) return messages[i]!.id;
  }
  return null;
}
