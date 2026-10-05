/**
 * stream.ts — 流式 RPC Transport 抽象（P1-4 / TAP-01）
 *
 * 目标：把「流式数据消费」从两处硬编码里抽出来，统一成
 *   `AsyncGenerator + AbortSignal + 字符串 streamId` 的同一接口，双实现：
 *   1. `readSseStream`：把 fetch 返回的 HTTP SSE（`text/event-stream`）解析为事件流；
 *   2. `createTauriEventStream`：把 Tauri 事件总线（`on()`）包装成同一事件流。
 *
 * 约定：
 *   - 统一产出 `StreamEvent<T>`，含 `streamId` / `type` / `seq` / `data`；
 *   - 任意实现都支持 `AbortSignal`（外部取消）与事件压缩
 *     （`coalesceMs`，把同一时间窗内的多条事件合并为一条 `type:"batch"`）；
 *   - 纯前端模块，不直接 `import` Tauri API，事件源由调用方注入，便于单测。
 */

/** 事件流单条事件（解析后统一形态）。 */
export interface StreamEvent<T> {
  /** 一次流式会话的标识，用于区分多路并发流。 */
  streamId: string;
  /** 事件类型（SSE 的 `event:` 字段，缺省为 "message"）。 */
  type: string;
  /** 会话内递增序号，用于去重/排序/压缩判断。 */
  seq: number;
  /** 事件内容。 */
  data: T;
}

/** 压缩后的批量事件：`data` 为多条子事件数组。 */
export interface BatchStreamEvent<T> extends Omit<StreamEvent<unknown>, "data"> {
  type: "batch";
  data: StreamEvent<T>[];
}

/** 流式消费通用选项。 */
export interface StreamOptions {
  /** 指定的会话 id；缺省自动生成。 */
  streamId?: string;
  /** 外部取消信号：trigger 或 abort 后立即停止迭代。 */
  signal?: AbortSignal;
}

/**
 * 把一段已解析的事件序列按时间窗压缩为「批量」事件。
 * 每个时间窗内到达的多条事件合并为一条 `type:"batch"` 事件（`data` 为子事件数组）；
 * 超过一个窗的已产出窗口立即返回。纯函数，便于单测。
 *
 * @param events 已按到达顺序排好的事件序列
 * @param windowMs 时间窗（毫秒）
 */
export async function* coalesceStream<T>(
  events: AsyncGenerator<StreamEvent<T>, void, unknown>,
  windowMs: number,
): AsyncGenerator<StreamEvent<T> | BatchStreamEvent<T>, void, unknown> {
  let batch: StreamEvent<T>[] = [];
  let windowStart = 0;
  const flush = (): BatchStreamEvent<T> | null => {
    if (batch.length === 0) return null;
    const first = batch[0];
    const batchEvent: BatchStreamEvent<T> = {
      streamId: first.streamId,
      type: "batch",
      seq: first.seq,
      data: batch,
    };
    batch = [];
    return batchEvent;
  };

  for await (const event of events) {
    const now = Date.now();
    if (batch.length === 0) {
      windowStart = now;
      batch.push(event);
      continue;
    }
    if (now - windowStart < windowMs) {
      batch.push(event);
      continue;
    }
    const flushed = flush();
    if (flushed) yield flushed;
    windowStart = now;
    batch.push(event);
  }
  const tail = flush();
  if (tail) yield tail;
}

/** 生成一次流式会话的稳定标识（UUID v4 形态，弱随机即可，回避 crypto 方差）。 */
export function makeStreamId(): string {
  return "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, (c) => {
    const r = Math.floor(Math.random() * 16);
    return (c === "x" ? r : (r & 0x3) | 0x8).toString(16);
  });
}

/** 已解析的一条 SSE 记录（块内首个 `event:` 与拼接的 `data:`）。 */
export interface SseRecord {
  type: string;
  data: string;
}

/**
 * 把一段 SSE 文本切分成若干条记录。兼容 `\r\n` 与 `\n` 双换行分隔，
 * 多行 `data:` 拼接；`data:` 为空时不产出记录。纯函数，便于单测。
 */
export function parseSseBlocks(text: string): SseRecord[] {
  const records: SseRecord[] = [];
  for (const block of text.split(/\r?\n\r?\n/)) {
    if (!block) continue;
    let type = "message";
    let dataText = "";
    for (const line of block.split(/\r?\n/)) {
      if (line.startsWith("event:")) type = line.slice(6).trim();
      else if (line.startsWith("data:")) dataText += line.slice(5).trim();
    }
    if (dataText) records.push({ type, data: dataText });
  }
  return records;
}

/**
 * 从 fetch 的 `Response.body` 流中逐块解析 SSE 并逐条产出事件。
 * - 响应非 2xx 直接抛错；
 * - `signal` abort 时停止读取（由调用方决定是否抛 AbortError）；
 * - 事件压缩请用 [`coalesceStream`] 组合，本函数只负责逐条产出。
 */
export async function* readSseStream<T = unknown>(
  body: ReadableStream<Uint8Array> | null | undefined,
  options: StreamOptions = {},
): AsyncGenerator<StreamEvent<T>, void, unknown> {
  if (!body) throw new Error("回复流没有响应内容");
  const streamId = options.streamId ?? makeStreamId();
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  let seq = 0;

  const produce = <T>(type: string, data: T): StreamEvent<T> => ({ streamId, type, seq: seq++, data });

  while (true) {
    if (options.signal?.aborted) break;
    const { done, value } = await reader.read();
    buffer += decoder.decode(value, { stream: !done });
    const blocks = buffer.split(/\r?\n\r?\n/);
    buffer = blocks.pop() || "";
    for (const block of blocks) {
      for (const record of parseSseBlocks(block)) yield recordToProd(record);
    }
    if (done) {
      if (buffer.trim()) {
        for (const record of parseSseBlocks(buffer)) yield recordToProd(record);
      }
      return;
    }
  }

  function recordToProd(record: SseRecord): StreamEvent<T> {
    let data: T = record.data as unknown as T;
    try {
      // SSE 的默认 message 类型同样可能承载 JSON，所有事件统一尝试解析。
      data = JSON.parse(record.data) as T;
    } catch {
      // 保留普通文本事件的兼容性，解析失败时继续返回原字符串。
    }
    return produce(record.type, data);
  }
}

/** 事件订阅的注入形态（把 Tauri `on()` 或任意事件总线适配进来，便于单测）。 */
export type EventSubscribe = (
  event: string,
  handler: (payload: unknown) => void,
) => Promise<() => void>;

/**
 * 把事件总线（默认注入 Tauri `on()`）包装为 与 `readSseStream` 一致的
 * `AsyncGenerator<StreamEvent<T>>`。同一接口、第二实现。
 *
 * - 每条事件产出 `type:"event"`，`data` 为原始 payload；
 * - `signal` abort 或迭代结束时自动取消订阅；
 * - 典型用法（在 Tauri 侧）：
 *   `createTauriEventStream("acp:token", (ev, h) => on(ev, (p) => h(p)), { signal })`。
 */
export async function* createTauriEventStream<T>(
  event: string,
  subscribe: EventSubscribe,
  options: StreamOptions = {},
): AsyncGenerator<StreamEvent<T>, void, unknown> {
  const streamId = options.streamId ?? makeStreamId();
  let seq = 0;
  let resolveNext: ((value?: unknown) => void) | null = null;
  const queue: T[] = [];
  const signal = options.signal;

  // 采集：把事件源 payload 推入队列，唤醒等待的迭代器
  const onEvent = (payload: unknown) => {
    queue.push(payload as T);
    if (resolveNext) {
      const resolve = resolveNext;
      resolveNext = null;
      resolve();
    }
  };

  // abort 时唤醒正在等待的迭代器，让它本圈退出并触发 finally 解除订阅
  const onAbort = () => {
    if (resolveNext) {
      const resolve = resolveNext;
      resolveNext = null;
      resolve();
    }
  };
  signal?.addEventListener("abort", onAbort);

  try {
    const unlisten = await subscribe(event, onEvent);
    try {
      while (true) {
        if (signal?.aborted) break;
        if (queue.length === 0) {
          await new Promise((r) => {
            if (signal?.aborted) return r(undefined);
            resolveNext = r as () => void;
          });
          if (signal?.aborted) break;
          continue;
        }
        const next = queue.shift() as T;
        yield { streamId, type: "event", seq: seq++, data: next };
      }
    } finally {
      signal?.removeEventListener("abort", onAbort);
      unlisten();
    }
  } catch (error) {
    // 订阅失败（如启动前注销），视为流已结束而非抛错污染调用方
    if (signal?.aborted) return;
    throw error;
  }
}
