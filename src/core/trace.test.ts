import { describe, expect, it } from "vitest";
import {
  buildTraceTurn,
  latestTraceMessageId,
  traceStepLabel,
  traceTurnSummary,
  turnIndexByMessageId,
} from "./trace";
import type { AcpToolCallRecord } from "../hooks/useAcpAgent";

const tool = (id: string, title: string): AcpToolCallRecord => ({
  id,
  title,
  kind: "read",
  status: "completed",
});

describe("Turn / Step 切分", () => {
  it("思考在前、工具调用按顺序成步，并统计次数", () => {
    const turn = buildTraceTurn(
      {
        thought: "先看目录结构",
        toolCalls: [tool("a", "ls"), tool("b", "cat main.rs")],
        agent: "traecli",
      },
      2,
    );

    expect(turn.index).toBe(2);
    expect(turn.agent).toBe("traecli");
    expect(turn.toolCount).toBe(2);
    expect(turn.completed).toBe(true);
    expect(turn.steps.map((step) => step.kind)).toEqual(["thought", "tool", "tool"]);
    expect(turn.steps.map((step) => step.index)).toEqual([1, 2, 3]);
  });

  it("空白思考不占步骤位，纯工具轮次同样成立", () => {
    const turn = buildTraceTurn({ thought: "   ", toolCalls: [tool("a", "ls")], agent: "" }, 1);
    expect(turn.steps).toHaveLength(1);
    expect(turn.steps[0]!.kind).toBe("tool");
    expect(turn.steps[0]!.index).toBe(1);
  });

  it("空轮次返回零步，便于渲染层直接跳过", () => {
    const turn = buildTraceTurn({ thought: "", toolCalls: [], agent: "" }, 1);
    expect(turn.steps).toHaveLength(0);
    expect(traceTurnSummary(turn)).toBe("第 1 轮 · 0 步");
  });

  it("执行中的轮次标记为未完成", () => {
    const turn = buildTraceTurn({ thought: "思考中", toolCalls: [], agent: "traecli" }, 3, false);
    expect(turn.completed).toBe(false);
    expect(traceTurnSummary(turn)).toBe("第 3 轮 · 1 步");
  });

  it("步骤名优先用工具标题，缺失时回退", () => {
    const turn = buildTraceTurn(
      { thought: "", toolCalls: [tool("a", "  "), tool("b", "grep")], agent: "" },
      1,
    );
    expect(traceStepLabel(turn.steps[0]!)).toBe("工具调用");
    expect(traceStepLabel(turn.steps[1]!)).toBe("grep");
  });
});

describe("会话级 Turn 编号", () => {
  const messages = [
    { id: 1, role: "user" as const },
    { id: 2, role: "pet" as const },
    { id: 3, role: "user" as const },
    { id: 4, role: "pet" as const, acpData: { thought: "", toolCalls: [], agent: "traecli" } },
    { id: 5, role: "pet" as const, acpData: { thought: "x", toolCalls: [], agent: "traecli" } },
  ];

  it("只有带 acpData 的消息占轮次，编号从 1 递增", () => {
    const turns = turnIndexByMessageId(messages);
    expect(turns.get(4)).toBe(1);
    expect(turns.get(5)).toBe(2);
    expect(turns.has(1)).toBe(false);
    expect(turns.has(2)).toBe(false);
  });

  it("轮次编号基于全量消息，与懒加载切片无关", () => {
    // 模拟只渲染最后两条可见消息时，轮次数字仍应保持 1/2
    const visible = messages.slice(3);
    const turns = turnIndexByMessageId(messages);
    expect(visible.map((message) => turns.get(message.id))).toEqual([1, 2]);
  });

  it("最后一条 Trace 消息用于默认展开", () => {
    expect(latestTraceMessageId(messages)).toBe(5);
    expect(latestTraceMessageId([{ id: 1 }, { id: 2 }])).toBeNull();
  });
});
