/**
 * useVoiceChatStore.ts — 状态容器的 React 绑定（TAP-02）
 *
 * 职责边界很窄：**只做两件事**
 *   1. 用 `useRef` 惰性创建一份 store —— 保证「一个窗口一份状态」；
 *   2. 卸载时释放节流器，避免 rAF 回调打到已销毁的 store。
 *
 * 返回 store **API**（而非 state）而不是直接返回 state，因为组件里两类访问
 * 都需要：渲染期用 `useStore(store)` 订阅，回调/事件监听里用 `store.getState()`
 * 读最新值（监听器只注册一次，不能靠闭包捕获 state）。
 */

import { useEffect, useRef } from "react";
import { useStore } from "zustand";
import {
  createVoiceChatStore,
  type VoiceChatDeps,
  type VoiceChatStore,
  type VoiceChatStoreApi,
} from "./voiceChatStore";

/**
 * 取得本窗口的聊天状态实例（每个窗口一份，互不干扰）。
 *
 * @param deps 依赖注入；生产环境传 `createDefaultDeps()`，测试传桩
 */
export function useVoiceChatStore(deps: VoiceChatDeps): VoiceChatStoreApi {
  // 惰性创建：deps 每次渲染都是新对象，故用 ref 判空而非放进依赖数组。
  // React StrictMode 会双调用渲染，ref 判空保证仍只创建一次。
  const ref = useRef<ReturnType<typeof createVoiceChatStore> | null>(null);
  if (ref.current === null) {
    ref.current = createVoiceChatStore(deps);
  }
  const { store } = ref.current;

  // 卸载时释放帧/时间窗节流器
  useEffect(() => () => store.getState().dispose(), [store]);

  return store;
}

/**
 * 订阅整个 store。语音聊天页几乎每个字段都参与渲染（消息、流式文本、
 * 连接态、按钮可用性），按字段切片反而要维护一堆 selector，
 * 因此这里订阅整体——与重构前多个 useState 的重渲染粒度一致。
 */
export function useVoiceChatState(store: VoiceChatStoreApi): VoiceChatStore {
  return useStore(store);
}

export type { VoiceChatDeps, VoiceChatStore, VoiceChatStoreApi };
