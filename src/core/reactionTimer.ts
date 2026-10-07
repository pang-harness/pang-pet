export interface TimerRef {
  current: number | null;
}

export interface TimerScheduler {
  set(callback: () => void, delay: number): number;
  clear(handle: number): void;
}

const browserScheduler: TimerScheduler = {
  set: (callback, delay) => window.setTimeout(callback, delay),
  clear: (handle) => window.clearTimeout(handle),
};

/** 清理当前 Reaction 定时器，并同步重置引用。 */
export function clearReactionTimer(
  timerRef: TimerRef,
  scheduler: TimerScheduler = browserScheduler,
): void {
  if (timerRef.current == null) return;
  scheduler.clear(timerRef.current);
  timerRef.current = null;
}

/** 用新的 Reaction 定时器替换旧定时器，保证同一时间最多只有一个计时任务。 */
export function replaceReactionTimer(
  timerRef: TimerRef,
  callback: () => void,
  delay: number,
  scheduler: TimerScheduler = browserScheduler,
): void {
  clearReactionTimer(timerRef, scheduler);
  timerRef.current = scheduler.set(() => {
    timerRef.current = null;
    callback();
  }, delay);
}
