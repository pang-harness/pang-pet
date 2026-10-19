/**
 * 版本更新亮点提示（What's New）
 *
 * 一次性提示：用户点过「知道了」后把该条 id 写入本地水位，之后不再重复打扰。
 * 采用「纯读 + 显式记录」两步：
 *   - 读取：`nextUnseenReminder()` 只做挑选，不写存储，可以在渲染阶段安全调用；
 *   - 记录：`markReminderSeen()` 在用户确认后写入。
 * 这样即使写入失败（隐私模式 / 配额），后果也只是下次再提示一次，不会丢数据。
 *
 * 存储同时写入两处：
 *   - localStorage（Web 端、Tauri 浏览器模式）
 *   - Tauri 后端 state.json（桌宠端，文件级持久化，比 localStorage 更可靠）
 * 读取时合并两处来源，任一有记录即视为已读。
 */

import { isTauri } from "@tauri-apps/api/core";

export interface FeatureReminder {
  /** 稳定 id：一旦发布不可复用，它就是「已读水位」的键。 */
  id: string;
  title: string;
  /** 亮点条目，建议 2-3 条短句。 */
  bullets: string[];
  /** 该亮点对应的版本号；仅用于展示，不参与是否展示的判断。 */
  version?: string;
}

/**
 * 亮点清单（新的写在后面，用户按发布顺序逐条看到）。
 *
 * 只登记「用户能感知」的变更，内部重构不在此列。
 */
export const FEATURE_REMINDERS: FeatureReminder[] = [
  {
    id: "2026-10-03-agent-trace",
    title: "执行过程看得见了",
    bullets: [
      "对话里按「轮次 / 步骤」展开 ACP 执行轨迹",
      "工具调用按类型成卡片：命令、改动、读取、搜索",
      "改动卡片直接标出新增 / 删除行",
    ],
    version: "0.1.2",
  },
  {
    id: "2026-10-03-permission",
    title: "敏感操作先问你",
    bullets: [
      "Agent 请求授权时弹出确认卡片",
      "不回应会超时自动拒绝，任务不会卡住",
    ],
    version: "0.1.2",
  },
  {
    id: "2026-10-03-multi-monitor",
    title: "多显示器也能溜达",
    bullets: [
      "漫游时可以走过屏幕之间的接缝",
      "各屏 Dock / 任务栏高度不同也能正确落脚",
    ],
    version: "0.1.2",
  },
  {
    id: "2026-10-05-terminal",
    title: "桌宠里也能敲命令",
    bullets: [
      "右键菜单打开终端面板，直接在桌宠里运行命令",
      "支持常用命令快速执行，不用切到终端 App",
    ],
    version: "0.1.4",
  },
  {
    id: "2026-10-05-drag-install",
    title: "拖一下就装新皮肤",
    bullets: [
      "把皮肤 ZIP 包拖到桌宠身上，自动安装",
      "装完立刻切换，不用手动找目录放文件",
    ],
    version: "0.1.4",
  },
  {
    id: "2026-10-05-tts-parallel",
    title: "说话更顺了",
    bullets: [
      "TTS 并行合成，句间不再有明显停顿",
      "长回答边说边合成，整体更流畅",
    ],
    version: "0.1.4",
  },
  {
    id: "2026-10-05-permission-v2",
    title: "授权更省心",
    bullets: [
      "授权弹窗支持「本次放行 / 始终允许 / 拒绝」三级选择",
      "审批模式改到工具栏下拉菜单，聊天区更清爽",
    ],
    version: "0.1.4",
  },
  {
    id: "2026-10-10-tts-persistent",
    title: "说话更连贯",
    bullets: [
      "TTS 改用持久输出流，句间不再音量忽高忽低",
      "播放更平滑，也更省系统资源",
    ],
    version: "0.1.5",
  },
  {
    id: "2026-10-10-voice-polish",
    title: "语音更懂你",
    bullets: [
      "录音按钮秒反应，不再感觉卡顿失灵",
      "识别到「嗯/啊/哦」等语气词不再误触发回复",
    ],
    version: "0.1.5",
  },
  {
    id: "2026-10-10-permission-fix",
    title: "授权更稳定",
    bullets: [
      "修复 Agent 授权卡片无法弹出的问题",
      "授权确认现在能正确回传并完成任务",
    ],
    version: "0.1.5",
  },
  {
    id: "2026-10-10-autostart",
    title: "登录自动启动",
    bullets: [
      "在「设置 → 基础」中一键开启开机自启动",
      "支持 Windows、macOS 和 Linux",
    ],
    version: "0.1.5",
  },
  {
    id: "2026-10-19-model-manifest",
    title: "模型不再重复下载",
    bullets: [
      "本地模型改用版本化目录，升级后直接复用已下载模型",
      "模型版本与文件清单记录在 manifest.json，来源可追溯",
    ],
    version: "0.1.6",
  },
];

export const SEEN_REMINDERS_KEY = "pang.seen-feature-reminders";

/** 已读水位最多保留的 id 数量，避免长期使用后无限增长。 */
export const MAX_SEEN_REMINDERS = 50;

/** 只用到这两个方法，便于测试注入与私有模式降级。 */
export interface ReminderStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

/**
 * 取可用的 localStorage；无法写入时返回 null（隐私模式、配额用尽等）。
 *
 * 用一次探测写入判断可用性，避免之后每次写入都抛异常刷日志。
 */
export function resolveStorage(): ReminderStorage | null {
  try {
    const storage = globalThis.localStorage;
    if (!storage) return null;
    const probeKey = "__pang_storage_probe__";
    storage.setItem(probeKey, "1");
    storage.removeItem(probeKey);
    return storage;
  } catch {
    return null;
  }
}

/** 读取已读 id 列表；内容损坏时按「未读过」处理，而不是抛错。 */
export function readSeenReminderIds(storage: ReminderStorage | null): string[] {
  if (!storage) return [];
  try {
    const raw = storage.getItem(SEEN_REMINDERS_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((value): value is string => typeof value === "string" && value.length > 0);
  } catch {
    return [];
  }
}

/** 记录一条已读；重复记录幂等，超出上限时丢弃最旧的 id。 */
export function markReminderSeen(storage: ReminderStorage | null, id: string): string[] {
  const seen = readSeenReminderIds(storage);
  if (seen.includes(id)) return seen;
  const next = [...seen, id].slice(-MAX_SEEN_REMINDERS);
  try {
    storage?.setItem(SEEN_REMINDERS_KEY, JSON.stringify(next));
  } catch {
    // 写失败只影响「下次是否再提示」，不影响本次使用。
  }
  return next;
}

/** 按发布顺序挑出第一条未读；全部读过返回 null。 */
export function nextUnseenReminder(
  reminders: FeatureReminder[] = FEATURE_REMINDERS,
  seenIds: string[] = [],
): FeatureReminder | null {
  const seen = new Set(seenIds);
  return reminders.find((reminder) => !seen.has(reminder.id)) ?? null;
}

// ============================================================================
// Tauri 文件级持久化（比 localStorage 更可靠，兜底）
// ============================================================================

/**
 * 从 Tauri 后端 state.json 读取已读 ID。
 *
 * 与 localStorage 的 `readSeenReminderIds` 并行使用，
 * 读取时合并两处来源：任一有记录即视为已读。
 */
export async function readSeenReminderIdsFromFile(): Promise<string[]> {
  if (!isTauri()) return [];
  try {
    const { call } = await import("../shared/rpc");
    return (await call("get_seen_feature_reminders")) as string[];
  } catch {
    return [];
  }
}

/**
 * 将 ID 写入 Tauri 后端 state.json（幂等，不重复写入）。
 *
 * 与 localStorage 的 `markReminderSeen` 同时调用，
 * 任一写入成功即可在下一次启动时阻止重复提示。
 */
export async function markReminderSeenToFile(id: string): Promise<void> {
  if (!isTauri()) return;
  try {
    const { call } = await import("../shared/rpc");
    await call("mark_feature_reminder_seen", { id });
  } catch {
    // 写失败只影响「下次是否再提示」，不影响本次使用。
  }
}

/**
 * 合并 localStorage 与文件级持久化的已读 ID。
 *
 * 两处来源取并集，确保任一记录过的 ID 都不会重复提示。
 */
export async function readAllSeenReminderIds(
  storage: ReminderStorage | null,
): Promise<string[]> {
  const localIds = readSeenReminderIds(storage);
  const fileIds = await readSeenReminderIdsFromFile();
  const merged = new Set([...localIds, ...fileIds]);
  return [...merged];
}

/**
 * 同时写入 localStorage 和 Tauri 文件级持久化。
 *
 * 任一失败不影响另一端，也不会抛异常阻断 UI。
 */
export async function persistReminderSeen(
  storage: ReminderStorage | null,
  id: string,
): Promise<void> {
  markReminderSeen(storage, id);
  await markReminderSeenToFile(id);
}
