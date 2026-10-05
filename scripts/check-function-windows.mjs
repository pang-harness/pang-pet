#!/usr/bin/env node
/**
 * 功能窗口注册一致性检查
 *
 * 目的：新增功能页面时，漏改任何一处都能在构建期被发现，而不是等到
 * 运行时出现“拖动/关闭没反应”这类权限问题。
 *
 * 校验项：
 *   1. 注册表本身：标签唯一、hash 与 label 一致、别名不冲突、托盘文案非空；
 *   2. capabilities/default.json 的 windows 覆盖全部标签与别名；
 *   3. capabilities/default.json 的 permissions 覆盖功能窗口实际调用所需的权限；
 *   4. 前端路由与窗口创建不得再硬编码窗口标签（必须走注册表）。
 *
 * 接入方式：`npm run check`，并作为 `npm run build` 的前置步骤。
 */

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (relative) => readFileSync(join(root, relative), "utf8");

/** 功能窗口实际调用到的原生 API 所对应的最小权限集。 */
const REQUIRED_PERMISSIONS = [
  "core:default",
  "core:window:allow-show",           // 打开/复用窗口
  "core:window:allow-hide",           // 统一关闭行为：隐藏而非销毁
  "core:window:allow-center",         // 桌宠主窗口不可见时的兜底居中
  "core:window:allow-set-position",   // 初始定位
  "core:window:allow-outer-position", // 按桌宠位置摆放功能窗口
  "core:window:allow-set-size",       // 模型下载面板临时放大主窗口
  "core:window:allow-set-resizable",  // 调整尺寸前需临时放开可调
  "core:window:allow-set-always-on-top", // 标题栏置顶按钮
  "core:window:allow-is-always-on-top",  // 置顶按钮状态与真实状态同步
  "core:window:allow-start-dragging", // 标题栏拖动
  "core:window:allow-set-focus",      // 复用窗口时聚焦
  "core:window:allow-is-visible",     // 托盘显示/隐藏切换
  "core:webview:allow-create-webview-window",
];

const errors = [];
const fail = (message) => errors.push(message);

// ── 1. 注册表自身 ────────────────────────────────────────────────
const registry = JSON.parse(read("function-windows.json"));
if (!Array.isArray(registry.windows) || registry.windows.length === 0) {
  fail("function-windows.json 缺少 windows 数组");
}

// seen 含历史别名（用于权限覆盖校验）；labels 只含当前标签（用于路由校验）
const seen = new Set();
const labels = new Set();
const closeBehaviors = new Set(["hide", "stop-recording", "keep-transfer"]);
for (const entry of registry.windows ?? []) {
  const { label, title, hash, aliases = [], tray, contextMenu, close } = entry;
  if (!label) fail("注册表存在缺少 label 的项");
  if (seen.has(label)) fail(`重复窗口标签: ${label}`);
  seen.add(label);
  labels.add(label);
  for (const alias of aliases) {
    if (seen.has(alias)) fail(`别名与其他标签冲突: ${alias}`);
    seen.add(alias);
  }
  if (!title) fail(`窗口 ${label} 缺少 title`);
  if (hash !== label) {
    fail(`窗口 ${label} 的 hash(${hash}) 必须与 label 一致，否则路由与窗口标签会走偏`);
  }
  // tray 为 null 表示「仅程序打开」的窗口（如二维码），不参与托盘菜单。
  if (tray !== null && tray !== undefined) {
    if (!tray.text) fail(`窗口 ${label} 缺少托盘文案`);
    if (tray.group !== "root" && tray.group !== "more") {
      fail(`窗口 ${label} 的 tray.group 只能是 root 或 more`);
    }
  }
  if (typeof contextMenu !== "boolean") fail(`窗口 ${label} 缺少 contextMenu 布尔值`);
  if (!["hide", "stop-recording", "keep-transfer"].includes(close)) {
    fail(`窗口 ${label} 的 close 取值非法: ${close}`);
  }
  const size = registry.size ?? {};
  if (!(size.width > 0 && size.height > 0 && size.minWidth > 0 && size.minHeight > 0)) {
    fail("function-windows.json 的 size/minWidth/minHeight 必须为正数");
  }
}

// ── 2. capabilities 窗口覆盖 ─────────────────────────────────────
const capability = JSON.parse(read("src-tauri/capabilities/default.json"));
const declared = new Set(capability.windows ?? []);
for (const label of seen) {
  if (!declared.has(label)) {
    fail(`capabilities/default.json 的 windows 未包含「${label}」，该窗口调用原生 API 会被拒`);
  }
}
for (const label of declared) {
  if (label === "main") continue;
  if (!seen.has(label)) {
    fail(`capabilities/default.json 声明了未注册的窗口「${label}」，请清理或补进注册表`);
  }
}

// ── 3. capabilities 权限覆盖 ─────────────────────────────────────
const granted = new Set(capability.permissions ?? []);
for (const permission of REQUIRED_PERMISSIONS) {
  if (!granted.has(permission)) {
    fail(`capabilities/default.json 缺少权限「${permission}」`);
  }
}

// ── 4. 路由与窗口创建不得脱离注册表 ──────────────────────────────
// 4a. 前端路由的 case 标签必须能在注册表中找到。
const appSource = read("src/App.tsx");
if (!appSource.includes("resolveFunctionWindow(")) {
  fail("src/App.tsx 必须通过 resolveFunctionWindow() 解析 hash 路由");
}
const caseLabels = [...appSource.matchAll(/case\s+["']([a-z0-9-]+)["']\s*:/g)]
  .map((m) => m[1])
  // close 收尾方式的 switch 不是路由分支
  .filter((value) => !closeBehaviors.has(value));
for (const label of caseLabels) {
  if (!labels.has(label)) {
    fail(`src/App.tsx 路由中的 case「${label}」不在注册表中，页面将无法打开`);
  }
}
for (const label of labels) {
  if (!caseLabels.includes(label)) {
    fail(`src/App.tsx 缺少窗口「${label}」的路由分支`);
  }
}

// 4b. Rust 侧窗口创建与托盘入口一律走注册表，不允许再硬编码标签。
const libSource = read("src-tauri/src/lib.rs");
for (const label of seen) {
  if (new RegExp(`["'\`]${label}["'\`]`).test(libSource)) {
    fail(
      `src-tauri/src/lib.rs 中硬编码了窗口标签「${label}」；` +
      "窗口创建与托盘入口请统一走 function_window 注册表",
    );
  }
}

// ── 结果 ─────────────────────────────────────────────────────────
if (errors.length > 0) {
  console.error("✗ 功能窗口注册一致性检查未通过：\n");
  for (const message of errors) console.error(`  - ${message}`);
  console.error(`\n共 ${errors.length} 项。请修正后重试（npm run check）。`);
  process.exit(1);
}

console.log(`✓ 功能窗口注册一致：${registry.windows.length} 个窗口，${seen.size} 个标签，权限齐备。`);
