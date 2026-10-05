import { CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu } from "@tauri-apps/api/menu";
import type { SkinInfo } from "./skinEngine";
import type { FunctionWindowEntry } from "./functionWindows";

export const PET_SCALE_OPTIONS = [0.5, 0.75, 1, 1.25];

export interface PetMenuActions {
  scale: (value: number) => void;
  flip: () => void;
  motion: () => void;
  /** 切换皮肤 — skinId */
  skin: (skinId: string) => void;
  /** 打开注册表中的功能窗口 — label */
  openFunction: (label: string) => void;
  /** 退出应用（托盘缺失时的唯一退出入口）。 */
  quit: () => void;
}

/** 显式持有菜单项资源，防止临时菜单项释放时注销原生点击回调。 */
export async function createPetMenu(
  actions: PetMenuActions,
  skins: SkinInfo[] = [],
  currentSkinId = "default",
  functions: FunctionWindowEntry[] = [],
  currentScale = 1,
) {
  const items: (CheckMenuItem | MenuItem | PredefinedMenuItem | Submenu)[] = [];
  let menu: Menu | undefined;
  const close = async () => {
    // 逐项尝试释放，单个资源失败不应阻止其他资源的清理。
    const resources = menu ? [menu, ...items] : items;
    const results = await Promise.allSettled(resources.map((item) => item.close()));
    for (const result of results) {
      if (result.status === "rejected") console.error("释放桌宠菜单资源失败:", result.reason);
    }
  };

  try {
    // 使用原生勾选栏，保证所有缩放项的文字在各平台对齐。
    for (const value of PET_SCALE_OPTIONS) {
      const active = value === currentScale;
      items.push(await CheckMenuItem.new({
        id: `pet-scale-${value}`,
        text: `${value}x`,
        checked: active,
        action: () => actions.scale(value),
      }));
    }
    items.push(await PredefinedMenuItem.new({ item: "Separator" }));
    items.push(await CheckMenuItem.new({
      id: "pet-flip", text: "水平翻转", checked: false, action: actions.flip,
    }));
    items.push(await CheckMenuItem.new({
      id: "pet-motion", text: "漫游模式", checked: false, action: actions.motion,
    }));
    items.push(await PredefinedMenuItem.new({ item: "Separator" }));

    // ---- P4-1: 皮肤子菜单（用 MenuItem 手动 ✓ 标记，实现单选语义）----
    // Tauri 原生 CheckMenuItem 没有单选组概念，每个都是独立的多选控件。
    // 所以皮肤选择改用普通 MenuItem，文本前加 ✓ / 空格 手动对齐标记。
    if (skins.length > 0) {
      const skinItems: MenuItem[] = [];
      for (const s of skins) {
        const active = s.id === currentSkinId;
        skinItems.push(await MenuItem.new({
          id: `pet-skin-${s.id}`,
          text: `${active ? "✓ " : "   "}${s.name}`,
          action: () => actions.skin(s.id),
        }));
      }
      items.push(await Submenu.new({ text: "皮肤", items: skinItems }));
    }

    // ---- 系统入口：设置（来自注册表）+ 退出（全平台常驻右键菜单）。
    // macOS 菜单栏拥挤 / GNOME 无托盘等场景下用户可能找不到托盘图标，
    // 右键菜单作为保底入口。
    if (functions.length > 0) {
      items.push(await PredefinedMenuItem.new({ item: "Separator" }));
      for (const entry of functions) {
        items.push(await MenuItem.new({
          id: `pet-fn-${entry.label}`,
          text: entry.title,
          action: () => actions.openFunction(entry.label),
        }));
      }
    }
    items.push(await MenuItem.new({
      id: "pet-quit",
      text: "退出",
      action: actions.quit,
    }));

    menu = await Menu.new({ items });
    return { menu, items, close };
  } catch (error) {
    await close();
    throw error;
  }
}
