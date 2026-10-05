import { describe, expect, it } from "vitest";
import {
  cardKindFromAcpKind,
  diffStats,
  parseDiffLines,
  toToolCard,
  toolStatusFromAcpStatus,
} from "./toolCard";
import type { AcpToolCallRecord } from "../hooks/useAcpAgent";

describe("工具卡片模型", () => {
  it("ACP kind 映射到卡片形态，未知类型回退通用卡片", () => {
    expect(cardKindFromAcpKind("execute")).toBe("terminal");
    expect(cardKindFromAcpKind("EDIT")).toBe("diff");
    expect(cardKindFromAcpKind("delete")).toBe("diff");
    expect(cardKindFromAcpKind("read")).toBe("read");
    expect(cardKindFromAcpKind("search")).toBe("search");
    expect(cardKindFromAcpKind("think")).toBe("generic");
    expect(cardKindFromAcpKind("")).toBe("generic");
    expect(cardKindFromAcpKind("brand-new-kind")).toBe("generic");
  });

  it("ACP status 归一化为执行状态，未知值不误判为成功", () => {
    expect(toolStatusFromAcpStatus("pending")).toBe("pending");
    expect(toolStatusFromAcpStatus("in_progress")).toBe("running");
    expect(toolStatusFromAcpStatus("completed")).toBe("success");
    expect(toolStatusFromAcpStatus("failed")).toBe("failed");
    expect(toolStatusFromAcpStatus("cancelled")).toBe("cancelled");
    expect(toolStatusFromAcpStatus("something-else")).toBe("unknown");
    expect(toolStatusFromAcpStatus("")).toBe("unknown");
  });

  it("标题缺失时用形态文案兜底，并标记可展开", () => {
    const bare: AcpToolCallRecord = { id: "1", title: "  ", kind: "read", status: "completed" };
    const card = toToolCard(bare);
    expect(card.title).toBe("读取");
    expect(card.expandable).toBe(false);

    const rich: AcpToolCallRecord = {
      id: "2",
      title: "cat src/main.rs",
      kind: "execute",
      status: "completed",
      content: "fn main() {}",
      raw_input: "{\n  \"cmd\": \"cat src/main.rs\"\n}",
    };
    const richCard = toToolCard(rich);
    expect(richCard.kind).toBe("terminal");
    expect(richCard.status).toBe("success");
    expect(richCard.statusLabel).toBe("完成");
    expect(richCard.output).toBe("fn main() {}");
    expect(richCard.input).toContain("\"cmd\"");
    expect(richCard.expandable).toBe(true);
  });

  it("兼容旧缓存里没有 content/raw_input 的记录", () => {
    const legacy = { id: "3", title: "旧记录", kind: "edit", status: "completed" } as AcpToolCallRecord;
    const card = toToolCard(legacy);
    expect(card.output).toBe("");
    expect(card.input).toBe("");
    expect(card.expandable).toBe(false);
  });
});

describe("统一 diff 解析", () => {
  it("区分增删与上下文行，并跳过文件头", () => {
    const diff = [
      "--- a/src/main.rs",
      "+++ b/src/main.rs",
      "@@ -1,2 +1,3 @@",
      " fn main() {",
      "-    old();",
      "+    new();",
      "+    extra();",
      " }",
    ].join("\n");

    const lines = parseDiffLines(diff);
    expect(lines[0]).toEqual({ type: "context", text: "--- a/src/main.rs" });
    expect(lines[1]).toEqual({ type: "context", text: "+++ b/src/main.rs" });
    expect(lines[4]).toEqual({ type: "remove", text: "    old();" });
    expect(lines[5]).toEqual({ type: "add", text: "    new();" });
    expect(diffStats(lines)).toEqual({ added: 2, removed: 1 });
  });

  it("非 diff 输出全部按上下文行处理，不丢内容", () => {
    const lines = parseDiffLines("普通输出\n第二行");
    expect(lines).toHaveLength(2);
    expect(lines.every((line) => line.type === "context")).toBe(true);
    expect(diffStats(lines)).toEqual({ added: 0, removed: 0 });
  });
});
