/**
 * useTypewriter — 打字机效果 Hook
 *
 * 对 pending 状态的 assistant 消息逐字显示，其余消息原样透传。
 * 使用 requestAnimationFrame 驱动，贴合显示器刷新率，字符按匀速披露。
 *
 * @param messages  原始消息列表
 * @param speed     打字速度（字符/秒），默认 30
 */
import { useEffect, useMemo, useRef, useState } from "react";
import type { ChatMessage } from "../state/voiceChatStore";

export function useTypewriter(
  messages: ChatMessage[],
  speed = 30,
): ChatMessage[] {
  const [tick, setTick] = useState(0);
  const rafRef = useRef(0);
  // 记录每条消息首次进入打字机状态的 tick 值，用于计算已披露字符数
  const startedRef = useRef<Map<number, number>>(new Map());

  const hasPending = useMemo(
    () =>
      messages.some(
        (m) => m.role === "pet" && m.pending && m.text.length > 0,
      ),
    [messages],
  );

  useEffect(() => {
    if (!hasPending) {
      setTick(0);
      startedRef.current.clear();
      return;
    }

    let last = performance.now();
    const interval = 1000 / speed;

    const loop = (now: number) => {
      const dt = now - last;
      if (dt >= interval) {
        // 对齐：将余量回拨，避免 dt 的累积误差导致打字越来越快/慢
        last = now - (dt % interval);
        setTick((t) => t + 1);
      }
      rafRef.current = requestAnimationFrame(loop);
    };

    rafRef.current = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(rafRef.current);
  }, [hasPending, speed]);

  return useMemo(() => {
    // 第一趟：为首次出现的 pending 消息记下起始 tick
    for (const msg of messages) {
      if (msg.role !== "pet" || !msg.pending || msg.text.length === 0) continue;
      if (!startedRef.current.has(msg.id)) {
        startedRef.current.set(msg.id, tick);
      }
    }

    return messages.map((msg) => {
      if (msg.role !== "pet" || !msg.pending) return msg;
      const start = startedRef.current.get(msg.id) ?? tick;
      const elapsed = tick - start;
      const displayLen = Math.min(elapsed + 1, msg.text.length);
      if (displayLen >= msg.text.length) return msg;
      return { ...msg, text: msg.text.slice(0, displayLen) };
    });
  }, [messages, tick, speed]);
}