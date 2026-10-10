/**
 * useAcpAgent — 桌宠直连 ACP Agent Hook
 *
 * 封装 Tauri command invoke + event listen，提供 React 友好的接口：
 *   - run(task, cwd?)    → 发起 ACP 任务，流式返回事件
 *   - cancel(runId)      → 取消正在运行的任务
 *   - checkAgent()       → 检测 traecli/traex 是否可用
 *
 * 流式事件类型对应后端 AcpEvent：
 *   acp:token, acp:thought, acp:tool-call, acp:tool-call-update,
 *   acp:plan, acp:permission, acp:file-write, acp:usage,
 *   acp:final, acp:error, acp:cancelled
 */

import { useCallback, useEffect, useRef, useState } from "react";
import {
  call,
  on,
  type AcpCancelledEvent,
  type AcpErrorEvent,
  type AcpFinalEvent,
  type AcpPermissionRequestEvent,
  type AcpPlanEntry,
  type AcpPlanEvent,
  type AcpTokenEvent,
  type AcpToolCallEvent,
  type AcpToolCallRecord,
  type AcpToolCallUpdateEvent,
  type RpcEvent,
  type RpcEventPayload,
} from "../shared/rpc";

// ── 事件数据类型 ──────────────────────────────────────────────────
// 统一由 shared/rpc 定义，这里原样再导出，保持既有引用方不受影响。

export type {
  AcpCancelledEvent,
  AcpErrorEvent,
  AcpFinalEvent,
  AcpPermissionRequestEvent,
  AcpPlanEntry,
  AcpPlanEvent,
  AcpTokenEvent,
  AcpToolCallEvent,
  AcpToolCallRecord,
  AcpToolCallUpdateEvent,
};

// ── 运行状态 ──────────────────────────────────────────────────────

export type AcpRunStatus =
  | "idle"
  | "initializing"
  | "running"
  | "complete"
  | "error"
  | "cancelled";

export interface AcpRun {
  runId: number;
  task: string;
  status: AcpRunStatus;
  text: string;
  thought: string;
  toolCalls: Map<string, AcpToolCallRecord>;
  plan: AcpPlanEntry[];
  stopReason: string;
  agent: string;
  cwd: string;
  error: string;
  /** 待用户决策的权限请求；null 表示无。 */
  permissionRequest: AcpPermissionRequestEvent | null;
}

export interface UseAcpAgentReturn {
  /** 当前运行中的 run */
  currentRun: AcpRun | null;
  /** traecli 是否可用 */
  agentAvailable: boolean | null;
  /** 发起 ACP 任务 */
  run: (task: string, cwd?: string) => Promise<number>;
  /** 取消当前任务 */
  cancel: (runId: number) => Promise<void>;
  /** 回传用户对某个权限请求的决策；optionId 为空表示拒绝/取消。 */
  respondPermission: (
    requestId: string | number,
    optionId?: string | null,
  ) => Promise<void>;
  /** 重置 run 状态回 idle */
  reset: () => void;
}

// ── Hook ─────────────────────────────────────────────────────────

export function useAcpAgent(): UseAcpAgentReturn {
  const [currentRun, setCurrentRun] = useState<AcpRun | null>(null);
  const [agentAvailable, setAgentAvailable] = useState<boolean | null>(null);
  const currentRunRef = useRef<AcpRun | null>(null);
  const runGenerationRef = useRef(0);

  // ── 流式合帧 ────────────────────────────────────────────────
  // token/thought 到达频率可能高达每帧数十次。先把增量缓冲进 ref，
  // 用 requestAnimationFrame 合并到下一帧一次性刷入 state，
  // 把「每个 token 一次 setCurrentRun → 组件再 setMessages」的渲染风暴
  // 压到每帧最多一次。
  const pendingPatchRef = useRef<{ text: string; thought: string }>({
    text: "",
    thought: "",
  });
  const rafRef = useRef<number | null>(null);
  /** 早于 currentRun 建立的 started 事件（竞态兜底），run() 建立后补状态 */
  const orphanStartedRunIdRef = useRef<number | null>(null);

  // 同步 ref，确保 listener 中能读到最新 state
  useEffect(() => {
    currentRunRef.current = currentRun;
  }, [currentRun]);

  /** 立即把缓冲增量刷入 state；终态前必须调用，保证最后几个片段不丢 */
  const flushNow = useCallback(() => {
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
    const patch = pendingPatchRef.current;
    if (patch.text === "" && patch.thought === "") return;
    const { text, thought } = patch;
    pendingPatchRef.current = { text: "", thought: "" };
    setCurrentRun((prev) => {
      if (!prev) return prev;
      return {
        ...prev,
        text: prev.text + text,
        thought: prev.thought + thought,
        status: "running",
      };
    });
  }, []);

  /** 调度下一帧 flush；同一帧内的多个增量只产生一次 state 更新 */
  const scheduleFlush = useCallback(() => {
    if (rafRef.current !== null) return;
    rafRef.current = requestAnimationFrame(() => {
      rafRef.current = null;
      flushNow();
    });
  }, [flushNow]);

  // 卸载时取消尚未执行的帧回调，避免卸载后 setState
  useEffect(
    () => () => {
      if (rafRef.current !== null) cancelAnimationFrame(rafRef.current);
    },
    [],
  );

  // 检测 traecli 是否可用；失败要在控制台留痕，否则离线场景发送按钮
  // 被禁用时无任何线索（auto 模式下按钮可用性完全取决于此项）。
  useEffect(() => {
    call("acp_check_agent")
      .then((available) => {
        if (!available) console.warn("[ACP] 本机助手未检测到（traecli/traex）");
        setAgentAvailable(available);
      })
      .catch((error) => {
        console.error("[ACP] acp_check_agent 调用失败:", error);
        setAgentAvailable(false);
      });
  }, []);

  // 注册全局事件监听
  useEffect(() => {
    const unlisteners: (() => void)[] = [];
    let disposed = false;

    /** 逐个注册；注册期间组件已卸载则立即解绑，不进入 unlisteners。 */
    const add = async <E extends RpcEvent>(
      event: E,
      handler: (payload: RpcEventPayload<E>) => void,
    ) => {
      const unlisten = await on(event, handler);
      if (disposed) {
        unlisten();
        return;
      }
      unlisteners.push(unlisten);
    };

    const register = async () => {
      await add("acp:started", (payload) => {
        const { run_id } = payload;
        setCurrentRun((prev) => {
          if (!prev) {
            // run() 的 setCurrentRun 尚未执行：先记下来，建立后补成 running
            orphanStartedRunIdRef.current = run_id;
            return prev;
          }
          if (prev.runId !== run_id) return prev;
          return { ...prev, status: "running" };
        });
      });
      await add("acp:token", (payload) => {
        const { run_id, text } = payload;
        // 用 ref 判断归属：不属于当前 run（旧任务迟到事件）直接忽略，不进缓冲
        if (currentRunRef.current?.runId !== run_id) return;
        pendingPatchRef.current.text += text;
        scheduleFlush();
      });
      await add("acp:thought", (payload) => {
        const { run_id, text } = payload;
        if (currentRunRef.current?.runId !== run_id) return;
        pendingPatchRef.current.thought += text;
        scheduleFlush();
      });
      await add("acp:tool-call", (payload) => {
        const { run_id, ...tool } = payload;
        setCurrentRun((prev) => {
          if (!prev || prev.runId !== run_id) return prev;
          const next = new Map(prev.toolCalls);
          next.set(tool.id, {
            id: tool.id,
            title: tool.title,
            kind: tool.kind,
            status: tool.status,
            raw_input: tool.raw_input ?? "",
          });
          return { ...prev, toolCalls: next, status: "running" };
        });
      });
      await add("acp:tool-call-update", (payload) => {
        const { run_id, ...update } = payload;
        setCurrentRun((prev) => {
          if (!prev || prev.runId !== run_id) return prev;
          const next = new Map(prev.toolCalls);
          const existing = next.get(update.id);
          if (existing) {
            // 增量更新可能只带 status 或只带 content，空值不覆盖已有内容。
            next.set(update.id, {
              ...existing,
              title: update.title || existing.title,
              status: update.status || existing.status,
              content: update.content || existing.content,
              raw_input: update.raw_input || existing.raw_input,
            });
          }
          return { ...prev, toolCalls: next };
        });
      });
      await add("acp:plan", (payload) => {
        const { run_id, entries } = payload;
        setCurrentRun((prev) => {
          if (!prev || prev.runId !== run_id) return prev;
          return { ...prev, plan: entries, status: "running" };
        });
      });
      await add("acp:final", (payload) => {
        // 终态前先把未刷帧的增量落地（虽然后端 Final 带全文，这里保证状态连续）
        flushNow();
        const { run_id, text, thought, stop_reason, agent, cwd, tool_calls } = payload;
        setCurrentRun((prev) => {
          if (!prev || prev.runId !== run_id) return prev;
          const finalCalls = new Map<string, AcpToolCallRecord>();
          for (const tc of tool_calls) {
            finalCalls.set(tc.id, tc);
          }
          return {
            ...prev,
            text: text || prev.text,
            thought: thought || prev.thought,
            stopReason: stop_reason,
            agent,
            cwd,
            toolCalls: finalCalls,
            status: "complete",
          };
        });
      });
      await add("acp:error", (payload) => {
        // 取消前先落最后增量，避免已生成的片段随错误丢失
        flushNow();
        const { run_id, message } = payload;
        setCurrentRun((prev) => {
          if (!prev || prev.runId !== run_id) return prev;
          return { ...prev, error: message, status: "error" };
        });
      });
      await add("acp:cancelled", (payload) => {
        flushNow();
        const { run_id } = payload;
        setCurrentRun((prev) => {
          if (!prev || prev.runId !== run_id) return prev;
          return { ...prev, status: "cancelled", permissionRequest: null };
        });
      });
      await add("acp:permission", (payload) => {
        const { run_id } = payload;
        setCurrentRun((prev) => {
          if (!prev || prev.runId !== run_id) return prev;
          // 新请求覆盖旧的未决请求，状态保持 running
          return { ...prev, permissionRequest: payload };
        });
      });
    };

    register().catch(console.error);

    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
    // flushNow / scheduleFlush 均为稳定引用（useCallback 空依赖），不会导致重复注册
  }, [flushNow, scheduleFlush]);

  const run = useCallback(async (task: string, cwd?: string): Promise<number> => {
    const generation = ++runGenerationRef.current;
    const runId = await call("acp_run", { task, cwd: cwd ?? null });
    // 清空/关窗可能发生在 acp_run 返回前，迟到的启动结果不能恢复旧任务。
    if (generation !== runGenerationRef.current) {
      await call("acp_cancel", { runId });
      throw new Error("ACP 任务已取消");
    }
    // started 若在 invoke 返回前已到达，新 run 直接以 running 起步
    const startedEarly = orphanStartedRunIdRef.current === runId;
    orphanStartedRunIdRef.current = null;
    const newRun: AcpRun = {
      runId,
      task,
      status: startedEarly ? "running" : "initializing",
      text: "",
      thought: "",
      toolCalls: new Map(),
      plan: [],
      stopReason: "",
      agent: "",
      cwd: cwd || "",
      error: "",
      permissionRequest: null,
    };
    setCurrentRun(newRun);
    currentRunRef.current = newRun;
    return runId;
  }, []);

  const cancel = useCallback(async (runId: number) => {
    await call("acp_cancel", { runId });
  }, []);

  const respondPermission = useCallback(
    async (requestId: string | number, optionId?: string | null) => {
      let dismissedRequest: AcpPermissionRequestEvent | null = null;
      let dismissedRunId: number | null = null;
      // 回传决策后本地立即收起确认弹窗；若 Agent 再发新请求会重新弹出。
      setCurrentRun((prev) => {
        if (!prev) return prev;
        if (prev.permissionRequest?.request_id !== requestId) return prev;
        dismissedRequest = prev.permissionRequest;
        dismissedRunId = prev.runId;
        return { ...prev, permissionRequest: null };
      });
      try {
        await call("acp_permission_respond", {
          requestId,
          optionId: optionId ?? null,
        });
      } catch (error) {
        // 若回传失败，恢复刚刚收起的权限弹窗，避免用户误以为已成功决策。
        if (dismissedRequest && dismissedRunId !== null) {
          setCurrentRun((prev) => {
            if (!prev || prev.runId !== dismissedRunId) return prev;
            if (prev.status !== "running") return prev;
            if (prev.permissionRequest) return prev;
            return { ...prev, permissionRequest: dismissedRequest };
          });
        }
        console.error("acp_permission_respond failed", error);
      }
    },
    [],
  );

  const reset = useCallback(() => {
    runGenerationRef.current++;
    if (rafRef.current !== null) cancelAnimationFrame(rafRef.current);
    rafRef.current = null;
    pendingPatchRef.current = { text: "", thought: "" };
    orphanStartedRunIdRef.current = null;
    setCurrentRun(null);
    currentRunRef.current = null;
  }, []);

  return {
    currentRun,
    agentAvailable,
    run,
    cancel,
    respondPermission,
    reset,
  };
}
