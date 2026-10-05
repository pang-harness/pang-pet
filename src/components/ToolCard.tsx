/**
 * 工具调用卡片
 *
 * 按卡片形态渲染 Agent 的单次工具调用：终端类输出用等宽块，改动类输出做
 * 增删行着色，读取/搜索/通用类走普通文本；工具入参以 JSON 折叠展示。
 * 输出内容全部走 React 文本节点，不使用 `dangerouslySetInnerHTML`。
 */

import { useState } from "react";
import {
  ChevronDown,
  FileDiff,
  FileText,
  Search,
  SquareTerminal,
  Wrench,
} from "lucide-react";
import {
  diffStats,
  parseDiffLines,
  type ToolCardKind,
  type ToolCardModel,
} from "../core/toolCard";
import "./ToolCard.css";

const KIND_ICON: Record<ToolCardKind, typeof Wrench> = {
  terminal: SquareTerminal,
  diff: FileDiff,
  read: FileText,
  search: Search,
  generic: Wrench,
};

function DiffBody({ text }: { text: string }) {
  const lines = parseDiffLines(text);
  const { added, removed } = diffStats(lines);
  return (
    <div className="tool-card-diff">
      <div className="tool-card-diff-stats">
        <span className="tool-card-diff-add">+{added}</span>
        <span className="tool-card-diff-remove">-{removed}</span>
      </div>
      <pre className="tool-card-diff-body">
        {lines.map((line, index) => (
          // 行内容可能重复，因此用行号做 key（顺序稳定，不做重排）
          <span key={index} className={`tool-card-diff-line tool-card-diff-line--${line.type}`}>
            {line.type === "add" ? "+" : line.type === "remove" ? "-" : " "}
            {line.text}
            {"\n"}
          </span>
        ))}
      </pre>
    </div>
  );
}

export function ToolCard({ card, defaultOpen = false }: {
  card: ToolCardModel;
  /** 展开详情（默认收起，避免长输出挤占消息列表）。 */
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const Icon = KIND_ICON[card.kind];

  return (
    <div
      className={`tool-card tool-card--${card.kind} tool-card--${card.status}`}
      data-tool-id={card.id}
    >
      <div className="tool-card-head">
        <span className="tool-card-kind">
          <Icon size={11} />
          {card.kindLabel}
        </span>
        <span className="tool-card-title" title={card.title}>{card.title}</span>
        <span className="tool-card-status">{card.statusLabel}</span>
      </div>

      {card.expandable && (
        <details
          className="tool-card-details"
          open={open}
          onToggle={(event) => setOpen(event.currentTarget.open)}
        >
          <summary className="tool-card-summary">
            <ChevronDown size={11} className="tool-card-caret" />
            查看详情
          </summary>

          {card.kind === "diff" && card.output ? (
            <DiffBody text={card.output} />
          ) : card.output ? (
            <pre className="tool-card-output">{card.output}</pre>
          ) : null}

          {card.input && (
            <div className="tool-card-input">
              <span className="tool-card-input-label">入参</span>
              <pre className="tool-card-input-body">{card.input}</pre>
            </div>
          )}
        </details>
      )}
    </div>
  );
}
