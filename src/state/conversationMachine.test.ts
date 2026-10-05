/**
 * 会话状态机单测（TAP-02）
 *
 * 状态机是 TAP-02 的核心产出，因此按「不变量」而非「逐个 case」来测：
 *   1. 非法转移必须原地不动（这是替代散落 if 的前提）；
 *   2. 表中每个键都必须被登记（新增事件忘写转移会立刻红）；
 *   3. cancel / suspend 必须自增纪元（这是异步回写作废的唯一依据）。
 */

import { describe, expect, it } from "vitest";
import {
  ALL_EVENT_TYPES,
  ALL_PHASES,
  canAccept,
  initialConversationState,
  isBusy,
  reduceConversation,
  type ConversationEvent,
  type ConversationEventType,
  type ConversationState,
} from "./conversationMachine";

/** 构造一个处于指定阶段的状态。 */
function stateAt(
  phase: ConversationState["phase"],
  overrides: Partial<ConversationState> = {},
): ConversationState {
  return { ...initialConversationState(), phase, ...overrides };
}

/** 造一个事件（speech 需带 text）。 */
function event(type: ConversationEventType, text = ""): ConversationEvent {
  return type === "speech" ? { type, text } : { type } as ConversationEvent;
}

describe("初始状态", () => {
  it("从 idle / epoch 0 / 未挂起开始", () => {
    const state = initialConversationState();
    expect(state.phase).toBe("idle");
    expect(state.epoch).toBe(0);
    expect(state.suspended).toBe(false);
    expect(state.streaming).toBe(false);
    expect(state.partialText).toBe("");
  });
});

describe("正常推进", () => {
  it("idle --wake--> preparing", () => {
    const { next } = reduceConversation(stateAt("idle"), { type: "wake" });
    expect(next.phase).toBe("preparing");
  });

  it("idle --send--> running 且进入流式", () => {
    const { next } = reduceConversation(stateAt("idle"), { type: "send" });
    expect(next.phase).toBe("running");
    expect(next.streaming).toBe(true);
  });

  it("preparing 收到有效语音后 send 进入 running 并清空中间文本", () => {
    const state = stateAt("preparing", { partialText: "你好" });
    const { next } = reduceConversation(state, { type: "send" });
    expect(next.phase).toBe("running");
    expect(next.partialText).toBe("");
  });

  it("running --stream_end--> idle 且结束流式", () => {
    const state = stateAt("running", { streaming: true });
    const { next } = reduceConversation(state, { type: "stream_end" });
    expect(next.phase).toBe("idle");
    expect(next.streaming).toBe(false);
  });

  it("running --failed--> idle", () => {
    const { next } = reduceConversation(stateAt("running"), { type: "failed" });
    expect(next.phase).toBe("idle");
  });
});

describe("STT 中间态", () => {
  it("speech 累积 partialText 但不改 phase", () => {
    const { next } = reduceConversation(stateAt("preparing"), event("speech", "你好"));
    expect(next.partialText).toBe("你好");
    expect(next.phase).toBe("preparing");
  });

  it("idle 收到 speech 补推进到 preparing（漏掉 wake 事件的兜底）", () => {
    const { next } = reduceConversation(stateAt("idle"), event("speech", "在吗"));
    expect(next.phase).toBe("preparing");
    expect(next.partialText).toBe("在吗");
  });

  it("speech_empty 从 preparing 退回 idle", () => {
    const state = stateAt("preparing", { partialText: "。" });
    const { next } = reduceConversation(state, { type: "speech_empty" });
    expect(next.phase).toBe("idle");
    expect(next.partialText).toBe("");
  });

  it("speech_empty 不改变纪元（没开始过回复）", () => {
    const state = stateAt("preparing", { epoch: 3 });
    const { next } = reduceConversation(state, { type: "speech_empty" });
    expect(next.epoch).toBe(3);
  });
});

describe("打断语义", () => {
  it("running 被新唤醒打断：回到 preparing 并取消 TTS", () => {
    const state = stateAt("running", { streaming: true });
    const { next, effects } = reduceConversation(state, { type: "wake" });
    expect(next.phase).toBe("preparing");
    expect(next.streaming).toBe(false);
    expect(effects).toContain("cancel_tts");
  });

  it("running 中 send 被拒绝（不打断语音轮次）", () => {
    const state = stateAt("running", { streaming: true });
    const { next } = reduceConversation(state, { type: "send" });
    expect(next).toBe(state);
  });

  it("cancel 自增纪元让在途异步作废", () => {
    const state = stateAt("running", { epoch: 7, streaming: true });
    const { next } = reduceConversation(state, { type: "cancel" });
    expect(next.epoch).toBe(8);
    expect(next.phase).toBe("idle");
  });

  it("cancel 触发停止 STT 与取消 TTS", () => {
    const { effects } = reduceConversation(stateAt("running"), { type: "cancel" });
    expect(effects).toContain("stop_stt");
    expect(effects).toContain("cancel_tts");
  });

  it("preparing 中 cancel 同样自增纪元", () => {
    const state = stateAt("preparing", { epoch: 2 });
    const { next } = reduceConversation(state, { type: "cancel" });
    expect(next.epoch).toBe(3);
  });

  it("idle 中 cancel 是空操作（不产生无谓副作用）", () => {
    const state = stateAt("idle");
    const { next, effects } = reduceConversation(state, { type: "cancel" });
    expect(next).toBe(state);
    expect(effects).toEqual([]);
  });
});

describe("挂起 / 恢复（关窗与清空）", () => {
  it("suspend 置挂起并自增纪元", () => {
    const state = stateAt("running", { epoch: 1, streaming: true });
    const { next, effects } = reduceConversation(state, { type: "suspend" });
    expect(next.suspended).toBe(true);
    expect(next.epoch).toBe(2);
    expect(next.streaming).toBe(false);
    expect(effects).toContain("cancel_tts");
  });

  it("挂起态拒绝除 resume 外的一切事件（防止旧请求回写）", () => {
    const suspended = stateAt("running", { suspended: true });
    for (const type of ALL_EVENT_TYPES) {
      if (type === "resume") continue;
      const { next } = reduceConversation(suspended, event(type));
      expect(next).toBe(suspended);
    }
  });

  it("挂起态下连 cancel 也不生效（已由 suspend 做过一次收尾）", () => {
    const suspended = stateAt("running", { suspended: true, epoch: 5 });
    const { next } = reduceConversation(suspended, { type: "cancel" });
    expect(next.epoch).toBe(5);
  });

  it("resume 解除挂起且不改动 phase", () => {
    const suspended = stateAt("running", { suspended: true });
    const { next } = reduceConversation(suspended, { type: "resume" });
    expect(next.suspended).toBe(false);
    expect(next.phase).toBe("running");
  });

  it("未挂起时 resume 是空操作", () => {
    const state = stateAt("idle");
    const { next } = reduceConversation(state, { type: "resume" });
    expect(next).toBe(state);
  });
});

describe("不变量：非法转移原地不动", () => {
  it("idle 阶段的 stream_end / failed / speech_empty 不改变状态", () => {
    for (const type of ["stream_end", "failed", "speech_empty"] as const) {
      const state = stateAt("idle");
      const { next, effects } = reduceConversation(state, { type });
      expect(next).toBe(state);
      expect(effects).toEqual([]);
    }
  });

  it("preparing 阶段的 stream_end 不改变状态", () => {
    const state = stateAt("preparing");
    const { next } = reduceConversation(state, { type: "stream_end" });
    expect(next).toBe(state);
  });

  it("转移表覆盖所有 (phase, suspended, event) 组合", () => {
    // 遍历全笛卡尔积：未登记的组合会退化为「原状态」，
    // 这里显式断言每个组合要么有定义、要么明确是刻意的不动点。
    const intentionalNoop = new Set([
      "idle|active|stream_end",
      "idle|active|failed",
      "idle|active|speech_empty",
      "idle|active|cancel",
      "idle|active|resume",
      "preparing|active|stream_end",
      "preparing|active|resume",
      "running|active|send",
      "running|active|resume",
    ]);
    for (const phase of ALL_PHASES) {
      for (const suspended of [false, true] as const) {
        for (const type of ALL_EVENT_TYPES) {
          const state = stateAt(phase, { suspended, epoch: 1 });
          const { next, effects } = reduceConversation(state, event(type));
          const moved = next !== state || effects.length > 0;
          const key = `${phase}|${suspended ? "suspended" : "active"}|${type}`;
          if (!moved) {
            expect(
              intentionalNoop.has(key) || suspended,
              `组合 ${key} 未登记转移，应显式列为不动点或补上转移`,
            ).toBe(true);
          }
        }
      }
    }
  });
});

describe("canAccept 供 UI 判按钮可用性", () => {
  it("running 中 send 不可接受", () => {
    expect(canAccept(stateAt("running"), { type: "send" })).toBe(false);
  });

  it("idle 中 send 可接受", () => {
    expect(canAccept(stateAt("idle"), { type: "send" })).toBe(true);
  });

  it("挂起态下 wake 不可接受", () => {
    expect(canAccept(stateAt("idle", { suspended: true }), { type: "wake" })).toBe(false);
  });
});

describe("isBusy", () => {
  it("preparing 与 running 都算忙，idle 不算", () => {
    expect(isBusy(stateAt("idle"))).toBe(false);
    expect(isBusy(stateAt("preparing"))).toBe(true);
    expect(isBusy(stateAt("running"))).toBe(true);
  });

  it("挂起态下不算忙（UI 不应显示忙碌态）", () => {
    expect(isBusy(stateAt("running", { suspended: true }))).toBe(false);
  });
});
