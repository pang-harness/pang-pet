/**
 * 功能页渲染冒烟测试
 *
 * 用 react-dom/server 做一次静态渲染，验证共用外框（WindowFrame）与
 * 公共样式类在四个功能页上都能正常挂载，避免改样式时把结构改坏。
 * 原生窗口调用都在 useEffect 中，服务端渲染阶段不会触发。
 */

import { describe, expect, it } from "vitest";
import { renderToString } from "react-dom/server";
import { Settings } from "./Settings";
import { BarrierBreak } from "./BarrierBreak";
import { LANTransfer } from "./LANTransfer";

describe("功能页渲染冒烟", () => {
  it("设置页挂载共用外框与内容区", () => {
    const html = renderToString(<Settings />);
    expect(html).toContain("pang-window");
    expect(html).toContain("pang-window-content");
    expect(html).toContain("pang-window-header");
  });

  it("折跃门使用公共按钮", () => {
    const html = renderToString(<BarrierBreak />);
    expect(html).toContain("pang-window-content");
    expect(html).toContain("pang-btn");
  });

  it("传送门使用公共分区与空状态", () => {
    const html = renderToString(<LANTransfer />);
    expect(html).toContain("pang-section");
    expect(html).toContain("信令连接");
    expect(html).toContain("pang-empty");
  });
});
