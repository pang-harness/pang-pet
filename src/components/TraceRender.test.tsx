/**
 * Trace 渲染冒烟测试
 *
 * 用 react-dom/server 静态渲染工具卡片与 Trace 轮次，确认形态类名、
 * 状态文案与步骤结构在服务端渲染阶段就能正确产出（原生调用都在
 * useEffect 里，渲染阶段不会触发）。
 */

import { describe, expect, it } from "vitest";
import { renderToString } from "react-dom/server";
import { AgentTrace } from "./AgentTrace";
import { ToolCard } from "./ToolCard";
import { buildTraceTurn } from "../core/trace";
import { toToolCard } from "../core/toolCard";

describe("工具卡片渲染", () => {
  it("终端类卡片渲染命令详情与入参", () => {
    const html = renderToString(
      <ToolCard
        card={toToolCard({
          id: "t1",
          title: "npm test",
          kind: "execute",
          status: "completed",
          content: "55 passed",
          raw_input: "{\n  \"cmd\": \"npm test\"\n}",
        })}
      />,
    );
    expect(html).toContain("tool-card--terminal");
    expect(html).toContain("tool-card--success");
    expect(html).toContain("命令");
    expect(html).toContain("npm test");
    expect(html).toContain("完成");
    expect(html).toContain("55 passed");
    expect(html).toContain("入参");
  });

  it("改动类卡片按行着色增删", () => {
    const html = renderToString(
      <ToolCard
        card={toToolCard({
          id: "t2",
          title: "编辑 main.rs",
          kind: "edit",
          status: "in_progress",
          content: "@@ -1 +1 @@\n-old();\n+new();",
        })}
      />,
    );
    expect(html).toContain("tool-card--diff");
    expect(html).toContain("tool-card--running");
    expect(html).toContain("tool-card-diff-line--remove");
    expect(html).toContain("tool-card-diff-line--add");
    expect(html).toContain("执行中");
  });

  it("无正文的旧记录只渲染一行摘要，不出现详情折叠", () => {
    const html = renderToString(
      <ToolCard card={toToolCard({ id: "t3", title: "读取配置", kind: "read", status: "completed" })} />,
    );
    expect(html).toContain("tool-card--read");
    expect(html).not.toContain("tool-card-details");
  });
});

describe("Trace 轮次渲染", () => {
  it("按步骤顺序渲染思考与工具，并给出轮次概要", () => {
    const turn = buildTraceTurn(
      {
        thought: "先读目录",
        toolCalls: [
          { id: "a", title: "ls", kind: "execute", status: "completed", content: "src" },
        ],
        agent: "traecli",
      },
      2,
    );
    const html = renderToString(<AgentTrace turn={turn} defaultOpen />);
    expect(html).toContain("agent-trace");
    expect(html).toContain("第 2 轮");
    expect(html).toContain("2 步");
    expect(html).toContain("1 次工具调用");
    expect(html).toContain("思考");
    expect(html).toContain("先读目录");
    expect(html).toContain("tool-card--terminal");
    expect(html).toContain("traecli");
  });

  it("空轮次不渲染任何节点", () => {
    const turn = buildTraceTurn({ thought: "", toolCalls: [], agent: "" }, 1);
    expect(renderToString(<AgentTrace turn={turn} />)).toBe("");
  });
});
