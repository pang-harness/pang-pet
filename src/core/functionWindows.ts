/**
 * 功能窗口注册表（前端视图）
 *
 * 与 Rust 侧 `src-tauri/src/function_window.rs` 共用同一份
 * [function-windows.json](../function-windows.json)，避免标签、标题、
 * Hash 路由在两处各写一遍后走偏。新增功能页面只需改 JSON：
 *
 *   1. 在 function-windows.json 的 windows 数组中追加一项
 *   2. 在 App.tsx 的 FUNCTION_WINDOW_VIEWS 中登记对应组件
 *   3. 执行 `npm run check` 校验权限与路由一致性
 */

import registry from "../../function-windows.json";
import type { BetaFeatures } from "../shared/rpc";

/** 关闭窗口时的业务收尾方式。 */
export type FunctionWindowCloseBehavior =
  /** 仅隐藏窗口，不做额外收尾（默认）。 */
  | "hide"
  /** 结束录音后再隐藏。 */
  | "stop-recording"
  /** 隐藏窗口，但后台接收/传输继续运行。 */
  | "keep-transfer";

export interface FunctionWindowTray {
  /** root = 托盘一级菜单；more = “更多” 子菜单。 */
  group: "root" | "more";
  text: string;
}

export interface FunctionWindowEntry {
  /** 窗口标签，同时是 Rust 创建窗口与 Hash 路由的唯一标识。 */
  label: string;
  /** 标题栏展示名（窗口标题为「蓝胖子 · title」）。 */
  title: string;
  /** Hash 路由；默认与 label 一致，由一致性检查保证。 */
  hash: string;
  /** 历史标签，打开时重定向到 label。 */
  aliases: string[];
  /**
   * 托盘入口；为 `null` 表示该窗口只能由程序打开（如二维码窗口），不进托盘菜单。
   */
  tray: FunctionWindowTray | null;
  /** 是否出现在桌宠右键菜单中。 */
  contextMenu: boolean;
  /** 实验功能；未在设置中开启时打开会被 Rust 侧拦截并提示。 */
  beta?: boolean;
  close: FunctionWindowCloseBehavior;
  /** 窗口尺寸覆盖；未配置时使用全局 size。 */
  size?: { width: number; height: number; minWidth: number; minHeight: number };
}

/** 功能窗口统一尺寸（逻辑像素）。 */
export const FUNCTION_WINDOW_SIZE = registry.size;

/** 首次安装引导使用的窗口标签。 */
export const ONBOARDING_WINDOW_LABEL: string = registry.onboarding;

/** 双击桌宠时默认打开的功能窗口。 */
export const PET_DEFAULT_WINDOW_LABEL: string = registry.petDefault;

/** 所有已注册的功能窗口，顺序即托盘与右键菜单的展示顺序。 */
export const FUNCTION_WINDOWS = registry.windows as unknown as FunctionWindowEntry[];

/** 注册表里出现的全部窗口标签（含历史别名），用于权限校验。 */
export function allFunctionWindowLabels(): string[] {
  const labels: string[] = [];
  for (const entry of FUNCTION_WINDOWS) {
    labels.push(entry.label, ...entry.aliases);
  }
  return labels;
}

/** 按标签查找；历史别名同样命中。 */
export function findFunctionWindow(label: string): FunctionWindowEntry | undefined {
  return FUNCTION_WINDOWS.find(
    (entry) => entry.label === label || entry.aliases.includes(label),
  );
}

/** 由 URL hash 解析出窗口注册项；空 hash 返回 undefined（即桌宠主视图）。 */
export function resolveFunctionWindow(hash: string): FunctionWindowEntry | undefined {
  const value = hash.replace(/^#/, "").trim();
  if (!value) return undefined;
  return findFunctionWindow(value);
}

/** 需要在桌宠右键菜单中展示的功能窗口。 */
export function contextMenuFunctionWindows(): FunctionWindowEntry[] {
  return FUNCTION_WINDOWS.filter((entry) => entry.contextMenu);
}

/**
 * 实验功能窗口，供无托盘环境兜底展示：托盘缺失时用户无从发现这些入口，
 * 右键菜单展示后由 Rust 侧拦截未开启的实验功能并提示去设置开启。
 */
export function betaFunctionWindows(): FunctionWindowEntry[] {
  return FUNCTION_WINDOWS.filter((entry) => entry.beta === true);
}

/**
 * 按设置开关过滤实验功能：已开启的才进右键菜单（与托盘「更多」行为一致）。
 * label 转 snake_case 键（barrier-break → barrier_break）。
 * features 为 null（查询失败）时返回空——调用方应回退到全量兜底展示。
 */
export function enabledBetaWindows(
  features: BetaFeatures | null,
): FunctionWindowEntry[] {
  if (!features) return [];
  return betaFunctionWindows().filter((entry) => {
    const key = entry.label.replace("-", "_") as keyof BetaFeatures;
    return features[key] === true;
  });
}
