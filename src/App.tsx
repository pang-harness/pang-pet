import { useCallback, useEffect, useRef, useState } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { CheckMenuItem } from "@tauri-apps/api/menu";
import { createPetMenu, PET_SCALE_OPTIONS as SCALE_OPTIONS } from "./core/petMenu";
import { getCurrentWindow, LogicalPosition, LogicalSize } from "@tauri-apps/api/window";
import { QrDisplay } from "./components/QrDisplay";
import { BarrierBreak } from "./components/BarrierBreak";
import { LANTransfer } from "./components/LANTransfer";
import { ModelDownload } from "./components/ModelDownload";
import { VoiceChat } from "./components/VoiceChat";
import { Settings } from "./components/Settings";
import { FeatureReminder } from "./components/FeatureReminder";
import {
  FEATURE_REMINDERS,
  nextUnseenReminder,
  readAllSeenReminderIds,
  persistReminderSeen,
  resolveStorage,
  type FeatureReminder as FeatureReminderModel,
} from "./core/featureReminders";
import {
  PET_DEFAULT_WINDOW_LABEL,
  betaFunctionWindows,
  contextMenuFunctionWindows,
  enabledBetaWindows,
  resolveFunctionWindow,
  type FunctionWindowEntry,
} from "./core/functionWindows";
import { openFunctionWindow } from "./core/windowActions";
import {
  DEFAULT_REACTION_MAP,
  isReaction,
  type Reaction,
} from "./core/reactions";
import { call, on, type PetMotionState } from "./shared/rpc";
import {
  initSkin,
  switchSkin,
  listSkins,
  getAnimationClass,
  getAnimationImage,
  SpriteAnimator,
  type PetSkinJson,
  type SkinInfo,
} from "./core/skinEngine";
import { syncPetConfig } from "./core/petConfigSync";
import { STORAGE_KEYS } from "./state/deps";
import { usePetWebSocket } from "./hooks/usePetWebSocket";
import { clearReactionTimer, replaceReactionTimer } from "./core/reactionTimer";
import "./App.css";

/** 关闭窗口前的业务收尾；隐藏窗口由 WindowFrame 统一完成。 */
type CloseCleanup = () => void | Promise<void>;

/**
 * 功能窗口的收尾动作。
 *
 * - voice-chat：页面内部负责丢弃录音、取消任务，避免重复停止识别
 * - lan-transfer：隐藏即可，接收/传输继续运行，停止由页面显式提供
 * - 其余：直接隐藏，重新打开时保留页面状态
 */
function closeCleanupFor(entry: FunctionWindowEntry): CloseCleanup | undefined {
  switch (entry.close) {
    case "stop-recording":
      return async () => {
        try {
          await call("stop_stt");
        } catch {
          // 未开始录音时忽略
        }
      };
    default:
      return undefined;
  }
}

/**
 * 功能窗口路由：键为注册表中的窗口标签。
 *
 * `npm run check` 会校验每个 case 都能在注册表中找到，
 * 避免改了 JSON 却忘了改路由（或写错标签）导致页面打不开。
 */
function App() {
  // 根据 URL hash 判断当前窗口模式；标签与路由统一取自注册表。
  const entry = resolveFunctionWindow(window.location.hash);
  if (!entry) return <PetView />;
  const cleanup = closeCleanupFor(entry);
  switch (entry.label) {
    case "voice-chat":
      return <VoiceChat />;
    case "barrier-break":
      return <BarrierBreak onClose={cleanup} />;
    case "qr-display":
      return <QrDisplay onClose={cleanup} />;
    case "lan-transfer":
      return <LANTransfer onClose={cleanup} />;
    case "settings":
      return <Settings />;
    default:
      return <PetView />;
  }
}

function PetView() {
  const BASE_STAGE_W = 196;
  const BASE_STAGE_H = 140;
  const CONTAINER_PADDING_X = 40;
  const CONTAINER_PADDING_Y = 24;
  const BUTTON_SIZE = 26;
  const BUTTON_GAP = 6;
  const BUBBLE_HEIGHT = 48;

  // ---- 状态 ----
  const [reaction, setReaction] = useState<Reaction>("idle");
  const [bubble, setBubble] = useState<string | undefined>(undefined);
  const [blink, setBlink] = useState(false);
  // ---- 麦克风静音 ----
  const [micMuted, setMicMuted] = useState(
    () => localStorage.getItem("pang.desktop.mic-muted") === "1",
  );
  const micMutedRef = useRef(micMuted);
  // ---- 喇叭静音（TTS / 音效） ----
  const [speakerMuted, setSpeakerMuted] = useState(
    () => localStorage.getItem("pang.desktop.speaker-muted") === "1",
  );
  const speakerMutedRef = useRef(speakerMuted);
  const [petHovered, setPetHovered] = useState(false);
  const muteHideTimer = useRef<number | null>(null);

  const showMuteButton = () => {
    if (muteHideTimer.current) {
      clearTimeout(muteHideTimer.current);
      muteHideTimer.current = null;
    }
    setPetHovered(true);
  };

  const hideMuteButton = () => {
    if (muteHideTimer.current) clearTimeout(muteHideTimer.current);
    muteHideTimer.current = window.setTimeout(() => {
      setPetHovered(false);
      muteHideTimer.current = null;
    }, 200);
  };

  // ---- 模型就绪状态 ----
  const [modelsReady, setModelsReady] = useState<boolean | null>(null);

  // ---- 版本更新亮点（What's New，一次性提示） ----
  const [pendingReminder, setPendingReminder] = useState<FeatureReminderModel | null>(null);

  /** 用户确认后写入 localStorage + Tauri 文件双持久化；写失败也只是下次再提示一次。 */
  const dismissReminder = useCallback(() => {
    setPendingReminder((current) => {
      if (current) persistReminderSeen(resolveStorage(), current.id);
      return null;
    });
  }, []);

  // ---- P3-1 缩放 ----
  const [scale, setScale] = useState(() => {
    const v = Number(localStorage.getItem("pang.desktop.scale"));
    return SCALE_OPTIONS.includes(v) ? v : 1;
  });

  // ---- P3-2 水平翻转 ----
  const [flipped, setFlipped] = useState(
    () => localStorage.getItem("pang.desktop.flipped") === "1",
  );

  // ---- 漫游模式 ----
  const [motionEnabled, setMotionEnabled] = useState(false);

  // ---- 右键菜单 ----
  const [contextMenu, setContextMenu] = useState<{ x: number; y: number } | null>(null);

  // ---- 实验功能拦截提示（未开启时从托盘打开会被拒绝） ----
  const [betaBlockedToast, setBetaBlockedToast] = useState<string | null>(null);
  useEffect(() => {
    if (!isTauri()) return;
    const unlisten = on("beta-feature-blocked", (payload) => {
      const title = typeof payload === "object" && payload && "title" in payload
        ? String(payload.title)
        : "该功能";
      setBetaBlockedToast(`「${title}」是实验功能，请先在设置中开启`);
      window.setTimeout(() => setBetaBlockedToast(null), 4000);
    });
    return () => { void unlisten.then((dispose) => dispose()).catch(console.error); };
  }, []);

  // ---- 无托盘环境提示（GNOME 等桌面默认不渲染托盘图标） ----
  // 已读记忆：完整看过一次（提示条 8 秒展示结束）即写入 localStorage，
  // 之后启动不再重复打扰；键名带版本号，文案大改时升级 vN 重新提示。
  // 装上托盘扩展后 tray_supported 为 true，此提示自然永不出现。
  const TRAY_NOTICE_SEEN_KEY = "pang.desktop.tray-notice-seen-v1";
  const [trayNotice, setTrayNotice] = useState<string | null>(null);
  // 托盘可用性；确认无托盘后右键菜单兜底展示实验功能入口。
  const [traySupported, setTraySupported] = useState(true);
  useEffect(() => {
    if (!isTauri()) return;
    call("tray_supported")
      .then((supported) => {
        setTraySupported(supported);
        if (!supported && localStorage.getItem(TRAY_NOTICE_SEEN_KEY) !== "1") {
          setTrayNotice(
            "当前桌面不显示托盘图标：右键宠物可打开设置与退出；"
            + "安装 gnome-shell-extension-appindicator 可恢复托盘",
          );
        }
      })
      .catch(() => {
        // 查询失败不影响主流程（如浏览器预览）
      });
  }, []);
  useEffect(() => {
    if (!trayNotice) return;
    const timer = window.setTimeout(() => {
      localStorage.setItem(TRAY_NOTICE_SEEN_KEY, "1");
      setTrayNotice(null);
    }, 8000);
    return () => window.clearTimeout(timer);
  }, [trayNotice]);

  // ---- P4-1: 皮肤 ----
  const [skin, setSkin] = useState<PetSkinJson | null>(null);
  const [skins, setSkins] = useState<SkinInfo[]>([]);
  // sprite 皮肤专用
  const [spriteSheetUrl, setSpriteSheetUrl] = useState<string>("");
  const [imageUrl, setImageUrl] = useState<string>("");
  const animatorRef = useRef<SpriteAnimator | null>(null);
  const imageCacheRef = useRef(new Map<string, string>());
  const [motionState, setMotionState] = useState<PetMotionState>({
    moving: false,
    direction: "idle",
  });
  const visualReaction: Reaction =
    reaction === "idle" && motionState.moving ? "walking" : reaction;

  // ---- 引用（避免闭包陷阱） ----
  const clickTimer = useRef<number | null>(null);
  const clickCount = useRef(0);
  const reactionTimer = useRef<number | null>(null);

  const menuRef = useRef<ReturnType<typeof createPetMenu> | null>(null);

  // ---- Reaction Map ----
  const [reactionMap] = useState(DEFAULT_REACTION_MAP);

  // ---- 应用缩放（窗口 + CSS） ----
  const applyScale = async (s: number) => {
    setScale(s);
    localStorage.setItem("pang.desktop.scale", String(s));
  };
  // CSS 和窗口共用逻辑尺寸；物理尺寸在高 DPI 显示器上会缩小内容区。
  const layoutWidth = Math.max(180, BASE_STAGE_W * scale + CONTAINER_PADDING_X);
  const layoutHeight = BASE_STAGE_H * scale + BUBBLE_HEIGHT
    + BUTTON_SIZE + BUTTON_GAP + CONTAINER_PADDING_Y;

  // ---- 辅助：应用一个 Reaction ----
  const applyReaction = (r: Reaction, message?: string) => {
    clearReactionTimer(reactionTimer);
    const config = reactionMap[r];
    setReaction(r);
    setBubble(message ?? config.bubble);
    if (config.duration != null) {
      replaceReactionTimer(reactionTimer, () => {
        setReaction("idle");
        setBubble(undefined);
      }, config.duration);
    }
  };
  const applyReactionRef = useRef(applyReaction);
  applyReactionRef.current = applyReaction;

  useEffect(() => () => clearReactionTimer(reactionTimer), []);

  // 包含 1x 的启动恢复；尺寸切换统一提交到窗口。
  useEffect(() => {
    if (!isTauri()) return;
    void getCurrentWindow().setSize(new LogicalSize(layoutWidth, layoutHeight))
      .catch((error) => console.error(`[App] setSize(${layoutWidth}x${layoutHeight}) 失败:`, error));
  }, [layoutWidth, layoutHeight, modelsReady]);

  // ---- 启动时检查模型是否就绪 ----
  useEffect(() => {
    if (!isTauri()) return;
    call("check_models_ready")
      .then(setModelsReady)
      .catch(() => setModelsReady(false));
  }, []);

  // ---- 主窗口就绪后显示：窗口初始隐藏（tauri.conf.json visible:false），
  // 避免 Linux WebKitGTK 首帧渲染前露出 GTK 黑底（启动黑闪）。
  // 显示动作收归 Rust 命令，show 的同时刷新托盘菜单显隐文案。
  // 首次安装引导期间主窗口被 Rust 隐藏，此处不抢显示；
  // 查询失败时也不显示，交给 Rust 侧兜底 show。 ----
  useEffect(() => {
    if (!isTauri()) return;
    call("is_pet_onboarded")
      .then((onboarded) => {
        if (onboarded) void call("show_main_window").catch(console.error);
      })
      .catch(() => {
        // 交给 Rust 兜底
      });
  }, []);

  /**
	   * 更新亮点只在模型就绪后提示：未就绪时窗口被下载覆盖层占满，
	   * 此时弹卡片既看不清也点不到。每次启动最多提示一条，用户按发布
	   * 顺序逐条看到，避免一次糊一脸。
	   *
	   * 以 localStorage + Tauri 文件 state.json 双持久化确保只提示一次。
	   */
	  useEffect(() => {
	    if (modelsReady !== true) return;
	    let cancelled = false;
	    const checkReminders = async () => {
	      const storage = resolveStorage();
	      const seenIds = await readAllSeenReminderIds(storage);
	      if (cancelled) return;
	      setPendingReminder(nextUnseenReminder(FEATURE_REMINDERS, seenIds));
	    };
	    checkReminders();
	    return () => { cancelled = true; };
	  }, [modelsReady]);

  // ---- P4-1: 启动时加载皮肤 ----
  useEffect(() => {
    initSkin().then((s) => setSkin(s)).catch(() => {});
    listSkins().then((list) => setSkins(list)).catch(() => {});
    if (isTauri()) {
      call("get_pet_motion_enabled")
        .then(setMotionEnabled)
        .catch(() => {});
    }
  }, []);

  // ---- P4-1: sprite 皮肤加载 + 帧动画启动 ----
  useEffect(() => {
    if (!skin) return;
    animatorRef.current?.stop();
    if (skin.type !== "sprite") {
      setSpriteSheetUrl("");
      return;
    }
    // 通过 Rust read_skin_spritesheet 获取 base64 data URL（绕过 asset 协议限制）
    if (!animatorRef.current) animatorRef.current = new SpriteAnimator();
    animatorRef.current.loadSpritesheet(skin.id, skin.spritesheet ?? "spritesheet.webp")
      .then((url) => setSpriteSheetUrl(url));
    return () => animatorRef.current?.stop();
  }, [skin]);

  // ---- P4-1: sprite 皮肤跟随 reaction 切换帧序列 ----
  useEffect(() => {
    if (!skin || skin.type !== "sprite") return;
    animatorRef.current?.start(skin, visualReaction);
  }, [skin, visualReaction]);

  // ---- image-set 皮肤按当前 reaction 加载独立图片，并缓存 data URL ----
  useEffect(() => {
    if (!skin || skin.type !== "image-set") {
      setImageUrl("");
      return;
    }
    const filename =
      getAnimationImage(visualReaction, skin) ?? getAnimationImage("idle", skin);
    if (!filename) {
      setImageUrl("");
      return;
    }
    const key = `${skin.id}:${filename}`;
    const cached = imageCacheRef.current.get(key);
    if (cached) {
      setImageUrl(cached);
      return;
    }
    let cancelled = false;
    if (!animatorRef.current) animatorRef.current = new SpriteAnimator();
    animatorRef.current.loadAsset(skin.id, filename).then((url) => {
      if (cancelled || !url) return;
      imageCacheRef.current.set(key, url);
      setImageUrl(url);
    });
    return () => {
      cancelled = true;
    };
  }, [skin, visualReaction]);

  // ---- Agent WebSocket ----
  const apiKey = localStorage.getItem(STORAGE_KEYS.apiKey);
  usePetWebSocket({
    token: apiKey,
    onReaction: (r, message) => {
      if (isReaction(r)) {
        applyReactionRef.current(r, message);
      }
    },
  });

  // ---- 桌宠配置云端同步：启动时拉取合并（名称/唤醒词/皮肤/个性化） ----
  useEffect(() => {
    if (!isTauri() || !apiKey) return;
    void syncPetConfig(apiKey, { source: "startup" }).then((summary) => {
      // 同步过一轮后刷新皮肤列表，保持右键菜单与云端偏好一致
      if (summary.serverOnline) void listSkins().then(setSkins).catch(() => {});
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ---- 云端同步/其他窗口应用了皮肤偏好 → 重新加载当前皮肤 ----
  useEffect(() => {
    if (!isTauri()) return;
    const unlisten = on("pet-skin-changed", () => {
      initSkin().then(setSkin).catch(() => {});
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, []);

  // ---- 右键菜单外部点击关闭 ----
  useEffect(() => {
    if (!contextMenu) return;
    const close = () => setContextMenu(null);
    document.addEventListener("click", close);
    return () => document.removeEventListener("click", close);
  }, [contextMenu]);

  // ---- 初始化时应用麦克风/喇叭静音状态 ----
  useEffect(() => {
    if (micMutedRef.current) {
      void call("set_muted", { muted: true }).catch(() => {});
    }
    if (speakerMutedRef.current) {
      void call("set_speaker_muted", { muted: true }).catch(() => {});
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ---- 漫游方向驱动行走姿态；Rust 仅在状态改变时发事件 ----
  useEffect(() => {
    if (!isTauri()) return;
    const unlisten = on("pet-motion-state", (payload) => {
      setMotionState(payload);
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    void call("set_pet_motion_busy", { busy: reaction !== "idle" }).catch(() => {});
  }, [reaction]);

  // ---- 随机眨眼 ----
  useEffect(() => {
    const scheduleBlink = () => {
      setBlink(true);
      setTimeout(() => setBlink(false), 150);
    };
    const blinkInterval = setInterval(scheduleBlink, 3000 + Math.random() * 4000);
    return () => clearInterval(blinkInterval);
  }, []);

  // ---- 随机心情变更 ----
  useEffect(() => {
    const idleReactions: Reaction[] = ["happy", "sleepy"];
    const interval = setInterval(() => {
      if (motionEnabled) return;
      setReaction((prev) => {
        if (prev !== "idle") return prev;
        const next = idleReactions[Math.floor(Math.random() * idleReactions.length)];
        applyReaction(next);
        return next;
      });
    }, 10000);
    return () => clearInterval(interval);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [motionEnabled]);

  // ---- 监听 Rust pet-reaction 事件 ----
  useEffect(() => {
    if (!isTauri()) return;
    const unlisten = on("pet-reaction", (payload) => {
      const { reaction: r, message } = payload;
      if (!isReaction(r)) {
        console.warn("未知 Reaction:", r);
        return;
      }
      applyReaction(r, message);
    });
    return () => {
      unlisten.then((fn) => fn());
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ---- 麦克风静音切换（同旧版静音按钮功能） ----
  const toggleMicMute = async () => {
    const next = !micMuted;
    setMicMuted(next);
    micMutedRef.current = next;
    localStorage.setItem("pang.desktop.mic-muted", next ? "1" : "0");
    try {
      await call("set_muted", { muted: next });
    } catch {
      // 忽略
    }
  };

  // ---- 喇叭静音切换 ----
  const toggleSpeakerMute = async () => {
    const next = !speakerMuted;
    setSpeakerMuted(next);
    speakerMutedRef.current = next;
    localStorage.setItem("pang.desktop.speaker-muted", next ? "1" : "0");
    try {
      await call("set_speaker_muted", { muted: next });
    } catch {
      // 忽略
    }
  };

  // ---- 水平翻转切换 ----
  const toggleFlip = () => {
    const next = !flipped;
    setFlipped(next);
    localStorage.setItem("pang.desktop.flipped", next ? "1" : "0");
  };

  // ---- 漫游模式切换 ----
  const toggleMotion = async () => {
    try {
      const enabled = await call("toggle_pet_motion");
      setMotionEnabled(enabled);
    } catch (error) {
      console.error("切换漫游模式失败:", error);
    }
  };

  // ---- 皮肤切换 ----
  const handleSkinChange = async (skinId: string) => {
    try {
      const newSkin = await switchSkin(skinId);
      setSkin(newSkin);
      // 本地改了皮肤偏好 → 推送云端（离线则等下次连接自动同步）
      if (apiKey) void syncPetConfig(apiKey, { source: "skin-switch" });
    } catch (error) {
      console.error("切换皮肤失败:", error);
    }
  };

  // 原生菜单只创建一次，动作读取最新状态，避免每次右键累积资源。
  const menuActions = useRef({
    applyScale, toggleFlip, toggleMotion,
    skin: handleSkinChange,
  });
  menuActions.current = {
    applyScale, toggleFlip, toggleMotion,
    skin: handleSkinChange,
  };
  useEffect(() => () => {
    const menu = menuRef.current;
    menuRef.current = null;
    if (menu) void menu.then((value) => value.close())
      .catch((error) => console.error("释放桌宠菜单失败:", error));
  }, []);

  // ---- 拖拽 ----
  // Windows / Linux 上 startDragging() 会吞噬 click 事件，导致双击打不开聊天窗口。
  // 改在 mousemove 超过阈值后才触发拖拽，短促点击不拦截，三端行为统一。
  const dragState = useRef<{ x: number; y: number; dragging: boolean } | null>(null);
  const handleMouseDown = (e: React.MouseEvent) => {
    if (e.button !== 0) return;
    dragState.current = { x: e.clientX, y: e.clientY, dragging: false };
    const onMove = (ev: MouseEvent) => {
      const state = dragState.current;
      if (!state || state.dragging) return;
      const dx = ev.clientX - state.x;
      const dy = ev.clientY - state.y;
      if (Math.abs(dx) > 3 || Math.abs(dy) > 3) {
        state.dragging = true;
        document.removeEventListener("mousemove", onMove);
        call("set_pet_motion_paused", { paused: true }).catch(() => {});
        getCurrentWindow().startDragging().finally(() => {
          call("set_pet_motion_paused", { paused: false }).catch(() => {});
        });
      }
    };
    const onUp = () => {
      dragState.current = null;
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
    };
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp, { once: true });
  };

  // ---- 单击挥手 / 双击打开对话 ----
  const handleClick = () => {
    clickCount.current += 1;
    if (clickCount.current === 1) {
      if (clickTimer.current) clearTimeout(clickTimer.current);
      clickTimer.current = window.setTimeout(() => {
        applyReaction("waving");
        clickCount.current = 0;
      }, 250);
    } else if (clickCount.current >= 2) {
      if (clickTimer.current) clearTimeout(clickTimer.current);
      clickCount.current = 0;
      openVoiceChat();
    }
  };

  // ---- 右键 → 自定义上下文菜单 ----
  const handleContextMenu = async (e: React.MouseEvent) => {
    e.preventDefault();
    if (isTauri()) {
      const position = new LogicalPosition(e.clientX, e.clientY);
      try {
        // 每次右键都重建菜单，确保缩放和皮肤的 ✓ 标记跟随当前状态。
        // 必须等待旧菜单资源彻底释放后再复用相同菜单项 ID；否则 macOS
        // 可能由旧菜单的延迟清理注销新菜单回调，表现为连续切换时首项失效。
        if (menuRef.current) {
          const previousMenu = menuRef.current;
          menuRef.current = null;
          await previousMenu
            .then((m) => m.close())
            .catch((error) => console.error("释放旧桌宠菜单失败:", error));
        }
        // 菜单功能入口：全平台右键常驻设置入口（macOS 菜单栏拥挤 / GNOME 无托盘
        // 等场景下用户可能找不到托盘图标，右键菜单作为保底入口）。
        // 实验功能跟随设置开关实时显隐（每次右键重建菜单前现查现用，
        // 与托盘「更多」行为一致）；查询失败回退全量展示，靠点击拦截兜底。
        let menuFunctions = contextMenuFunctionWindows();
        if (!traySupported) {
          try {
            const features = await call("get_beta_features");
            menuFunctions = [...menuFunctions, ...enabledBetaWindows(features)];
          } catch {
            menuFunctions = [...menuFunctions, ...betaFunctionWindows()];
          }
        }
        menuRef.current = createPetMenu(
          {
            scale: (s) => { void menuActions.current.applyScale(s); },
            flip: () => menuActions.current.toggleFlip(),
            motion: () => { void menuActions.current.toggleMotion(); },
            skin: (id) => { void menuActions.current.skin(id); },
            openFunction: (label) => { void openFunctionWindow(label); },
            quit: () => {
              void call("quit_app").catch((error) => console.error("退出应用失败:", error));
            },
          },
          skins,
          skin?.id,
          menuFunctions,
          scale,
        ).catch((error) => {
          menuRef.current = null;
          throw error;
        });
        const { menu, items } = await menuRef.current;
        const moving = await call("get_pet_motion_enabled");
        setMotionEnabled(moving);
        for (const item of items) {
          if (item instanceof CheckMenuItem) {
            await item.setChecked(item.id === "pet-flip" ? flipped
              : item.id === "pet-motion" ? moving : item.id === `pet-scale-${scale}`);
          }
        }
        await menu.popup(position);
      } catch (error) {
        console.error("打开桌宠菜单失败:", error);
      }
      return;
    }
    const VIEWPORT_PADDING = 6;
    const MENU_APPROX_W = 150;
    const MENU_APPROX_H = 250;
    const winW = window.innerWidth;
    const winH = window.innerHeight;

    let x = e.clientX;
    let y = e.clientY;

    // 右侧溢出 → 翻转到左侧
    if (x + MENU_APPROX_W > winW) {
      x = Math.max(0, x - MENU_APPROX_W);
    }
    // 底部溢出 → 翻转到上方
    if (y + MENU_APPROX_H > winH) {
      y = Math.max(VIEWPORT_PADDING, y - MENU_APPROX_H);
    }

    x = Math.min(
      Math.max(VIEWPORT_PADDING, x),
      Math.max(VIEWPORT_PADDING, winW - MENU_APPROX_W - VIEWPORT_PADDING),
    );
    y = Math.min(
      Math.max(VIEWPORT_PADDING, y),
      Math.max(VIEWPORT_PADDING, winH - MENU_APPROX_H - VIEWPORT_PADDING),
    );

    setContextMenu({ x, y });
  };

  // 功能窗口统一由 Rust 创建，托盘和右键入口共用尺寸、定位与窗口属性。
  function openVoiceChat() {
    void openFunctionWindow(PET_DEFAULT_WINDOW_LABEL);
  }

  // ---- 渲染 ----
  const config = reactionMap[reaction];
  // P4-1: 皮肤引擎优先 — skin 里的 animation 映射覆盖 reactionMap.cssClass
  const skinClass = skin ? getAnimationClass(visualReaction, skin) : undefined;
  const cssClass = skinClass ?? config?.cssClass ?? "idle";
  const isSprite = skin?.type === "sprite" && spriteSheetUrl !== "";
  const isImageSet = skin?.type === "image-set" && imageUrl !== "";
  const displayFlipped = motionState.direction === "left"
    ? true
    : motionState.direction === "right" ? false : flipped;

  // sprite 皮肤尺寸
  const frameW = skin?.frame_w ?? 192;
  const frameH = skin?.frame_h ?? 208;

  return (
    <>
      {/* 实验功能未开启时托盘入口被拒绝的提示 */}
      {betaBlockedToast && (
        <div className="beta-blocked-toast" role="status">{betaBlockedToast}</div>
      )}

      {/* 无托盘环境（GNOME 等）的一次性兜底指引 */}
      {trayNotice && (
        <div className="pet-toast" role="status">{trayNotice}</div>
      )}

      {/* 模型未就绪时显示下载覆盖层 */}
      {modelsReady === false && (
        <ModelDownload
          onComplete={() => setModelsReady(true)}
        />
      )}

      <div
        className="pet-container"
        style={{
          "--pet-scale": scale,
          width: layoutWidth,
          height: layoutHeight,
        } as React.CSSProperties}
        onMouseDown={handleMouseDown}
        onContextMenu={handleContextMenu}
      >
        <div className="pet-bubble-slot" aria-live="polite">
          {bubble && <div className="bubble" key={reaction} title={bubble}>{bubble}</div>}
        </div>
        <div className="pet-stage">
          <div
            className={`pet ${cssClass} ${blink ? "blink" : ""} ${displayFlipped ? "flipped" : ""} ${isSprite ? "is-sprite" : ""} ${isImageSet ? "is-image-set" : ""}`}
            onClick={handleClick}
            onMouseEnter={showMuteButton}
            onMouseLeave={hideMuteButton}
            title="双击打开对话界面"
          >
            {/* P4-1: sprite 皮肤 → 单背景层，帧位置由 SpriteAnimator 驱动 */}
            {isSprite ? (
              <div
                className="pet-sprite"
                style={{
                  width: frameW,
                  height: frameH,
                  backgroundImage: `url(${spriteSheetUrl})`,
                  backgroundPositionX: "var(--sprite-pos-x)",
                  backgroundPositionY: "var(--sprite-pos-y)",
                  backgroundRepeat: "no-repeat",
                  willChange: "background-position",
                }}
              />
            ) : isImageSet ? (
              <img
                className="pet-image"
                src={imageUrl}
                width={frameW}
                height={frameH}
                draggable={false}
                alt=""
              />
            ) : (
              // CSS 皮肤 → 身体结构
              <div className="pet-inner">
                <div className="body">
                  <div className="face">
                    <div className="eye left"><div className="pupil"></div></div>
                    <div className="eye right"><div className="pupil"></div></div>
                    <div className="cheek left"></div>
                    <div className="cheek right"></div>
                    <div className="nose"></div>
                    <div className="mouth"></div>
                  </div>
                  <div className="belly"></div>
                  <div className="arm left"></div>
                  <div className="arm right"></div>
                  <div className="foot left"></div>
                  <div className="foot right"></div>
                </div>
                <div className="shadow"></div>
              </div>
            )}
          </div>
        </div>

        {/* 底部操控按钮组：麦克风 + 喇叭 */}
        <div className={`pet-toolbar ${petHovered ? "visible" : ""}`}
          onMouseEnter={showMuteButton}
          onMouseLeave={hideMuteButton}
        >
          {/* 麦克风按钮：禁用/启用录音 */}
          <button
            className={`pet-tool-btn ${micMuted ? "off" : ""}`}
            type="button"
            title={micMuted ? "开启麦克风" : "禁用麦克风"}
            aria-label={micMuted ? "开启麦克风" : "禁用麦克风"}
            onMouseDown={(e) => e.stopPropagation()}
            onClick={toggleMicMute}
          >
            <svg viewBox="0 0 24 24" className="pet-tool-icon" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <path d="M12 1a3 3 0 0 0-3 3v8a3 3 0 0 0 6 0V4a3 3 0 0 0-3-3z" />
              <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
              <line x1="12" y1="19" x2="12" y2="23" />
              <line x1="8" y1="23" x2="16" y2="23" />
            </svg>
            {micMuted && <span className="pet-tool-slash" />}
          </button>

          {/* 喇叭按钮：静音 TTS 与音效 */}
          <button
            className={`pet-tool-btn ${speakerMuted ? "off" : ""}`}
            type="button"
            title={speakerMuted ? "开启声音" : "静音声音"}
            aria-label={speakerMuted ? "开启声音" : "静音声音"}
            onMouseDown={(e) => e.stopPropagation()}
            onClick={toggleSpeakerMute}
          >
            <svg viewBox="0 0 24 24" className="pet-tool-icon" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" />
              <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
              <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
            </svg>
            {speakerMuted && <span className="pet-tool-slash" />}
          </button>
        </div>
      </div>

      {/* ---- 版本更新亮点：模型就绪后每次启动最多提示一条 ---- */}
      {pendingReminder && (
        <div className="pet-reminder-layer">
          <FeatureReminder reminder={pendingReminder} onDismiss={dismissReminder} />
        </div>
      )}

      {/* ---- P3: 右键上下文菜单 ---- */}
      {contextMenu && (
        <div
          className="pet-context-menu"
          style={{ left: contextMenu.x, top: contextMenu.y }}
          onMouseDown={(e) => e.stopPropagation()}
        >
          <div className="pet-context-menu-section">缩放</div>
          {SCALE_OPTIONS.map((s) => (
            <button
              key={s}
              className={`pet-context-menu-item ${scale === s ? "active" : ""}`}
              type="button"
              onClick={() => { applyScale(s); setContextMenu(null); }}
            >
              {s}x{scale === s ? " ✓" : ""}
            </button>
          ))}

          <div className="pet-context-menu-separator" />

          <button
            className={`pet-context-menu-item ${flipped ? "active" : ""}`}
            type="button"
            onClick={() => { toggleFlip(); setContextMenu(null); }}
          >
            水平翻转{flipped ? " ✓" : ""}
          </button>

          <button
            className={`pet-context-menu-item ${motionEnabled ? "active" : ""}`}
            type="button"
            onClick={() => { toggleMotion(); setContextMenu(null); }}
          >
            漫游模式{motionEnabled ? " ✓" : ""}
          </button>

          {/* ---- P4-1: 皮肤选择 ---- */}
          {skins.length > 0 && (
            <>
              <div className="pet-context-menu-separator" />
              <div className="pet-context-menu-section">皮肤</div>
              {skins.map((s) => (
                <button
                  key={s.id}
                  className={`pet-context-menu-item ${skin?.id === s.id ? "active" : ""}`}
                  type="button"
                  onClick={() => { void handleSkinChange(s.id); setContextMenu(null); }}
                >
                  {s.name}{skin?.id === s.id ? " ✓" : ""}
                </button>
              ))}
            </>
          )}

          {/* ---- 功能入口：与托盘共用注册表（空则不显示分区） ---- */}
          {contextMenuFunctionWindows().length > 0 && (
            <>
              <div className="pet-context-menu-separator" />
              <div className="pet-context-menu-section">功能</div>
              {contextMenuFunctionWindows().map((item) => (
                <button
                  key={item.label}
                  className="pet-context-menu-item"
                  type="button"
                  onClick={() => {
                    setContextMenu(null);
                    void openFunctionWindow(item.label);
                  }}
                >
                  {item.title}
                </button>
              ))}
            </>
          )}
        </div>
      )}
    </>
  );
}

export default App;
