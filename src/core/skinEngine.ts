// ============================================================================
// P4-1: 皮肤引擎 — 可替换 SpriteSheet 宠物形象
//
// 三种皮肤类型：
//   css    — 纯 CSS 绘制，animation 映射到 CSS class
//   sprite — Sprite Sheet 帧动画，animation 定义帧序列 + 帧率
//   image-set — 每个 reaction 对应一张独立图片
//
// 动画统一通过 `getAnimationClass(r)` 取出 CSS class，驱动 .pet 容器切换
// ============================================================================

import {
  call,
  type PetSkinJson,
  type SkinInfo,
  type SpriteAnimationConfig,
} from "../shared/rpc";

// ---- 类型定义（唯一来源：shared/rpc 与 Rust 侧保持一致） ----

export type { PetSkinJson, SkinInfo };

// ---- 当前皮肤缓存 ----

let currentSkin: PetSkinJson | null = null;

/** 获取当前激活的皮肤（启动时调用一次） */
export async function initSkin(): Promise<PetSkinJson> {
  try {
    // 尝试从 Rust 加载持久化皮肤或默认
    const skin = await call("load_skin", {
      skinId: undefined,
    });
    currentSkin = skin;
  } catch {
    // Rust 不可用时（浏览器环境）回退默认
    currentSkin = getFallbackCssSkin();
  }
  return currentSkin;
}

/** 切换皮肤（Rust 持久化 + 热切换） */
export async function switchSkin(skinId: string): Promise<PetSkinJson> {
  const skin = await call("set_active_skin", { skinId });
  currentSkin = skin;
  return skin;
}

/** 查询皮肤列表 */
export async function listSkins(): Promise<SkinInfo[]> {
  try {
    return await call("list_skins");
  } catch {
    return [
      {
        id: "default",
        name: "蓝胖子",
        version: "1.0.0",
        skin_type: "css",
        author: "Pang",
        description: "默认 CSS 绘制",
        path: "",
        source: "builtin",
      },
    ];
  }
}

/** 获取当前皮肤的 animation CSS class（css 类型直接返回 class） */
export function getAnimationClass(
  reaction: string,
  skin?: PetSkinJson | null,
): string {
  const s = skin ?? currentSkin;
  if (!s) return reaction;
  const cfg = s.animations[reaction];
  if (!cfg) return reaction;

  if ("class" in cfg) {
    return cfg.class || reaction;
  }
  // sprite 类型：返回皮肤前缀 + reaction 名
  return `${s.id}-${reaction}`;
}

/** 返回 image-set 当前 reaction 对应的资源路径。 */
export function getAnimationImage(
  reaction: string,
  skin?: PetSkinJson | null,
): string | undefined {
  const cfg = (skin ?? currentSkin)?.animations[reaction];
  return cfg && "image" in cfg ? cfg.image : undefined;
}

/** 浏览器环境下的兜底默认皮肤 */
function getFallbackCssSkin(): PetSkinJson {
  return {
    id: "default",
    name: "蓝胖子",
    version: "1.0.0",
    type: "css",
    author: "Pang",
    description: "浏览器兜底皮肤",
    animations: {
      idle: { class: "idle" },
      happy: { class: "happy" },
      sleepy: { class: "sleepy" },
      waving: { class: "wave" },
      thinking: { class: "idle" },
      listening: { class: "idle" },
      speaking: { class: "happy" },
      success: { class: "happy" },
      error: { class: "idle" },
    },
  };
}

// ============================================================================
// Sprite Sheet 帧动画引擎（sprite 类型专用）
// ============================================================================

/** 帧动画状态机：在 requestAnimationFrame 里驱动
 *
 * 用法（App.tsx PetView）：
 *   const animatorRef = useRef<SpriteAnimator | null>(null);
 *   useEffect(() => {
 *     if (!animatorRef.current) animatorRef.current = new SpriteAnimator();
 *     animatorRef.current.loadSpritesheet(skin.path, skin.spritesheet).then(url => {
 *       setSpritesheetUrl(url);
 *     });
 *     animatorRef.current.start(skin, reaction);
 *     return () => animatorRef.current?.stop();
 *   }, [skin, reaction]);
 */
export class SpriteAnimator {
  private rafId: number | null = null;
  private lastTime = 0;
  private frameIdx = 0;
  private animation: SpriteAnimationConfig | null = null;
  private skin: PetSkinJson | null = null;

  /** 切换到某个 reaction 的 sprite 动画 */
  start(skin: PetSkinJson, reaction: string) {
    if (skin.type !== "sprite") return;
    const cfg = skin.animations[reaction];
    if (!cfg || !("frames" in cfg) || cfg.frames.length === 0) return;

    this.stop();
    this.skin = skin;
    this.animation = cfg;
    this.frameIdx = 0;
    this.lastTime = 0;
    // 先同步首帧再进入 RAF，避免新动作短暂沿用上一个动作的背景位置。
    this.applyFrame(cfg.frames[0]);
    this.frameIdx = cfg.frames.length > 1 ? 1 : 0;
    this.tick();
  }

  stop() {
    if (this.rafId != null) {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    this.animation = null;
  }

  private tick = () => {
    if (!this.animation || !this.skin) return;
    this.rafId = requestAnimationFrame((t) => {
      const anim = this.animation;
      if (!anim || !this.skin) return;
      if (this.lastTime === 0) this.lastTime = t;
      const intervalMs = 1000 / anim.fps;
      if (t - this.lastTime >= intervalMs) {
        this.lastTime = t;
        const frames = anim.frames;
        const cur = frames[this.frameIdx];
        this.applyFrame(cur);

        const repeat = anim.repeat ?? "loop";
        if (repeat === "loop") {
          this.frameIdx = (this.frameIdx + 1) % frames.length;
        } else if (repeat === "reverse") {
          this.frameIdx =
            (this.frameIdx - 1 + frames.length) % frames.length;
        } else {
          if (this.frameIdx < frames.length - 1) this.frameIdx++;
        }
      }
      this.tick();
    });
  };

  /** 把帧号映射到 background-position，写入 CSS 变量供 .pet-sprite 引用 */
  private applyFrame(frameIdx: number) {
    const skin = this.skin!;
    const frameW = skin.frame_w ?? 192;
    const frameH = skin.frame_h ?? 208;
    const framesPerRow = skin.frames_per_row ?? 8;

    const col = frameIdx % framesPerRow;
    const row = Math.floor(frameIdx / framesPerRow);
    const x = -(col * frameW);
    const y = -(row * frameH);

    // 写入 CSS 变量（.pet-sprite 从 background-position 引用）
    const root = document.documentElement;
    root.style.setProperty("--sprite-pos-x", `${x}px`);
    root.style.setProperty("--sprite-pos-y", `${y}px`);
  }

  /** 加载 spritesheet 并返回 data URL
   *
   * 通过 Rust 侧读取文件 → base64 编码返回，
   * 绕过 Tauri v2 asset 协议对外部路径的限制。
   */
  async loadAsset(skinId: string, filename: string): Promise<string> {
    try {
      const dataUrl = await call("read_skin_spritesheet", {
        skinId,
        filename,
      });
      return dataUrl;
    } catch (err) {
      console.warn("加载 spritesheet 失败:", err);
      return "";
    }
  }

  async loadSpritesheet(skinId: string, filename: string): Promise<string> {
    return this.loadAsset(skinId, filename);
  }
}
