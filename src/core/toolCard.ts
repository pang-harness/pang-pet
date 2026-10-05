/**
 * 工具调用卡片模型
 *
 * 把 ACP 的 `tool_call` / `tool_call_update` 记录映射为可直接渲染的卡片模型：
 * ACP 的 `kind` 决定卡片形态（终端 / 改动 / 读取 / 搜索 / 通用），`status`
 * 决定状态标签，`content`（工具输出）与 `raw_input`（工具入参）是卡片正文。
 *
 * 这里保持纯函数、无 React 依赖，方便单测覆盖各种 kind/status 组合；
 * 样式与图标由 `components/ToolCard.tsx` 负责。
 */

import type { AcpToolCallRecord } from "../shared/rpc";

/** 卡片形态；与 CSS 类 `tool-card--<kind>` 一一对应。 */
export type ToolCardKind = "terminal" | "diff" | "read" | "search" | "generic";

/** 归一化后的执行状态。 */
export type ToolStatus =
  | "pending"
  | "running"
  | "success"
  | "failed"
  | "cancelled"
  | "unknown";

export interface ToolCardModel {
  id: string;
  kind: ToolCardKind;
  /** 形态角标文案（命令 / 改动 / 读取 / 搜索 / 工具）。 */
  kindLabel: string;
  /** 卡片标题；ACP 未给标题时回退为形态文案。 */
  title: string;
  status: ToolStatus;
  /** 状态角标文案。 */
  statusLabel: string;
  /** 工具输出文本（可能已被后端截断）。 */
  output: string;
  /** 工具入参 JSON 文本。 */
  input: string;
  /** 是否有可展开的正文。 */
  expandable: boolean;
}

/** ACP 工具类型 → 卡片形态。未登记的类型统一走通用卡片。 */
const KIND_BY_ACP_KIND: Record<string, ToolCardKind> = {
  execute: "terminal",
  edit: "diff",
  write: "diff",
  delete: "diff",
  move: "diff",
  read: "read",
  search: "search",
};

const KIND_LABEL: Record<ToolCardKind, string> = {
  terminal: "命令",
  diff: "改动",
  read: "读取",
  search: "搜索",
  generic: "工具",
};

const STATUS_LABEL: Record<ToolStatus, string> = {
  pending: "等待",
  running: "执行中",
  success: "完成",
  failed: "失败",
  cancelled: "已取消",
  unknown: "未知",
};

/** ACP `kind` → 卡片形态。 */
export function cardKindFromAcpKind(kind: string): ToolCardKind {
  return KIND_BY_ACP_KIND[kind.trim().toLowerCase()] ?? "generic";
}

/** ACP `status` → 归一化状态。 */
export function toolStatusFromAcpStatus(status: string): ToolStatus {
  switch (status.trim().toLowerCase()) {
    case "pending":
      return "pending";
    case "in_progress":
    case "running":
      return "running";
    case "completed":
    case "success":
    case "succeeded":
      return "success";
    case "failed":
    case "error":
      return "failed";
    case "cancelled":
    case "canceled":
      return "cancelled";
    default:
      // 未知/缺失状态不猜测语义，只做中性展示。
      return "unknown";
  }
}

export function toolKindLabel(kind: ToolCardKind): string {
  return KIND_LABEL[kind];
}

export function toolStatusLabel(status: ToolStatus): string {
  return STATUS_LABEL[status];
}

/** 一条记录 → 一张卡片。 */
export function toToolCard(record: AcpToolCallRecord): ToolCardModel {
  const kind = cardKindFromAcpKind(record.kind ?? "");
  const status = toolStatusFromAcpStatus(record.status ?? "");
  const output = (record.content ?? "").trim();
  const input = (record.raw_input ?? "").trim();
  const kindLabel = KIND_LABEL[kind];
  const title = (record.title ?? "").trim();
  return {
    id: record.id,
    kind,
    kindLabel,
    title: title || kindLabel,
    status,
    statusLabel: STATUS_LABEL[status],
    output,
    input,
    expandable: output.length > 0 || input.length > 0,
  };
}

export interface DiffLine {
  type: "add" | "remove" | "context";
  text: string;
}

/**
 * 把工具输出按统一 diff 的约定切成行。
 *
 * 只认行首的 +/-，并排除 `+++` / `---` 文件头，避免把文件头渲染成增删行；
 * 不是 diff 的普通输出会全部落到 context，仍可读。
 */
export function parseDiffLines(text: string): DiffLine[] {
  return text.split("\n").map((line): DiffLine => {
    if (line.startsWith("+") && !line.startsWith("+++")) {
      return { type: "add", text: line.slice(1) };
    }
    if (line.startsWith("-") && !line.startsWith("---")) {
      return { type: "remove", text: line.slice(1) };
    }
    return { type: "context", text: line };
  });
}

export interface DiffStats {
  added: number;
  removed: number;
}

export function diffStats(lines: DiffLine[]): DiffStats {
  let added = 0;
  let removed = 0;
  for (const line of lines) {
    if (line.type === "add") added += 1;
    else if (line.type === "remove") removed += 1;
  }
  return { added, removed };
}
