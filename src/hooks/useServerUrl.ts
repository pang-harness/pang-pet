import { useEffect, useState } from "react";
import { readServerUrl, subscribeServerUrl } from "../core/clientConfig";

/**
 * 订阅当前生效的 Server 地址。
 *
 * 设置页保存新地址后，所有使用该 hook 的组件会立即重连/重新拉配置。
 */
export function useServerUrl(): string {
  const [url, setUrl] = useState(readServerUrl);
  useEffect(() => subscribeServerUrl(setUrl), []);
  return url;
}
