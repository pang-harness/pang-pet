import { describe, expect, it, vi } from "vitest";
import {
  clearReactionTimer,
  replaceReactionTimer,
  type TimerScheduler,
} from "./reactionTimer";

function createScheduler() {
  let nextHandle = 1;
  const callbacks = new Map<number, () => void>();
  const scheduler: TimerScheduler = {
    set: vi.fn((callback: () => void) => {
      const handle = nextHandle++;
      callbacks.set(handle, callback);
      return handle;
    }),
    clear: vi.fn((handle: number) => {
      callbacks.delete(handle);
    }),
  };
  return { callbacks, scheduler };
}

describe("reactionTimer", () => {
  it("新的 Reaction 会取消旧 timer，且只有新回调生效", () => {
    const timerRef = { current: null as number | null };
    const { callbacks, scheduler } = createScheduler();
    const oldCallback = vi.fn();
    const newCallback = vi.fn();

    replaceReactionTimer(timerRef, oldCallback, 1000, scheduler);
    const oldHandle = timerRef.current;
    replaceReactionTimer(timerRef, newCallback, 2000, scheduler);
    const newHandle = timerRef.current;

    expect(scheduler.clear).toHaveBeenCalledWith(oldHandle);
    expect(callbacks.has(oldHandle!)).toBe(false);
    callbacks.get(newHandle!)?.();
    expect(oldCallback).not.toHaveBeenCalled();
    expect(newCallback).toHaveBeenCalledOnce();
    expect(timerRef.current).toBeNull();
  });

  it("cleanup 会取消当前 timer 并清空引用", () => {
    const timerRef = { current: null as number | null };
    const { callbacks, scheduler } = createScheduler();

    replaceReactionTimer(timerRef, vi.fn(), 1000, scheduler);
    const handle = timerRef.current;
    clearReactionTimer(timerRef, scheduler);

    expect(scheduler.clear).toHaveBeenCalledWith(handle);
    expect(callbacks.has(handle!)).toBe(false);
    expect(timerRef.current).toBeNull();
  });
});
