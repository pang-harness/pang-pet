import { afterEach, describe, expect, it, vi } from "vitest";
import {
  coalesceStream,
  createTauriEventStream,
  makeStreamId,
  parseSseBlocks,
  readSseStream,
  type EventSubscribe,
} from "./stream";

describe("makeStreamId", () => {
  it("生成稳定形态的唯一 id", () => {
    const a = makeStreamId();
    const b = makeStreamId();
    expect(a).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[0-9a-f]{4}-[0-9a-f]{12}$/);
    expect(a).not.toBe(b);
  });
});

describe("parseSseBlocks", () => {
  it("解析单块 message", () => {
    const records = parseSseBlocks("data: 你好");
    expect(records).toEqual([{ type: "message", data: "你好" }]);
  });

  it("解析 event 类型并拼接多行 data", () => {
    const records = parseSseBlocks("event: token\ndata: 好\ndata: 的");
    expect(records).toEqual([{ type: "token", data: "好的" }]);
  });

  it("空 data 块不产出记录，忘尾块不产生脏数据", () => {
    expect(parseSseBlocks("event: comment\ndata:")).toEqual([]);
  });
});

describe("readSseStream", () => {
  function streamFrom(text: string, chunks = [text]): ReadableStream<Uint8Array> {
    const encoder = new TextEncoder();
    return new ReadableStream({
      start(controller) {
        for (const chunk of chunks) controller.enqueue(encoder.encode(chunk));
        controller.close();
      },
    });
  }

  it("逐条产出事件并保持到达顺序", async () => {
    const body = streamFrom([
      "event: token\ndata: {\"content\":\"a\"}\r\n\r\n",
      "event: final_answer\ndata: {\"content\":\"完成\"}\r\n\r\n",
    ].join(""));
    const events: Array<{ type: string; data: unknown }> = [];
    for await (const event of readSseStream<Record<string, unknown>>(body)) {
      events.push({ type: event.type, data: event.data });
    }
    expect(events).toHaveLength(2);
    expect(events[0]).toEqual({ type: "token", data: { content: "a" } });
    expect(events[1]).toEqual({ type: "final_answer", data: { content: "完成" } });
  });

  it("跨 chunk 的块仍能正确拼接（边界残块缓存）", async () => {
    const joined = new ReadableStream<Uint8Array>({
      start(controller) {
        // 第一个 chunk 只带一半 event 头
        controller.enqueue(new TextEncoder().encode("event: to"));
        controller.enqueue(new TextEncoder().encode("ken\ndata: abc\r\n\r\n"));
        controller.close();
      },
    });
    const out: unknown[] = [];
    for await (const e of readSseStream<unknown>(joined)) out.push(e.data);
    expect(out).toEqual(["abc"]);
  });

  it("message 类型的 JSON 数据会解析为对象", async () => {
    const body = streamFrom('data: {"content":"默认事件"}\r\n\r\n');
    const out: unknown[] = [];
    for await (const e of readSseStream<unknown>(body)) out.push(e.data);
    expect(out).toEqual([{ content: "默认事件" }]);
  });

  it("message 类型的普通文本解析失败时保留字符串", async () => {
    const body = streamFrom("data: 原样文本\r\n\r\n");
    const out: unknown[] = [];
    for await (const e of readSseStream<unknown>(body)) out.push(e.data);
    expect(out).toEqual(["原样文本"]);
  });

  it("无响应内容时抛错", async () => {
    await expect(async () => {
      for await (const e of readSseStream(null)) void e;
    }).rejects.toThrow("回复流没有响应内容");
  });
});

describe("coalesceStream", () => {
  async function* seqEvents(n: number) {
    for (let i = 0; i < n; i++) {
      yield { streamId: "s", type: "token", seq: i, data: i };
    }
  }

  afterEach(() => {
    vi.useRealTimers();
  });

  it("不使用 seq 判断时间窗，即使序号跨度很大也会合并", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000);

    const events = seqEvents(3);
    const out: Array<{ type: string; seq: number; data: unknown }> = [];
    for await (const event of coalesceStream(events, 3)) {
      out.push({
        type: event.type,
        seq: event.seq,
        data: Array.isArray(event.data) ? event.data.length : event.data,
      });
    }

    expect(out).toEqual([{ type: "batch", seq: 0, data: 3 }]);
  });

  it("按真实到达时间跨窗 flush，尾批也产出", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000);

    async function* timedEvents() {
      yield { streamId: "s", type: "token", seq: 10, data: 10 };
      vi.advanceTimersByTime(2);
      yield { streamId: "s", type: "token", seq: 20, data: 20 };
      vi.advanceTimersByTime(2);
      yield { streamId: "s", type: "token", seq: 30, data: 30 };
    }

    const out: number[] = [];
    for await (const event of coalesceStream(timedEvents(), 3)) {
      out.push(Array.isArray(event.data) ? event.data.length : 1);
    }

    expect(out).toEqual([2, 1]);
  });
});

describe("createTauriEventStream", () => {
  function makeBus() {
    let handler: ((payload: unknown) => void) | null = null;
    let unlistenCalls = 0;
    const subscribe: EventSubscribe = (_event, h) => {
      handler = h;
      return Promise.resolve(() => {
        unlistenCalls++;
        handler = null;
      });
    };
    return {
      subscribe,
      emit: (payload: unknown) => handler?.(payload),
      get unlistenCalls() {
        return unlistenCalls;
      },
    };
  }

  it("包装事件总线的并发语义：先建订阅再 emit，abort 后停止并解除订阅", async () => {
    const bus = makeBus();
    const controller = new AbortController();
    const stream = createTauriEventStream<number>("acp:token", bus.subscribe, {
      signal: controller.signal,
    });

    // 第一次 next() 触发生成器体 → 建立订阅并进入等待；完成后再 emit 才能命中
    const pending = stream.next();
    await new Promise((r) => setTimeout(r, 10));
    bus.emit(1);

    const first = await pending;
    expect(first.value).toEqual({ streamId: expect.any(String), type: "event", seq: 0, data: 1 });

    // 队列缓冲后续事件：emit 后再由 next() 取走
    bus.emit(2);
    const second = await stream.next();
    expect(second.value?.data).toBe(2);

    controller.abort();
    // abort 唤醒等待，退出循环并触发 finally → 解除订阅
    const third = await stream.next();
    expect(third.done).toBe(true);
    expect(bus.unlistenCalls).toBeGreaterThan(0);
  });
});
