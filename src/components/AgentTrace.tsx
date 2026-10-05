/**
 * Agent Trace（Turn / Step 分段视图）
 *
 * 替代原先「工具调用 + 思考过程」两个平行折叠块：一轮 ACP 执行收拢成一个
 * Turn，内部按 Step 顺序展示「思考」与每次工具调用。默认只展开最新一轮，
 * 历史轮次折叠为一行概要，便于回看长会话时定位。
 */

import { useState } from "react";
import { ChevronDown, ListTree } from "lucide-react";
import {
  THOUGHT_COLLAPSE_THRESHOLD,
  traceStepLabel,
  traceTurnSummary,
  type TraceStep,
  type TraceTurn,
} from "../core/trace";
import { toToolCard } from "../core/toolCard";
import { ToolCard } from "./ToolCard";
import "./AgentTrace.css";

function ThoughtStep({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  if (text.length <= THOUGHT_COLLAPSE_THRESHOLD) {
    return <pre className="agent-trace-thought">{text}</pre>;
  }
  return (
    <details
      className="agent-trace-thought-fold"
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>
        思考过程（{text.length} 字符，点击展开）
      </summary>
      <pre className="agent-trace-thought">{text}</pre>
    </details>
  );
}

function TraceStepItem({ step }: { step: TraceStep }) {
  return (
    <li className={`agent-trace-step agent-trace-step--${step.kind}`}>
      <span className="agent-trace-step-index">{step.index}</span>
      <div className="agent-trace-step-body">
        <div className="agent-trace-step-label">{traceStepLabel(step)}</div>
        {step.kind === "thought" ? (
          <ThoughtStep text={step.text} />
        ) : (
          <ToolCard card={toToolCard(step.record)} />
        )}
      </div>
    </li>
  );
}

export function AgentTrace({ turn, defaultOpen = false }: {
  turn: TraceTurn;
  /** 最新一轮默认展开；历史轮次（和没有步骤的轮次）保持折叠。 */
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen && turn.steps.length > 0);

  if (turn.steps.length === 0) return null;

  return (
    <details
      className={`agent-trace${turn.completed ? "" : " agent-trace--running"}`}
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary className="agent-trace-summary">
        <ChevronDown size={12} className="agent-trace-caret" />
        <ListTree size={12} />
        <span className="agent-trace-title">{traceTurnSummary(turn)}</span>
        {turn.agent && <span className="agent-trace-agent">{turn.agent}</span>}
        {!turn.completed && <span className="agent-trace-live">执行中</span>}
      </summary>
      <ol className="agent-trace-steps">
        {turn.steps.map((step) => (
          <TraceStepItem key={`${step.kind}-${step.index}`} step={step} />
        ))}
      </ol>
    </details>
  );
}
