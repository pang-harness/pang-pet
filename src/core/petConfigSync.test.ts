import { describe, expect, it } from "vitest";
import { mergeFields, type MergedPetConfig } from "./petConfigSync";
import type { PetConfig } from "../shared/rpc";

/** 构造本地配置；wakeword 归一化前保留完整形状即可。 */
function localPetConfig(fields: Partial<Record<string, { value: unknown; updated_at: number }>>): PetConfig {
  const base: PetConfig = {
    schema_version: 1,
    updated_at: 0,
    fields: {
      pet_name: { value: "蓝胖子", updated_at: 0 },
      wakeword: { value: { phrase: "你好蓝胖子", score: 1.5, threshold: 0.35, user_id: "u1", updated_at: 0 }, updated_at: 0 },
      active_skin: { value: "default", updated_at: 0 },
      personalization: { value: "", updated_at: 0 },
    },
  };
  for (const [name, field] of Object.entries(fields)) {
    if (field) {
      (base.fields as Record<string, { value: unknown; updated_at: number }>)[name] = field;
    }
  }
  return base;
}

function serverConfig(fields: Record<string, { value: unknown; updated_at: number }>) {
  return { schema_version: 1, updated_at: 0, fields };
}

describe("mergeFields（谁新谁赢，等值以云端为准）", () => {
  it("新装桌宠（本地全 0 时间戳）→ 云端整体获胜", () => {
    const local = localPetConfig({});
    const server = serverConfig({
      pet_name: { value: "云端的名字", updated_at: 5_000 },
      wakeword: { value: { phrase: "云端唤醒", score: 1.5, threshold: 0.35 }, updated_at: 6_000 },
      active_skin: { value: "gpt-niang", updated_at: 7_000 },
      personalization: { value: "云端个性化", updated_at: 8_000 },
    });
    const merged = mergeFields(local, server);
    expect(merged.pet_name.value).toBe("云端的名字");
    expect(merged.pet_name.updated_at).toBe(5_000);
    expect((merged.wakeword.value as { phrase: string }).phrase).toBe("云端唤醒");
    expect(merged.active_skin.value).toBe("gpt-niang");
    expect(merged.personalization.value).toBe("云端个性化");
  });

  it("本地刚改（时间戳更新）→ 本地获胜并推送到云端", () => {
    const local = localPetConfig({
      pet_name: { value: "本地的名字", updated_at: 9_000 },
    });
    const server = serverConfig({
      pet_name: { value: "旧名字", updated_at: 5_000 },
      wakeword: { value: { phrase: "云端唤醒", score: 1.5, threshold: 0.35 }, updated_at: 6_000 },
      active_skin: { value: "default", updated_at: 0 },
      personalization: { value: "", updated_at: 0 },
    });
    const merged = mergeFields(local, server);
    expect(merged.pet_name.value).toBe("本地的名字");
    expect(merged.pet_name.updated_at).toBe(9_000);
    // 未变化的字段不受影响
    expect(merged.active_skin.value).toBe("default");
  });

  it("双方都改过但本地更新 → 本地获胜", () => {
    const local = localPetConfig({
      personalization: { value: "本地的版本", updated_at: 9_000 },
    });
    const server = serverConfig({
      personalization: { value: "云端的版本", updated_at: 6_000 },
    });
    const merged = mergeFields(local, server);
    expect(merged.personalization.value).toBe("本地的版本");
  });

  it("双方都改过但云端更新 → 云端获胜", () => {
    const local = localPetConfig({
      personalization: { value: "本地的版本", updated_at: 6_000 },
    });
    const server = serverConfig({
      personalization: { value: "云端的版本", updated_at: 9_000 },
    });
    const merged = mergeFields(local, server);
    expect(merged.personalization.value).toBe("云端的版本");
  });

  it("等值时间戳冲突 → 以云端为准（两端收敛到同一份）", () => {
    const local = localPetConfig({
      pet_name: { value: "本地的名字", updated_at: 5_000 },
    });
    const server = serverConfig({
      pet_name: { value: "云端的名字", updated_at: 5_000 },
    });
    const merged = mergeFields(local, server);
    expect(merged.pet_name.value).toBe("云端的名字");
    expect(merged.pet_name.updated_at).toBe(5_000);
  });

  it("云端缺字段（老版本服务端）→ 保留本地", () => {
    const local = localPetConfig({
      personalization: { value: "本地有个性化", updated_at: 4_000 },
    });
    const server = serverConfig({ pet_name: { value: "云端名", updated_at: 3_000 } });
    const merged = mergeFields(local, server);
    expect(merged.personalization.value).toBe("本地有个性化");
    expect(merged.pet_name.value).toBe("云端名");
  });

  it("唤醒词忽略 user_id/updated_at 等本地附加字段后再比较", () => {
    const local = localPetConfig({
      wakeword: { value: { phrase: "小小蓝", score: 1.2, threshold: 0.3, user_id: "u1", updated_at: 5_000 }, updated_at: 5_000 },
    });
    const server = serverConfig({
      wakeword: { value: { phrase: "小小蓝", score: 1.2, threshold: 0.3 }, updated_at: 5_000 },
    });
    const merged: MergedPetConfig = mergeFields(local, server);
    // 等值时间戳 → 云端；云端值只有 phrase/score/threshold，但语义相同
    expect((merged.wakeword.value as { phrase: string }).phrase).toBe("小小蓝");
  });
});
