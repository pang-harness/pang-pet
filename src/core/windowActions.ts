/**
 * 原生窗口动作的统一封装
 *
 * 功能窗口的显示、隐藏、置顶、拖动都从这里进出，好处有三：
 *   - 浏览器预览（`npm run dev` 直开）不调用任何缺失的 Tauri API；
 *   - 原生调用失败统一报错，不会被误判成“浏览器环境”而改写路由；
 *   - 关闭行为统一为隐藏窗口，重新打开时保留页面状态。
 */

import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { call } from "../shared/rpc";

/** 是否运行在浏览器预览中（非 Tauri 容器）。 */
export function isBrowserPreview(): boolean {
  return !isTauri();
}

/** 统一报告原生窗口调用失败；权限缺失也会落到这里，便于定位。 */
export function reportNativeWindowError(action: string, error: unknown): void {
  console.error(`[Pang] ${action}失败（原生窗口调用）:`, error);
}

/**
 * 关闭功能窗口：统一隐藏而非销毁，下次打开保留页面状态。
 *
 * 浏览器预览下没有原生窗口，退回到主视图路由（仅此分支会改 hash）。
 */
export async function hideCurrentWindow(): Promise<void> {
  if (isBrowserPreview()) {
    window.location.hash = "";
    return;
  }
  try {
    await getCurrentWindow().hide();
  } catch (error) {
    reportNativeWindowError("隐藏窗口", error);
  }
}

/** 读取窗口真实置顶状态，失败返回 null 由调用方保持原状。 */
export async function readAlwaysOnTop(): Promise<boolean | null> {
  if (isBrowserPreview()) return null;
  try {
    return await getCurrentWindow().isAlwaysOnTop();
  } catch (error) {
    reportNativeWindowError("读取窗口置顶状态", error);
    return null;
  }
}

/** 切换置顶；返回切换后的真实状态，失败返回 null。 */
export async function toggleAlwaysOnTop(next: boolean): Promise<boolean | null> {
  if (isBrowserPreview()) return null;
  try {
    await getCurrentWindow().setAlwaysOnTop(next);
    return next;
  } catch (error) {
    reportNativeWindowError(next ? "窗口置顶" : "取消置顶", error);
    return null;
  }
}

/** 拖动窗口；非左键或浏览器预览下直接忽略。 */
export function startWindowDrag(button = 0): void {
  if (isBrowserPreview() || button !== 0) return;
  getCurrentWindow()
    .startDragging()
    .catch((error) => reportNativeWindowError("拖动窗口", error));
}

/**
 * 打开功能窗口。
 *
 * 已存在时 Rust 侧复用并聚焦；浏览器预览下直接切 hash 路由，不调用 Tauri。
 */
export async function openFunctionWindow(label: string): Promise<void> {
  if (isBrowserPreview()) {
    window.location.hash = label;
    return;
  }
  try {
    await call("open_function_window", { label });
  } catch (error) {
    reportNativeWindowError(`打开功能窗口「${label}」`, error);
  }
}
