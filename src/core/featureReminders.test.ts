import { afterEach, describe, expect, it, vi } from "vitest";
import {
  FEATURE_REMINDERS,
  MAX_SEEN_REMINDERS,
  SEEN_REMINDERS_KEY,
  markReminderSeen,
  nextUnseenReminder,
  readSeenReminderIds,
  resolveStorage,
  type FeatureReminder,
  type ReminderStorage,
} from "./featureReminders";

function fakeStorage(initial: Record<string, string> = {}): ReminderStorage & { dump: Record<string, string> } {
  const dump = { ...initial };
  return {
    dump,
    getItem: (key) => (key in dump ? dump[key]! : null),
    setItem: (key, value) => { dump[key] = value; },
    removeItem: (key) => { delete dump[key]; },
  };
}

const reminder = (id: string): FeatureReminder => ({ id, title: `标题 ${id}`, bullets: ["一条"] });

describe("更新亮点清单", () => {
  it("id 唯一且非空，标题与条目不为空", () => {
    const ids = FEATURE_REMINDERS.map((item) => item.id);
    expect(new Set(ids).size).toBe(ids.length);
    for (const item of FEATURE_REMINDERS) {
      expect(item.id).not.toBe("");
      expect(item.title.trim()).not.toBe("");
      expect(item.bullets.length).toBeGreaterThan(0);
      for (const bullet of item.bullets) expect(bullet.trim()).not.toBe("");
    }
  });

  it("按发布顺序挑第一条未读，全部读过返回 null", () => {
    const list = [reminder("a"), reminder("b"), reminder("c")];
    expect(nextUnseenReminder(list, [])?.id).toBe("a");
    expect(nextUnseenReminder(list, ["a"])?.id).toBe("b");
    expect(nextUnseenReminder(list, ["a", "c"])?.id).toBe("b");
    expect(nextUnseenReminder(list, ["a", "b", "c"])).toBeNull();
  });

  it("无关的已读 id 不影响挑选", () => {
    expect(nextUnseenReminder([reminder("a")], ["legacy-id"])?.id).toBe("a");
  });
});

describe("已读水位读写", () => {
  it("写入后再次读取到该 id，重复记录幂等", () => {
    const storage = fakeStorage();
    expect(markReminderSeen(storage, "a")).toEqual(["a"]);
    expect(markReminderSeen(storage, "a")).toEqual(["a"]);
    expect(readSeenReminderIds(storage)).toEqual(["a"]);
    expect(JSON.parse(storage.dump[SEEN_REMINDERS_KEY]!)).toEqual(["a"]);
  });

  it("超出上限时丢弃最旧的 id，保留最近的 N 条", () => {
    const storage = fakeStorage();
    for (let index = 0; index < MAX_SEEN_REMINDERS + 5; index += 1) {
      markReminderSeen(storage, `id-${index}`);
    }
    const seen = readSeenReminderIds(storage);
    expect(seen).toHaveLength(MAX_SEEN_REMINDERS);
    expect(seen).not.toContain("id-0");
    expect(seen[seen.length - 1]).toBe(`id-${MAX_SEEN_REMINDERS + 4}`);
  });

  it("内容损坏或类型不对时按未读过处理，不抛错", () => {
    expect(readSeenReminderIds(fakeStorage({ [SEEN_REMINDERS_KEY]: "{不是 JSON" }))).toEqual([]);
    expect(readSeenReminderIds(fakeStorage({ [SEEN_REMINDERS_KEY]: '{"a":1}' }))).toEqual([]);
    expect(readSeenReminderIds(fakeStorage({ [SEEN_REMINDERS_KEY]: '["a",1,null,""]' }))).toEqual(["a"]);
    expect(readSeenReminderIds(null)).toEqual([]);
  });

  it("存储不可写时不抛错，挑选仍然可用（下次再提示）", () => {
    const broken: ReminderStorage = {
      getItem: () => null,
      setItem: () => { throw new Error("QuotaExceededError"); },
    };
    expect(() => markReminderSeen(broken, "a")).not.toThrow();
    expect(readSeenReminderIds(broken)).toEqual([]);
    expect(nextUnseenReminder([reminder("a")], readSeenReminderIds(broken))?.id).toBe("a");
  });
});

describe("localStorage 可用性探测", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("可读写时返回该存储", () => {
    const storage = fakeStorage();
    vi.stubGlobal("localStorage", storage);
    expect(resolveStorage()).toBe(storage);
    // 探测键不残留
    expect(Object.keys(storage.dump)).toHaveLength(0);
  });

  it("隐私模式（写入抛错）时返回 null，由调用方降级为不记录", () => {
    vi.stubGlobal("localStorage", {
      getItem: () => null,
      setItem: () => { throw new Error("SecurityError"); },
      removeItem: () => {},
    });
    expect(resolveStorage()).toBeNull();
  });
});
