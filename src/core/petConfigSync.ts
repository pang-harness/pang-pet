/**
 * 桌宠配置云端同步引擎。
 *
 * 与 Server `/api/v1/pet/config` 双向同步（字段级时间戳，谁新谁赢）：
 *
 * - 读取本机配置（Rust `get_pet_config`）与云端配置（GET /pet/config）；
 * - 逐字段取「时间戳更大」的一方作为合并结果，等值时间戳以云端为准；
 * - 把「比云端新」的字段推送上去（PUT，服务端幂等合并）；
 * - 把「比本机新」的字段落盘（Rust `apply_pet_config`，皮肤未安装/唤醒词
 *   校验失败等会被跳过并返回原因）。
 *
 * 两个方向共用同一个合并函数，因此两端最终收敛到同一份配置：
 * 新装桌宠（本机时间戳全 0）→ 云端整体拉下来；桌宠本地改完 → 立即推上去；
 * Web 端改了 → 桌宠下次连接（或手动同步）时拉下来。
 */

import { call } from "../shared/rpc";
import { readServerUrl } from "./clientConfig";
import type {
  PetApplyResult,
  PetConfig,
  PetWakewordConfig,
} from "../shared/rpc";

export type SyncFieldName = "pet_name" | "wakeword" | "active_skin" | "personalization";

const FIELD_NAMES: SyncFieldName[] = ["pet_name", "wakeword", "active_skin", "personalization"];

/** 云端配置的字段形状（Server `pet_config`，wakeword 只有 phrase/score/threshold）。 */
export interface ServerPetConfigField {
  value: unknown;
  updated_at: number;
}

export interface ServerPetConfig {
  schema_version: number;
  updated_at: number;
  fields: Partial<Record<SyncFieldName, ServerPetConfigField>>;
}

/** 合并结果字段（wakeword 归一化为 phrase/score/threshold）。 */
export interface MergedPetField {
  value: unknown;
  updated_at: number;
}

export type MergedPetConfig = Record<SyncFieldName, MergedPetField>;

export interface SyncSkipped {
  field: string;
  reason: string;
}

export interface PetSyncSummary {
  /** 是否成功读取到云端配置（离线/未登录为 false，此时不做任何覆盖）。 */
  serverOnline: boolean;
  /** 从云端拉到本机并已应用的字段。 */
  pulled: SyncFieldName[];
  /** 已推送到云端的本机字段。 */
  pushed: SyncFieldName[];
  /** 云端要求应用但本机未能应用的字段（如皮肤未安装）。 */
  skipped: SyncSkipped[];
}

export interface PetSyncOptions {
  /** 触发来源，仅用于日志。 */
  source?: string;
}

const API_PATH = "/api/v1/pet/config";
const REQUEST_TIMEOUT_MS = 6000;

/** 唤醒词归一化：只保留云端关注的 phrase/score/threshold。 */
function canonicalWakeword(value: unknown): { phrase: string; score: number; threshold: number } {
  const candidate = (value ?? {}) as Partial<PetWakewordConfig>;
  return {
    phrase: typeof candidate.phrase === "string" ? candidate.phrase : "",
    score: typeof candidate.score === "number" ? candidate.score : 1.5,
    threshold: typeof candidate.threshold === "number" ? candidate.threshold : 0.35,
  };
}

/** 归一化字段值，用于本机与云端比较。 */
function canonicalValue(name: SyncFieldName, value: unknown): unknown {
  if (name === "wakeword") return canonicalWakeword(value);
  return value;
}

function sameValue(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

async function fetchServerConfig(apiKey: string): Promise<ServerPetConfig | null> {
  try {
    const response = await fetch(`${readServerUrl()}${API_PATH}`, {
      headers: { Authorization: `Bearer ${apiKey}` },
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    if (!response.ok) return null;
    const payload = await response.json();
    if (!payload || payload.code !== 0 || !payload.data || !payload.data.fields) return null;
    return payload.data as ServerPetConfig;
  } catch {
    return null;
  }
}

async function pushServerConfig(
  apiKey: string,
  fields: Partial<Record<SyncFieldName, { value: unknown; updated_at: number }>>,
): Promise<ServerPetConfig | null> {
  try {
    const response = await fetch(`${readServerUrl()}${API_PATH}`, {
      method: "PUT",
      headers: {
        Authorization: `Bearer ${apiKey}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ schema_version: 1, fields }),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    if (!response.ok) return null;
    const payload = await response.json();
    if (!payload || payload.code !== 0 || !payload.data || !payload.data.fields) return null;
    return payload.data as ServerPetConfig;
  } catch {
    return null;
  }
}

/** 逐字段合并：时间戳大者胜，等值时间戳以云端为准（保证两端收敛一致）。 */
export function mergeFields(local: PetConfig, server: ServerPetConfig): MergedPetConfig {
  const merged = {} as MergedPetConfig;
  for (const name of FIELD_NAMES) {
    const localField = local.fields[name];
    const serverField = server.fields?.[name];
    const localTs = localField?.updated_at ?? 0;
    const serverTs = serverField?.updated_at ?? 0;
    if (!serverField || localTs > serverTs) {
      merged[name] = {
        value: canonicalValue(name, localField?.value),
        updated_at: localTs,
      };
    } else {
      // 云端不存在 / 云端更新 / 等值时间戳 → 以云端为准
      merged[name] = {
        value: canonicalValue(name, serverField?.value),
        updated_at: serverTs,
      };
    }
  }
  return merged;
}

/** 从本地字段构建 apply_pet_config 的参数（camelCase → Rust snake_case）。 */
function applyArgs(fields: Partial<MergedPetConfig>) {
  return {
    petName: fields.pet_name ? { value: fields.pet_name.value as string, updated_at: fields.pet_name.updated_at } : null,
    wakeword: fields.wakeword
      ? { value: canonicalWakeword(fields.wakeword.value), updated_at: fields.wakeword.updated_at }
      : null,
    activeSkin: fields.active_skin ? { value: fields.active_skin.value as string, updated_at: fields.active_skin.updated_at } : null,
    personalization: fields.personalization ? { value: fields.personalization.value as string, updated_at: fields.personalization.updated_at } : null,
  };
}

/**
 * 执行一轮完整同步：拉取 → 合并 → 推送 → 应用。
 *
 * 幂等安全：任一端离线都不会覆盖另一端的本地配置；失败只影响本轮。
 * 调用点：桌宠启动/连接服务器后、设置页保存后、皮肤切换后，以及手动「同步」。
 */
export async function syncPetConfig(
  apiKey: string,
  options: PetSyncOptions = {},
): Promise<PetSyncSummary> {
  const summary: PetSyncSummary = { serverOnline: false, pulled: [], pushed: [], skipped: [] };
  if (!apiKey) return summary;

  let local: PetConfig;
  try {
    local = await call("get_pet_config");
  } catch (error) {
    console.warn(`[pet-config-sync] 读取本地配置失败: ${error}`);
    return summary;
  }

  const server = await fetchServerConfig(apiKey);
  if (!server) {
    // 服务器离线 / 未登录：保持本地现状，等下次连接再同步
    return summary;
  }
  summary.serverOnline = true;

  const merged = mergeFields(local, server);

  // 推送：合并结果比云端新（或云端缺失）的字段
  const toPush: Partial<Record<SyncFieldName, { value: unknown; updated_at: number }>> = {};
  for (const name of FIELD_NAMES) {
    const serverField = server.fields?.[name];
    const mergedField = merged[name];
    if (!serverField || mergedField.updated_at > serverField.updated_at) {
      toPush[name] = { value: mergedField.value, updated_at: mergedField.updated_at };
    }
  }
  if (Object.keys(toPush).length > 0) {
    const authoritative = await pushServerConfig(apiKey, toPush);
    if (authoritative) {
      summary.pushed.push(...(Object.keys(toPush) as SyncFieldName[]));
      // 用服务端合并后的权威结果继续做本地应用（服务端可能拒绝了部分字段）
      for (const name of FIELD_NAMES) {
        const field = authoritative.fields?.[name];
        if (field) {
          merged[name] = { value: canonicalValue(name, field.value), updated_at: field.updated_at };
        }
      }
    }
  }

  // 应用：合并结果比本机新（或本机缺失）的字段
  const toApply: Partial<MergedPetConfig> = {};
  for (const name of FIELD_NAMES) {
    const localField = local.fields[name];
    const mergedField = merged[name];
    const localTs = localField?.updated_at ?? 0;
    if (mergedField.updated_at > localTs || !sameValue(canonicalValue(name, localField?.value), mergedField.value)) {
      toApply[name] = mergedField;
    }
  }
  if (Object.keys(toApply).length > 0) {
    try {
      const result: PetApplyResult = await call("apply_pet_config", applyArgs(toApply));
      summary.pulled.push(...(result.applied as SyncFieldName[]));
      summary.skipped.push(...result.skipped);
    } catch (error) {
      console.warn(`[pet-config-sync] 应用云端配置失败: ${error}`);
    }
  }

  if (options.source) {
    console.info(
      `[pet-config-sync] (${options.source}) 已推送: ${summary.pushed.join(",") || "-"}; 已拉取: ${summary.pulled.join(",") || "-"}; 跳过: ${summary.skipped.length}`,
    );
  }
  return summary;
}
