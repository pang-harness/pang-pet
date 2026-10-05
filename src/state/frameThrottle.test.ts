/**
 * 帧节流单测（TAP-02）
 *
 * 调度器全部注入手动桩，因此本文件不依赖 requestAnimationFrame / DOM，
 * 可在 vitest 的 node 环境下运行。
 */

import { describe, expect, it } from "vitest";
import {
  createFrameThrottle,
  createTimedThrottle,
  type FrameScheduler,
} from "./frameThrottle";

/** 手动推进的调度器桩：记录待执行回调，由测试显式触发。 */
function manualScheduler() {
  const pending = new Map<number, () => void>();
  let nextHandle = 1;
  return {
    scheduler: {
      request(callback: () => void) {
        const handle = nextHandle++;
        pending.set(handle, callback);
        return handle;
      },
      cancel(handle: number) {
        pending.delete(handle);
      },
    } satisfies FrameScheduler,
    /** 执行当前待办回调（模拟一帧过去）。 */
    tick() {
      const callbacks = Array.from(pending.values());
      pending.clear();
      callbacks.forEach((callback) => callback());
    },
    get size() {
      return pending.size;
    },
  };
}

describe("createFrameThrottle", () => {
  it("同一帧内多次 schedule 只执行一次", () => {
    const { scheduler, tick } = manualScheduler();
    let runs = 0;
    const throttle = createFrameThrottle(() => { runs += 1; }, scheduler);

    throttle.schedule();
    throttle.schedule();
    throttle.schedule();
    expect(runs).toBe(0);

    tick();
    expect(runs).toBe(1);
  });

  it("帧结束后可再次调度", () => {
    const { scheduler, tick } = manualScheduler();
    let runs = 0;
    const throttle = createFrameThrottle(() => { runs += 1; }, scheduler);

    throttle.schedule();
    tick();
    throttle.schedule();
    tick();

    expect(runs).toBe(2);
  });

  it("flush 立即执行待办内容，不再等下一帧", () => {
    const { scheduler, tick, size } = manualScheduler();
    let runs = 0;
    const throttle = createFrameThrottle(() => { runs += 1; }, scheduler);

    throttle.schedule();
    throttle.flush();
    expect(runs).toBe(1);
    // 已被 flush 消费，待执行的帧回调应被撤销
    expect(size).toBe(0);

    tick();
    expect(runs).toBe(1);
  });

  it("无待办时 flush 是空操作", () => {
    const { scheduler } = manualScheduler();
    let runs = 0;
    createFrameThrottle(() => { runs += 1; }, scheduler).flush();
    expect(runs).toBe(0);
  });

  it("cancel 丢弃待办内容且不执行（卸载场景）", () => {
    const { scheduler, tick } = manualScheduler();
    let runs = 0;
    const throttle = createFrameThrottle(() => { runs += 1; }, scheduler);

    throttle.schedule();
    expect(throttle.pending).toBe(true);
    throttle.cancel();
    expect(throttle.pending).toBe(false);

    tick();
    expect(runs).toBe(0);
  });

  it("pending 反映是否有待执行内容", () => {
    const { scheduler, tick } = manualScheduler();
    const throttle = createFrameThrottle(() => {}, scheduler);
    expect(throttle.pending).toBe(false);
    throttle.schedule();
    expect(throttle.pending).toBe(true);
    tick();
    expect(throttle.pending).toBe(false);
  });
});

describe("createTimedThrottle", () => {
  /** 可手动推进的定时器桩。 */
  function manualTimers() {
    const pending = new Map<number, { fn: () => void; ms: number }>();
    let nextHandle = 1;
    return {
      setTimer(fn: () => void, ms: number) {
        const handle = nextHandle++;
        pending.set(handle, { fn, ms });
        return handle;
      },
      clearTimer(handle: unknown) {
        pending.delete(handle as number);
      },
      /** 推进指定毫秒，触发到期的定时器。 */
      advance(ms: number) {
        for (const [handle, entry] of Array.from(pending.entries())) {
          if (entry.ms <= ms) {
            pending.delete(handle);
            entry.fn();
          }
        }
      },
      get size() {
        return pending.size;
      },
    };
  }

  it("窗口内多次 push 只执行一次，且取最后一次的值", () => {
    const timers = manualTimers();
    const seen: string[] = [];
    const throttle = createTimedThrottle<string>(
      120,
      (value) => seen.push(value),
      timers.setTimer,
      timers.clearTimer,
    );

    throttle.push("你");
    throttle.push("你好");
    throttle.push("你好啊");
    expect(seen).toEqual([]);

    timers.advance(120);
    expect(seen).toEqual(["你好啊"]);
  });

  it("窗口结束后开启新窗口", () => {
    const timers = manualTimers();
    const seen: string[] = [];
    const throttle = createTimedThrottle<string>(
      120,
      (value) => seen.push(value),
      timers.setTimer,
      timers.clearTimer,
    );

    throttle.push("甲");
    timers.advance(120);
    throttle.push("乙");
    timers.advance(120);

    expect(seen).toEqual(["甲", "乙"]);
  });

  it("flush 立即送出暂存值（终态兜底，不丢最后一段）", () => {
    const timers = manualTimers();
    const seen: string[] = [];
    const throttle = createTimedThrottle<string>(
      120,
      (value) => seen.push(value),
      timers.setTimer,
      timers.clearTimer,
    );

    throttle.push("半句");
    throttle.flush();
    expect(seen).toEqual(["半句"]);

    timers.advance(120);
    expect(seen).toEqual(["半句"]);
  });

  it("cancel 丢弃暂存值", () => {
    const timers = manualTimers();
    const seen: string[] = [];
    const throttle = createTimedThrottle<string>(
      120,
      (value) => seen.push(value),
      timers.setTimer,
      timers.clearTimer,
    );

    throttle.push("丢弃");
    throttle.cancel();
    timers.advance(120);

    expect(seen).toEqual([]);
  });

  it("间隔非正时退化为不节流", () => {
    const timers = manualTimers();
    const seen: string[] = [];
    const throttle = createTimedThrottle<string>(
      0,
      (value) => seen.push(value),
      timers.setTimer,
      timers.clearTimer,
    );

    throttle.push("甲");
    throttle.push("乙");
    expect(seen).toEqual(["甲", "乙"]);
  });
});
