/**
 * frameThrottle.ts — 通用帧节流（TAP-02）
 *
 * 高频事件（ACP token / SSE token / STT partial）到达频率可能远高于渲染帧率：
 * 一句话 30 个 token、SSE 一轮上百个事件，若每个事件都直接 `setState`，
 * React 会在一帧内被触发几十次重渲染，白板。
 *
 * 本模块把「同一帧内的多次调用合并成一次」抽成与 React 无关的通用件：
 *   - 调度器可注入（浏览器传 rAF，Node 测试传手动桩），因此可单测；
 *   - `flush()` 立即执行并清空待办，供终态（complete/cancel/error）兜底，
 *     避免最后几个片段滞留在缓冲里丢失；
 *   - `cancel()` 只丢弃不执行，供窗口卸载时调用，避免卸载后回调打到已销毁的 store。
 *
 * 迁移背景：`useAcpAgent.ts` 里原本有一份 rAF 合帧的私有实现，
 * 本模块是它的通用化版本（同一份「帧内合并」语义，多处共用）。
 */

/** 帧调度器：浏览器传 `requestAnimationFrame`，测试传手动桩。 */
export interface FrameScheduler {
  /** 安排一次回调，返回可取消的句柄。 */
  request(callback: () => void): number;
  /** 取消尚未执行的回调。 */
  cancel(handle: number): void;
}

/**
 * 默认调度器：优先 `requestAnimationFrame`（与浏览器绘制对齐），
 * 缺失时（Node/测试环境）回落到 `setTimeout(…, 0)`。
 */
export function defaultScheduler(): FrameScheduler {
  if (typeof requestAnimationFrame === "function") {
    return {
      request: (callback) => requestAnimationFrame(() => callback()),
      cancel: (handle) => cancelAnimationFrame(handle),
    };
  }
  return {
    request: (callback) => setTimeout(callback, 0) as unknown as number,
    cancel: (handle) => clearTimeout(handle),
  };
}

export interface FrameThrottle {
  /**
   * 安排一次节流执行。同一帧内多次调用只执行一次。
   * 已在等待中的帧不会因新调用而延后（不 defer，避免流式输出拖尾）。
   */
  schedule(): void;
  /** 立即执行待办内容并清空缓冲；无待办时是空操作。 */
  flush(): void;  /** 丢弃待办内容且不再执行（卸载时用，防止回调打到已销毁的 store）。 */
  cancel(): void;
  /** 当前是否有待执行内容。 */
  readonly pending: boolean;
}

/**
 * 创建一个帧节流器。`task` 会被合帧调用：同一帧内多次 `schedule()` 只跑一次。
 *
 * @param task  每帧至多执行一次的任务
 * @param scheduler 帧调度器；缺省用 `requestAnimationFrame`（不可用时回落 setTimeout）
 */
export function createFrameThrottle(
  task: () => void,
  scheduler: FrameScheduler = defaultScheduler(),
): FrameThrottle {
  let handle: number | null = null;

  const run = () => {
    handle = null;
    task();
  };

  return {
    schedule() {
      if (handle !== null) return;
      handle = scheduler.request(run);
    },
    flush() {
      // 无待办时不执行：flush 的语义是「把已缓冲的内容立刻消化掉」，
      // 若无缓冲就无事可做。终态路径常无条件调用 flush，不该因此空跑一次任务。
      if (handle === null) return;
      scheduler.cancel(handle);
      handle = null;
      task();
    },
    cancel() {
      if (handle !== null) {
        scheduler.cancel(handle);
        handle = null;
      }
    },
    get pending() {
      return handle !== null;
    },
  };
}

/**
 * 按时间窗节流（非帧对齐）：距上次执行不足 `intervalMs` 时丢弃本次调用，
 * 到达窗口后执行最后一次收到的值。用于「最终结果不节流、中间文本节流」
 * 这类语义（见 `VoiceChat` 的 STT partial：120ms 一次）。
 *
 * 与 `createFrameThrottle` 的区别：本件是「时间窗 + 取最后一次」，
 * 而帧节流是「一帧内合并、全部都要」。两者不能互相替代。
 */
export interface TimedThrottle<T> {
  /** 提交一个值：窗口未到则暂存（覆盖前值），窗口到了立即执行并执行暂存值。 */
  push(value: T): void;
  /** 立即执行暂存值（若有）并清空窗口。 */
  flush(): void;
  /** 丢弃暂存值与未到的时间窗。 */
  cancel(): void;
}

/** 定时器句柄的最小抽象：浏览器 number / Node Timeout 均可传入。 */
export type TimerHandle = unknown;

/**
 * 创建一个按时间窗节流器。
 *
 * @param intervalMs 最小执行间隔（毫秒）
 * @param emit 每次执行时拿到窗口内最后一个值
 * @param setTimer / clearTimer 定时器实现，测试可注入手动桩
 */
export function createTimedThrottle<T>(
  intervalMs: number,
  emit: (value: T) => void,
  setTimer: (fn: () => void, ms: number) => TimerHandle = (fn, ms) =>
    setTimeout(fn, ms) as unknown as TimerHandle,
  clearTimer: (handle: TimerHandle) => void = (handle) =>
    clearTimeout(handle as ReturnType<typeof setTimeout>),
): TimedThrottle<T> {
  let handle: TimerHandle | null = null;
  let buffered: { value: T } | null = null;

  const fire = (value: T) => {
    handle = null;
    emit(value);
  };

  return {
    push(value) {
      // 间隔非正：等价于不节流，直接执行
      if (intervalMs <= 0) {
        fire(value);
        return;
      }
      // 无论窗口是否已开，都要暂存本次值：
      // 首次 push 开启窗口时若不暂存，窗口结束就取不到任何值（丢首段）。
      buffered = { value };
      // 窗口已开启：只覆盖暂存值，等窗口结束时取最后一次
      if (handle !== null) return;
      handle = setTimer(() => {
        const next = buffered;
        buffered = null;
        if (next) fire(next.value);
      }, intervalMs);
    },
    flush() {
      if (handle !== null) {
        clearTimer(handle);
        handle = null;
      }
      const next = buffered;
      buffered = null;
      if (next) emit(next.value);
    },
    cancel() {
      if (handle !== null) {
        clearTimer(handle);
        handle = null;
      }
      buffered = null;
    },
  };
}
