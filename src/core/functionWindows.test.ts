import { describe, expect, it } from "vitest";
import {
  FUNCTION_WINDOWS,
  allFunctionWindowLabels,
  betaFunctionWindows,
  contextMenuFunctionWindows,
  enabledBetaWindows,
  findFunctionWindow,
  resolveFunctionWindow,
} from "./functionWindows";

describe("功能窗口注册表", () => {
  it("标签与别名全局唯一", () => {
    const labels = allFunctionWindowLabels();
    expect(new Set(labels).size).toBe(labels.length);
  });

  it("hash 路由与标签一致，避免路由与窗口标签走偏", () => {
    for (const entry of FUNCTION_WINDOWS) {
      expect(entry.hash).toBe(entry.label);
    }
  });

  it("历史别名解析到当前标签", () => {
    const settings = findFunctionWindow("wakeword-settings");
    expect(settings?.label).toBe("settings");
    expect(resolveFunctionWindow("#wakeword-settings")?.label).toBe("settings");
  });

  it("空 hash 与未知标签回退到桌宠主视图", () => {
    expect(resolveFunctionWindow("")).toBeUndefined();
    expect(resolveFunctionWindow("#")).toBeUndefined();
    expect(resolveFunctionWindow("unknown-page")).toBeUndefined();
  });

  it("每个窗口都声明了关闭时的收尾方式", () => {
    for (const entry of FUNCTION_WINDOWS) {
      expect(["hide", "stop-recording", "keep-transfer"]).toContain(entry.close);
    }
  });

  it("右键菜单入口是注册表的子集", () => {
    // 全平台右键常驻设置入口，确保托盘图标被系统隐藏时用户仍有入口
    const menu = contextMenuFunctionWindows();
    expect(menu.length).toBeGreaterThan(0);
    for (const entry of menu) {
      expect(findFunctionWindow(entry.label)).toBe(entry);
    }
  });

  it("实验功能入口可兜底进无托盘右键菜单，且都注册了托盘分组", () => {
    const beta = betaFunctionWindows();
    // 越障、局域网传输两个实验功能都应被兜底展示
    expect(beta.map((entry) => entry.label).sort()).toEqual([
      "barrier-break",
      "lan-transfer",
    ]);
    for (const entry of beta) {
      // 兜底打开走托盘同款开窗链路，必须有 tray 入口语义
      expect(entry.tray).not.toBeNull();
      // 与右键常驻菜单无重复：常驻菜单不含实验功能
      expect(entry.contextMenu).toBe(false);
    }
  });

  it("实验功能按设置开关显隐（与托盘「更多」行为一致）", () => {
    const all = enabledBetaWindows({ barrier_break: true, lan_transfer: true });
    expect(all.map((entry) => entry.label).sort()).toEqual([
      "barrier-break",
      "lan-transfer",
    ]);

    const onlyBreak = enabledBetaWindows({ barrier_break: true, lan_transfer: false });
    expect(onlyBreak.map((entry) => entry.label)).toEqual(["barrier-break"]);

    const none = enabledBetaWindows({ barrier_break: false, lan_transfer: false });
    expect(none).toEqual([]);

    // 查询失败（null）不误展示任何入口，由调用方回退全量兜底
    expect(enabledBetaWindows(null)).toEqual([]);
  });
});
