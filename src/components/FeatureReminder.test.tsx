/**
 * 更新亮点卡片渲染冒烟
 *
 * 用 react-dom/server 静态渲染，确认标题、条目、版本号与「知道了」按钮
 * 都能正常挂载（点击行为由 featureReminders.test.ts 覆盖的纯逻辑负责）。
 */

import { describe, expect, it } from "vitest";
import { renderToString } from "react-dom/server";
import { FeatureReminder } from "./FeatureReminder";

describe("更新亮点卡片", () => {
  it("渲染标题、条目、版本号与确认按钮", () => {
    const html = renderToString(
      <FeatureReminder
        reminder={{
          id: "demo",
          title: "执行过程看得见了",
          bullets: ["按轮次 / 步骤展开轨迹", "工具调用成卡片"],
          version: "0.1.1",
        }}
        onDismiss={() => {}}
      />,
    );
    expect(html).toContain("feature-reminder");
    expect(html).toContain("执行过程看得见了");
    expect(html).toContain("按轮次 / 步骤展开轨迹");
    expect(html).toContain("工具调用成卡片");
    // React 服务端渲染会在文本插值处插入注释分隔符，这里只断言版本号本身
    expect(html).toContain("0.1.1");
    expect(html).toContain("知道了");
  });

  it("没有版本号时不渲染版本位", () => {
    const html = renderToString(
      <FeatureReminder
        reminder={{ id: "demo", title: "标题", bullets: ["条目"] }}
        onDismiss={() => {}}
      />,
    );
    expect(html).not.toContain("feature-reminder-version");
  });

  it("bullet 文本重复时仍能完整渲染列表项", () => {
    const html = renderToString(
      <FeatureReminder
        reminder={{
          id: "duplicate-bullets",
          title: "标题",
          bullets: ["重复条目", "重复条目"],
        }}
        onDismiss={() => {}}
      />,
    );
    expect(html).toContain("重复条目");
    expect(html.match(/重复条目/g)?.length).toBe(2);
  });
});
