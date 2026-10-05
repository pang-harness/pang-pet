/**
 * 依赖与持久化单测（TAP-02）
 *
 * 覆盖 `parseCachedMessages` / `serializeMessages` / `createMessagePersister`：
 * 这三者原先内联在组件里，改坏时（缓存结构变更、pending 字段泄漏进磁盘）
 * 只能在真实使用中暴露。
 */

import { describe, expect, it, vi } from "vitest";
import {
  createMessagePersister,
  parseCachedMessages,
  serializeMessages,
  STORAGE_KEYS,
} from "./deps";

describe("parseCachedMessages", () => {
  it("空值返回空数组", () => {
    expect(parseCachedMessages(null)).toEqual([]);
    expect(parseCachedMessages("")).toEqual([]);
  });

  it("非法 JSON 不抛错", () => {
    expect(parseCachedMessages("{不是 json")).toEqual([]);
  });

  it("非数组返回空数组", () => {
    expect(parseCachedMessages('{"a":1}')).toEqual([]);
  });

  it("过滤掉结构不合法的元素", () => {
    const raw = JSON.stringify([
      { id: 1, role: "user", text: "合法" },
      { id: "2", role: "user", text: "id 不是数字" },
      { id: 3, role: "system", text: "角色非法" },
      { id: 4, role: "user" },
      { role: "user", text: "缺 id" },
      null,
      "字符串",
    ]);
    expect(parseCachedMessages(raw)).toEqual([{ id: 1, role: "user", text: "合法" }]);
  });

  it("保留可选字段", () => {
    const raw = JSON.stringify([
      { id: 1, role: "pet", text: "回复", createdAt: "2026-10-03T10:00:00.000Z" },
    ]);
    expect(parseCachedMessages(raw)[0].createdAt).toBe("2026-10-03T10:00:00.000Z");
  });
});

describe("serializeMessages", () => {
  it("剥离运行期字段 pending", () => {
    const payload = serializeMessages([
      { id: 1, role: "pet", text: "思考中", pending: true },
    ]);
    expect(JSON.parse(payload)[0].pending).toBeUndefined();
  });

  it("保留 acpData 等业务字段", () => {
    const payload = serializeMessages([
      { id: 1, role: "pet", text: "完成", acpData: { thought: "…", toolCalls: [], agent: "traecli" } },
    ]);
    expect(JSON.parse(payload)[0].acpData.agent).toBe("traecli");
  });
});

describe("createMessagePersister", () => {
  it("防抖窗口内多次 schedule 只写一次", () => {
    const write = vi.fn();
    const timers = new Map<number, () => void>();
    let handle = 0;
    const persister = createMessagePersister(
      write,
      (fn) => { handle += 1; timers.set(handle, fn); return handle; },
      (h) => { timers.delete(h as number); },
    );

    persister.schedule([{ id: 1, role: "user", text: "一" }]);
    persister.schedule([{ id: 1, role: "user", text: "一二" }]);
    persister.schedule([{ id: 1, role: "user", text: "一二三" }]);
    expect(write).not.toHaveBeenCalled();

    timers.get(handle)?.();
    expect(write).toHaveBeenCalledTimes(1);
    expect(JSON.parse(write.mock.calls[0][0] as string)[0].text).toBe("一二三");
  });

  it("flushNow 立即落盘（窗口卸载前兜底）", () => {
    const write = vi.fn();
    const timers = new Map<number, () => void>();
    let handle = 0;
    const persister = createMessagePersister(
      write,
      (fn) => { handle += 1; timers.set(handle, fn); return handle; },
      (h) => { timers.delete(h as number); },
    );

    persister.schedule([{ id: 1, role: "user", text: "最后一句" }]);
    persister.flushNow();

    expect(write).toHaveBeenCalledTimes(1);
    // 落盘后定时器应被撤销，不能再触发第二次写入
    expect(timers.size).toBe(0);
  });

  it("cancel 丢弃待写内容（清空记录时防旧任务写回）", () => {
    const write = vi.fn();
    const timers = new Map<number, () => void>();
    let handle = 0;
    const persister = createMessagePersister(
      write,
      (fn) => { handle += 1; timers.set(handle, fn); return handle; },
      (h) => { timers.delete(h as number); },
    );

    persister.schedule([{ id: 1, role: "user", text: "要被丢弃" }]);
    persister.cancel();
    const pending = Array.from(timers.values());
    pending.forEach((fn) => fn());

    expect(write).not.toHaveBeenCalled();
  });
});

describe("存储键名", () => {
  it("集中定义且与历史键名一致（改名会导致历史缓存失效）", () => {
    expect(STORAGE_KEYS.messages).toBe("pang.desktop.messages");
    expect(STORAGE_KEYS.apiKey).toBe("pang.desktop.api-key");
    expect(STORAGE_KEYS.clearedAt).toBe("pang.desktop.messages-cleared-at");
    expect(STORAGE_KEYS.chatMode).toBe("pang.desktop.chat-mode");
  });
});
