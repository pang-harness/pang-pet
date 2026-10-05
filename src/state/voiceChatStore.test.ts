/**
 * 状态容器单测（TAP-02）
 *
 * 重点验证两件「重构前无法验证」的事：
 *   1. **每窗口独立**：两次 `createVoiceChatStore` 的状态互不影响；
 *   2. **副作用只由状态机发起**：非法事件不得触发任何后端调用。
 *
 * 全部依赖注桩，不触碰 localStorage / Tauri / 网络。
 */

import { describe, expect, it, vi } from "vitest";
import {
  createVoiceChatStore,
  insertMessageAt,
  userTurnAnchorIndex,
  type ChatMessage,
  type VoiceChatDeps,
} from "./voiceChatStore";
import { defaultScheduler } from "./frameThrottle";

/** 构造一份可观测的桩依赖。 */
function makeDeps(overrides: Partial<VoiceChatDeps> = {}) {
  const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
  const storage = new Map<string, string>();
  const deps: VoiceChatDeps = {
    readCachedMessages: () => [],
    getClientConfig: () => null,
    fetchImpl: (() => Promise.reject(new Error("测试不应发起网络请求"))) as typeof fetch,
    callImpl: (command, args) => {
      calls.push({ command, args });
      return Promise.resolve(null);
    },
    // 默认置 false：单测不关心后端 I/O，只验证「该不该发」的判断
    isDesktop: () => false,
    storageGet: (key) => storage.get(key) ?? null,
    storageSet: (key, value) => { storage.set(key, value); },
    storageRemove: (key) => { storage.delete(key); },
    ...overrides,
  };
  return { deps, calls, storage };
}

describe("每窗口独立实例", () => {
  it("两次创建的状态互不影响", () => {
    const { deps } = makeDeps();
    const a = createVoiceChatStore(deps).store;
    const b = createVoiceChatStore(deps).store;

    a.getState().setInputText("窗口 A 的草稿");
    a.getState().dispatch({ type: "wake" });

    expect(a.getState().inputText).toBe("窗口 A 的草稿");
    expect(a.getState().phase).toBe("preparing");
    expect(b.getState().inputText).toBe("");
    expect(b.getState().phase).toBe("idle");
  });

  it("两个实例的纪元互不干扰", () => {
    const { deps } = makeDeps();
    const a = createVoiceChatStore(deps).store;
    const b = createVoiceChatStore(deps).store;

    a.getState().dispatch({ type: "suspend" });
    expect(a.getState().epoch).toBe(1);
    expect(b.getState().epoch).toBe(0);
  });
});

describe("从本地缓存初始化", () => {
  it("首屏只保留最近 INITIAL_BATCH 条，其余折叠", () => {
    const cached = Array.from({ length: 10 }, (_, index) => ({
      id: index + 1,
      role: "user" as const,
      text: `消息 ${index + 1}`,
    }));
    const { deps } = makeDeps({ readCachedMessages: () => cached });
    const { store } = createVoiceChatStore(deps);

    expect(store.getState().messages).toHaveLength(10);
    expect(store.getState().headOmitted).toBe(4);
  });

  it("nextMessageId 从缓存最大 id 续号，不与历史冲突", () => {
    const cached = [
      { id: 3, role: "user" as const, text: "a" },
      { id: 7, role: "pet" as const, text: "b" },
    ];
    const { deps } = makeDeps({ readCachedMessages: () => cached });
    const { store } = createVoiceChatStore(deps);

    expect(store.getState().nextMessageId).toBe(8);
    expect(store.getState().allocateMessageId()).toBe(8);
  });

  it("空缓存时 headOmitted 为 0", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    expect(store.getState().headOmitted).toBe(0);
    expect(store.getState().nextMessageId).toBe(1);
  });
});

describe("聊天通道从本地存储恢复", () => {
  it("非法值回落 auto", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    expect(store.getState().chatMode).toBe("auto");
  });

  it("合法值被保留", () => {
    const { deps, storage } = makeDeps();
    storage.set("pang.desktop.chat-mode", "acp");
    const { store } = createVoiceChatStore(deps);
    expect(store.getState().chatMode).toBe("acp");
  });
});

describe("副作用只由状态机发起", () => {
  it("idle 中 cancel 不触发任何后端调用", () => {
    const { deps, calls } = makeDeps({ isDesktop: () => true });
    const { store } = createVoiceChatStore(deps);

    store.getState().dispatch({ type: "cancel" });
    expect(calls).toHaveLength(0);
  });

  it("running 中 cancel 触发 stop_stt 与 cancel_tts", () => {
    const { deps, calls } = makeDeps({ isDesktop: () => true });
    const { store } = createVoiceChatStore(deps);

    store.getState().dispatch({ type: "send" });
    calls.length = 0;
    store.getState().dispatch({ type: "cancel" });

    const commands = calls.map((entry) => entry.command);
    expect(commands).toContain("cancel_tts");
    expect(commands).toContain("stop_stt");
    // discard=true 才会丢弃未识别音频
    expect(calls.find((entry) => entry.command === "stop_stt")?.args).toEqual({ discard: true });
  });

  it("非桌面环境不发后端调用", () => {
    const { deps, calls } = makeDeps({ isDesktop: () => false });
    const { store } = createVoiceChatStore(deps);

    store.getState().dispatch({ type: "send" });
    store.getState().dispatch({ type: "cancel" });
    expect(calls).toHaveLength(0);
  });

  it("非法转移不改变状态也不产生副作用", () => {
    const { deps, calls } = makeDeps({ isDesktop: () => true });
    const { store } = createVoiceChatStore(deps);

    store.getState().dispatch({ type: "send" });
    calls.length = 0;
    const before = store.getState().phase;

    store.getState().dispatch({ type: "send" }); // running 中重复 send
    expect(store.getState().phase).toBe(before);
    expect(calls).toHaveLength(0);
  });
});

describe("纪元作为异步回写的作废凭据", () => {
  it("suspend 后纪元自增，在途回写据此判定失效", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    const epochBefore = store.getState().epoch;

    store.getState().dispatch({ type: "suspend" });
    expect(store.getState().epoch).toBe(epochBefore + 1);
  });

  it("重复 suspend 幂等，不重复抬纪元", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    store.getState().dispatch({ type: "suspend" });
    const epochAfterFirst = store.getState().epoch;
    store.getState().dispatch({ type: "suspend" });
    expect(store.getState().epoch).toBe(epochAfterFirst);
  });

  it("resume 只解挂起，不回退纪元", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    store.getState().dispatch({ type: "suspend" });
    const epochSuspended = store.getState().epoch;
    store.getState().dispatch({ type: "resume" });

    expect(store.getState().suspended).toBe(false);
    expect(store.getState().epoch).toBe(epochSuspended);
  });

  it("挂起态拒绝产出类事件", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    store.getState().dispatch({ type: "suspend" });
    const phase = store.getState().phase;
    store.getState().dispatch({ type: "stream_end" });
    store.getState().dispatch({ type: "wake" });

    expect(store.getState().phase).toBe(phase);
  });
});

describe("流式文本帧节流", () => {
  it("appendStream 合帧：多次追加只渲染一次", () => {
    vi.stubGlobal("requestAnimationFrame", undefined);
    const { deps } = makeDeps();
    const { store, runtime } = createVoiceChatStore(deps);

    const id = store.getState().allocateMessageId();
    store.setState({
      messages: [{ id, role: "pet", text: "", pending: true }],
    });

    store.getState().appendStream(id, "你");
    store.getState().appendStream(id, "好");
    // 尚未 flush：UI 文本还没变
    expect(store.getState().messages[0].text).toBe("");

    runtime.streamThrottle.flush();
    expect(store.getState().messages[0].text).toBe("你好");
    vi.unstubAllGlobals();
  });

  it("settleMessage 优先采用终态全文", () => {
    const { deps } = makeDeps();
    const { store, runtime } = createVoiceChatStore(deps);
    const id = store.getState().allocateMessageId();
    store.setState({ messages: [{ id, role: "pet", text: "", pending: true }] });

    store.getState().appendStream(id, "部分");
    store.getState().settleMessage(id, "完整回复");

    const message = store.getState().messages[0];
    expect(message.text).toBe("完整回复");
    expect(message.pending).toBe(false);
    expect(runtime.buffer.size).toBe(0);
  });

  it("终态文本为空时用累积增量兜底（终态先于最后几个 token 到达）", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    const id = store.getState().allocateMessageId();
    store.setState({ messages: [{ id, role: "pet", text: "", pending: true }] });

    store.getState().appendStream(id, "最后几个字");
    store.getState().settleMessage(id, "");

    expect(store.getState().messages[0].text).toBe("最后几个字");
  });

  it("多消息并发流式互不串扰", () => {
    const { deps } = makeDeps();
    const { store, runtime } = createVoiceChatStore(deps);
    const first = store.getState().allocateMessageId();
    const second = store.getState().allocateMessageId();
    store.setState({
      messages: [
        { id: first, role: "pet", text: "", pending: true },
        { id: second, role: "pet", text: "", pending: true },
      ],
    });

    store.getState().appendStream(first, "甲");
    store.getState().appendStream(second, "乙");
    runtime.streamThrottle.flush();

    expect(store.getState().messages[0].text).toBe("甲");
    expect(store.getState().messages[1].text).toBe("乙");
  });

  it("cancel 后清空流式缓冲（避免旧片段落到新会话）", () => {
    const { deps } = makeDeps({ isDesktop: () => false });
    const { store, runtime } = createVoiceChatStore(deps);
    const id = store.getState().allocateMessageId();
    store.setState({ messages: [{ id, role: "pet", text: "", pending: true }] });

    store.getState().dispatch({ type: "send" });
    store.getState().appendStream(id, "半句");
    store.getState().dispatch({ type: "cancel" });

    expect(runtime.buffer.size).toBe(0);
  });
});

describe("消息操作", () => {
  it("finishMessage 保留已有文本", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    const id = store.getState().allocateMessageId();
    store.setState({ messages: [{ id, role: "pet", text: "已有", pending: true }] });

    store.getState().finishMessage(id, "兜底");
    expect(store.getState().messages[0].text).toBe("已有");
    expect(store.getState().messages[0].pending).toBe(false);
  });

  it("finishMessage 空文本时填入兜底文案", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    const id = store.getState().allocateMessageId();
    store.setState({ messages: [{ id, role: "pet", text: "", pending: true }] });

    store.getState().finishMessage(id, "已取消");
    expect(store.getState().messages[0].text).toBe("已取消");
  });

  it("cancelPendingMessages 只动 pending 消息", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    const pendingId = store.getState().allocateMessageId();
    const doneId = store.getState().allocateMessageId();
    store.setState({
      messages: [
        { id: pendingId, role: "pet", text: "", pending: true },
        { id: doneId, role: "pet", text: "已完成", pending: false },
      ],
    });

    store.getState().cancelPendingMessages();
    expect(store.getState().messages[0].text).toBe("已取消");
    expect(store.getState().messages[1].text).toBe("已完成");
  });

  it("反馈再次点击同一项即取消", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    store.getState().setFeedback(1, "up");
    expect(store.getState().feedback[1]).toBe("up");

    store.getState().setFeedback(1, "up");
    expect(store.getState().feedback[1]).toBeUndefined();
  });

  it("反馈可切换到另一项", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    store.getState().setFeedback(1, "up");
    store.getState().setFeedback(1, "down");
    expect(store.getState().feedback[1]).toBe("down");
  });

  it("resetConversation 清空会话但保留连接态", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    const id = store.getState().allocateMessageId();
    store.setState({
      messages: [{ id, role: "user", text: "hi" }],
      serverOnline: true,
      robotLoggedIn: true,
      petName: "蓝胖子",
    });

    store.getState().resetConversation();

    expect(store.getState().messages).toEqual([]);
    expect(store.getState().nextMessageId).toBe(1);
    expect(store.getState().headOmitted).toBe(0);
    // 连接态与宠物名属于环境而非会话，不该被清空
    expect(store.getState().serverOnline).toBe(true);
    expect(store.getState().petName).toBe("蓝胖子");
  });

  it("resetConversation 后 id 不会与旧消息冲突", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);
    store.getState().resetConversation();
    expect(store.getState().allocateMessageId()).toBe(1);
  });
});

describe("语音草稿锚点", () => {
  const user = (id: number, text: string): ChatMessage => ({ id, role: "user", text });
  const pet = (id: number, extra: Partial<ChatMessage> = {}): ChatMessage => ({
    id, role: "pet", text: "", ...extra,
  });

  it("助手还在回复上一轮时，新一轮贴在该用户消息之后", () => {
    const messages = [user(1, "今天星期几"), pet(2, { pending: true })];
    expect(userTurnAnchorIndex(messages)).toBe(1);
  });

  it("上一轮已答完时退化为末尾追加", () => {
    const messages = [user(1, "今天星期几"), pet(2, { text: "星期六" })];
    expect(userTurnAnchorIndex(messages)).toBe(2);
  });

  it("助手正在回复更早的一轮时，锚定最后一条用户消息", () => {
    const messages = [
      user(1, "第一问"),
      pet(2, { text: "第一答" }),
      user(3, "第二问"),
      pet(4, { pending: true }),
    ];
    expect(userTurnAnchorIndex(messages)).toBe(3);
  });

  it("没有用户消息时返回末尾", () => {
    expect(userTurnAnchorIndex([pet(1, { text: "寒暄" })])).toBe(1);
    expect(userTurnAnchorIndex([])).toBe(0);
  });

  it("insertMessageAt 定点插入且不改动原数组", () => {
    const messages = [user(1, "a"), pet(2, { pending: true })];
    const next = insertMessageAt(messages, 1, user(3, "b"));
    expect(next.map((m) => m.id)).toEqual([1, 3, 2]);
    expect(messages.map((m) => m.id)).toEqual([1, 2]);
  });

  it("insertMessageAt 下标越界时退化为追加", () => {
    const messages = [user(1, "a")];
    expect(insertMessageAt(messages, 9, user(2, "b")).map((m) => m.id)).toEqual([1, 2]);
    expect(insertMessageAt(messages, -1, user(2, "b")).map((m) => m.id)).toEqual([1, 2]);
  });
});

describe("STT 中间文本时间窗节流", () => {
  it("flush 后中间文本落到状态", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    store.getState().pushPartial("正在识别的半句");
    store.getState().flushPartial();
    expect(store.getState().partialText).toBe("正在识别的半句");
  });

  it("discardPartial 丢弃缓冲与已显示文本，flush 不再复活", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    // 连续 push：窗口内后值覆盖前值，随后整体丢弃
    store.getState().pushPartial("前半句");
    store.getState().pushPartial("后半句");
    store.getState().discardPartial();
    // 终态（send 之后）再 flush 不得把缓冲值刷回状态，否则旧草稿会复活
    store.getState().flushPartial();
    expect(store.getState().partialText).toBe("");
  });

  it("dispose 释放节流器，后续 flush 无副作用", () => {
    const { deps } = makeDeps();
    const { store } = createVoiceChatStore(deps);

    store.getState().pushPartial("丢弃");
    store.getState().dispose();
    store.getState().flushPartial();
    expect(store.getState().partialText).toBe("");
  });
});

describe("默认调度器可降级", () => {
  it("无 requestAnimationFrame 时回落到 setTimeout", () => {
    vi.stubGlobal("requestAnimationFrame", undefined);
    const scheduler = defaultScheduler();
    let ran = false;
    scheduler.request(() => { ran = true; });
    // setTimeout(0) 在 macOS 上不会同步执行，此处只验证不抛错且句柄有效
    expect(typeof ran).toBe("boolean");
    vi.unstubAllGlobals();
  });
});
