/**
 * usePetWebSocket — Agent → 桌宠 WebSocket 控制通道
 *
 * 借鉴 OpenPets 的 MCP 集成设计：
 *   外部 Agent（Claude Code / Codex / 自定义）通过 Server WebSocket
 *   向桌宠发送 Reaction，驱动宠物动画和气泡。
 *
 * 协议：
 *   服务端 → 客户端:
 *     { type: "connected", username: "..." }
 *     { type: "react", reaction: "thinking", message: "...", from: "..." }
 *
 * 用法：
 *   const { connected } = usePetWebSocket({
 *     token: "pang_xxx",
 *     onReaction: (reaction, message) => { ... },
 *   });
 */

import { useEffect, useRef, useState } from "react";
import { serverUrl } from "../core/clientConfig";
import { useServerUrl } from "./useServerUrl";

// 将 HTTP URL 转为 WebSocket URL
function wsUrl(httpUrl: string, path: string, token: string): string {
  const u = new URL(httpUrl);
  const protocol = u.protocol === "https:" ? "wss:" : "ws:";
  const host = u.host;
  return `${protocol}//${host}${path}?token=${encodeURIComponent(token)}`;
}

export interface PetWebSocketOptions {
  /** Bearer Token（API Key） */
  token: string | null;
  /** 收到 Reaction 时的回调 */
  onReaction?: (reaction: string, message?: string, from?: string) => void;
  /** 连接状态变更回调 */
  onConnectionChange?: (connected: boolean) => void;
  /** 重连间隔 (ms)，默认 5000 */
  reconnectInterval?: number;
}

export interface PetWebSocketResult {
  /** 是否已连接到 Server */
  connected: boolean;
  /** 已认证的用户名（服务端返回） */
  username: string | null;
}

/**
 * React Hook：连接到 Pang Server 的 Agent WebSocket 端点。
 *
 * 当 token 为 null 时不连接；token 变化时自动重连。
 * WebSocket 断开时自动重试（指数退避，最大 30s）。
 */
export function usePetWebSocket(options: PetWebSocketOptions): PetWebSocketResult {
  const {
    token,
    onReaction,
    onConnectionChange,
    reconnectInterval = 5000,
  } = options;

  const [connected, setConnected] = useState(false);
  const [username, setUsername] = useState<string | null>(null);
  // 订阅设置页改动：地址变化后重连，不重启应用也生效
  const baseUrl = useServerUrl();

  const wsRef = useRef<WebSocket | null>(null);
  const retryCountRef = useRef(0);
  const retryTimerRef = useRef<number | null>(null);

  useEffect(() => {
    // 无 token 则断开不连
    if (!token) {
      cleanup();
      setConnected(false);
      setUsername(null);
      return;
    }

    const url = wsUrl(serverUrl(), "/ws/pet/control", token);

    function connect() {
      cleanup();

      const ws = new WebSocket(url);
      wsRef.current = ws;

      ws.onopen = () => {
        retryCountRef.current = 0;
        setConnected(true);
        onConnectionChange?.(true);
      };

      ws.onmessage = (event) => {
        try {
          const msg = JSON.parse(event.data as string);
          if (msg.type === "connected") {
            setUsername(msg.username ?? null);
          } else if (msg.type === "react") {
            onReaction?.(msg.reaction, msg.message, msg.from);
          }
        } catch {
          // 忽略解析失败的消息
        }
      };

      ws.onclose = () => {
        setConnected(false);
        onConnectionChange?.(false);
        wsRef.current = null;

        // 自动重连（指数退避，上限 30s）
        if (retryCountRef.current < 10) {
          const delay = Math.min(
            reconnectInterval * Math.pow(1.5, retryCountRef.current),
            30_000,
          );
          retryCountRef.current += 1;
          retryTimerRef.current = window.setTimeout(connect, delay);
        }
      };

      ws.onerror = () => {
        // onclose 会在 onerror 后自动触发，由 onclose 统一处理重连
      };
    }

    connect();

    return cleanup;
  }, [token, baseUrl]);

  function cleanup() {
    if (retryTimerRef.current != null) {
      clearTimeout(retryTimerRef.current);
      retryTimerRef.current = null;
    }
    if (wsRef.current) {
      wsRef.current.onclose = null; // 防止重连触发
      wsRef.current.close();
      wsRef.current = null;
    }
  }

  // 组件卸载时清理
  useEffect(() => cleanup, []);

  return { connected, username };
}