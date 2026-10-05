//! 桌宠自主漫游引擎。
//!
//! 单一 ticker 是窗口位置的唯一连续写入者。行为由落地、停留、行走三个阶段
//! 组成；拖拽和业务忙碌时可暂停，避免与用户或其他控制器争抢窗口位置。

use serde::Serialize;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};

#[derive(Debug, Clone, Copy, PartialEq)]
enum RoamPhase {
    Falling,
    Resting { remaining: f32 },
    Walking { remaining: f32, direction: f32 },
}

#[derive(Debug, Clone)]
struct MotionState {
    x: f32,
    y: f32,
    vy: f32,
    phase: RoamPhase,
    rng: u64,
}

impl MotionState {
    fn new(x: i32, y: i32) -> Self {
        Self {
            x: x as f32,
            y: y as f32,
            vy: 0.0,
            phase: RoamPhase::Falling,
            rng: (x as u64).wrapping_mul(31) ^ (y as u64).wrapping_mul(131) ^ 0x9E37_79B9,
        }
    }

    fn random_unit(&mut self) -> f32 {
        self.rng = self
            .rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((self.rng >> 40) as u32) as f32 / u32::MAX as f32
    }

    fn begin_rest(&mut self) {
        self.phase = RoamPhase::Resting {
            remaining: 1.4 + self.random_unit() * 2.8,
        };
    }

    fn begin_walk(&mut self) {
        let direction = if self.random_unit() < 0.5 { -1.0 } else { 1.0 };
        self.phase = RoamPhase::Walking {
            remaining: 3.5 + self.random_unit() * 5.0,
            direction,
        };
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct MotionEvent {
    moving: bool,
    direction: &'static str,
}

impl MotionEvent {
    fn from_phase(phase: RoamPhase) -> Self {
        match phase {
            RoamPhase::Walking { direction, .. } if direction < 0.0 => Self {
                moving: true,
                direction: "left",
            },
            RoamPhase::Walking { .. } => Self {
                moving: true,
                direction: "right",
            },
            _ => Self {
                moving: false,
                direction: "idle",
            },
        }
    }
}

// ============================================================================
// 多显示器漫游区域（纯几何，不含 Tauri 类型，便于单元测试）
// ============================================================================

/// 单块显示器上宠物可漫游的矩形（物理像素，左上原点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScreenBounds {
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
}

impl ScreenBounds {
    const fn new(min_x: i32, min_y: i32, max_x: i32, max_y: i32) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    /// 与横向区间 `[left, right]` 的重叠长度（<= 0 表示不重叠）。
    fn horizontal_overlap(&self, left: f32, right: f32) -> f32 {
        (self.max_x as f32).min(right) - (self.min_x as f32).max(left)
    }

    /// 点 `x` 到本屏横向区间的距离（在区间内为 0）。
    fn horizontal_distance(&self, x: f32) -> f32 {
        if x < self.min_x as f32 {
            self.min_x as f32 - x
        } else if x > self.max_x as f32 {
            x - self.max_x as f32
        } else {
            0.0
        }
    }

    /// 面积，仅用于多屏重叠/镜像时稳定择优。
    fn area(&self) -> i64 {
        (self.max_x as i64 - self.min_x as i64).max(0)
            * (self.max_y as i64 - self.min_y as i64).max(0)
    }
}

/// 多显示器组成的漫游区域。
///
/// `screens` 恒非空：`from_screens` 在列表为空时放入 fallback 屏幕。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RoamRegion {
    screens: Vec<ScreenBounds>,
}

impl RoamRegion {
    /// 由所有显示器边界构造；`screens` 为空（例如系统拒绝枚举）时退化为
    /// 单块 `fallback` 屏幕，保证宠物始终有地方可去。
    fn from_screens(screens: Vec<ScreenBounds>, fallback: ScreenBounds) -> Self {
        if screens.is_empty() {
            Self {
                screens: vec![fallback],
            }
        } else {
            Self { screens }
        }
    }

    /// 所有屏幕的并集外接矩形：(min_x, min_y, max_x, max_y)。
    fn outer_bounds(&self) -> (i32, i32, i32, i32) {
        match self.screens.split_first() {
            None => (0, 0, 0, 0),
            Some((first, rest)) => rest.iter().fold(
                (first.min_x, first.min_y, first.max_x, first.max_y),
                |(min_x, min_y, max_x, max_y), screen| {
                    (
                        min_x.min(screen.min_x),
                        min_y.min(screen.min_y),
                        max_x.max(screen.max_x),
                        max_y.max(screen.max_y),
                    )
                },
            ),
        }
    }

    /// 选中宠物所在的屏幕。
    ///
    /// 优先级：横向区间包含宠物中心 → 与宠物横向矩形重叠最多 →
    /// 横向距离最近；同级再按面积（镜像 / 重叠显示时更稳定）。
    fn screen_at(&self, center_x: f32, width: f32) -> ScreenBounds {
        let half = width.max(0.0) / 2.0;
        let (left, right) = (center_x - half, center_x + half);
        let score = |screen: &ScreenBounds| -> (u8, f32, i64) {
            let overlap = screen.horizontal_overlap(left, right);
            if center_x >= screen.min_x as f32 && center_x < screen.max_x as f32 {
                (2, overlap, screen.area())
            } else if overlap > 0.0 {
                (1, overlap, screen.area())
            } else {
                (0, -screen.horizontal_distance(center_x), screen.area())
            }
        };

        self.screens
            .iter()
            .copied()
            .max_by(|a, b| {
                let (tier_a, overlap_a, area_a) = score(a);
                let (tier_b, overlap_b, area_b) = score(b);
                tier_a
                    .cmp(&tier_b)
                    .then(
                        overlap_a
                            .partial_cmp(&overlap_b)
                            .unwrap_or(std::cmp::Ordering::Equal),
                    )
                    .then(area_a.cmp(&area_b))
            })
            // `from_screens` 保证非空；这里只是不 panic 的兜底。
            .unwrap_or(ScreenBounds::new(0, 0, 0, 0))
    }

    /// 宠物横向中心在 `center_x`、窗口尺寸 `width` × `height` 时的地面 y。
    ///
    /// 取所在屏幕的 `max_y - height`（不低于该屏 `min_y`）。宠物中心跨过
    /// 接缝后立即改用新屏幕的地面，因此各屏地面高度可以不同。
    fn floor_at(&self, center_x: f32, width: f32, height: f32) -> f32 {
        let screen = self.screen_at(center_x, width);
        (screen.max_y as f32 - height).max(screen.min_y as f32)
    }

    /// 把窗口左边界夹进并集外接矩形的横向范围 `[min_x, max_x - width]`。
    fn clamp_x(&self, x: f32, width: f32) -> f32 {
        let (min_x, _, max_x, _) = self.outer_bounds();
        let left = min_x as f32;
        let right = (max_x as f32 - width).max(left);
        x.clamp(left, right)
    }

    /// 宠物在 `direction`（+1 右 / -1 左）方向上是否有**相接**的邻屏，
    /// 可以继续走过去。
    ///
    /// 邻屏区间与本屏重叠或刚好贴边返回 true；屏幕之间留有空隙返回 false。
    fn has_walkable_neighbour(&self, center_x: f32, width: f32, direction: f32) -> bool {
        let current = self.screen_at(center_x, width);
        self.screens.iter().any(|screen| {
            if *screen == current {
                return false;
            }
            if direction < 0.0 {
                screen.min_x < current.min_x && screen.max_x >= current.min_x
            } else {
                screen.max_x > current.max_x && screen.min_x <= current.max_x
            }
        })
    }

    /// 一步行走的纯几何更新：返回 (新的窗口左边界 x, 新的方向)。
    ///
    /// 方向只在并集外边界翻转，因此相邻显示器之间的接缝不会让宠物掉头；
    /// 只有桌面不连续（屏幕之间留有空隙）时，才在本屏边缘掉头，避免走进
    /// 没有屏幕的区域。
    fn walk_step(&self, x: f32, width: f32, direction: f32, step: f32) -> (f32, f32) {
        let wanted = x + direction * step;
        let clamped = self.clamp_x(wanted, width);
        if clamped > wanted {
            return (clamped, 1.0);
        }
        if clamped < wanted {
            return (clamped, -1.0);
        }

        let half = width.max(0.0) / 2.0;
        let center_x = x + half;
        let screen = self.screen_at(center_x, width);
        let at_leading_edge = if direction < 0.0 {
            center_x - half <= screen.min_x as f32
        } else {
            center_x + half >= screen.max_x as f32
        };
        if at_leading_edge && !self.has_walkable_neighbour(center_x, width, direction) {
            (clamped, -direction)
        } else {
            (clamped, direction)
        }
    }
}

pub struct PetMotionEngine {
    enabled: Arc<AtomicBool>,
    dragging: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    state_file: PathBuf,
}

impl PetMotionEngine {
    pub fn new(
        app_handle: AppHandle,
        window_label: &str,
        fallback_size: PhysicalSize<u32>,
        state_file: PathBuf,
    ) -> Self {
        let enabled = Arc::new(AtomicBool::new(Self::load_enabled(&state_file)));
        let dragging = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let enabled_clone = Arc::clone(&enabled);
        let dragging_clone = Arc::clone(&dragging);
        let busy_clone = Arc::clone(&busy);
        let label = window_label.to_string();

        std::thread::spawn(move || {
            Self::ticker_loop(
                app_handle,
                label,
                fallback_size,
                enabled_clone,
                dragging_clone,
                busy_clone,
            );
        });

        Self {
            enabled,
            dragging,
            busy,
            state_file,
        }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if let Err(error) = Self::save_enabled(&self.state_file, on) {
            crate::plog!("[motion] 保存漫游设置失败: {error}");
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.dragging.store(paused, Ordering::Relaxed);
    }

    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::Relaxed);
    }

    fn load_enabled(state_file: &Path) -> bool {
        fs::read_to_string(state_file)
            .ok()
            .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
            .and_then(|state| {
                state
                    .get("motion_enabled")
                    .and_then(|value| value.as_bool())
            })
            .unwrap_or(false)
    }

    fn save_enabled(state_file: &Path, enabled: bool) -> Result<(), String> {
        let directory = state_file.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        let mut state = fs::read_to_string(state_file)
            .ok()
            .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        state["motion_enabled"] = serde_json::json!(enabled);
        let content = serde_json::to_vec_pretty(&state).map_err(|error| error.to_string())?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
        temporary
            .write_all(&content)
            .map_err(|error| error.to_string())?;
        temporary
            .persist(state_file)
            .map_err(|error| error.error.to_string())?;
        Ok(())
    }

    const GRAVITY: f32 = 900.0;
    const WALK_SPEED: f32 = 46.0;
    const TICK_MS: u64 = 16;

    /// 把一块显示器映射为漫游边界（物理像素，左上原点）。
    ///
    /// Tauri/wry 报告的 position/size 是 NSScreen.frame 的物理像素版本，
    /// 在 macOS 上包含顶部菜单栏和底部 Dock 的占地，不能直接当作漫游区域：
    ///
    /// - macOS：再用 AppKit 的 `NSScreen.visibleFrame` 换算，系统已自动
    ///   扣除底部 Dock（及顶部菜单栏）的占地，宠物的“地面”因此落在 Dock
    ///   上沿，不会被 Dock 遮住；Dock 调整大小/位置时每帧重新查询，结果
    ///   自动生效。
    /// - 其他平台：没有这类系统停靠区，直接使用全屏边界。
    fn screen_bounds(monitor: &tauri::Monitor) -> ScreenBounds {
        let position = monitor.position();
        let size = monitor.size();
        let full = ScreenBounds::new(
            position.x,
            position.y,
            position.x + size.width as i32,
            position.y + size.height as i32,
        );
        #[cfg(target_os = "macos")]
        {
            return macos_screen::visible_bounds((full.min_x, full.min_y, full.max_x, full.max_y))
                .map(|(min_x, min_y, max_x, max_y)| ScreenBounds::new(min_x, min_y, max_x, max_y))
                .unwrap_or(full);
        }
        #[cfg(not(target_os = "macos"))]
        full
    }

    /// 枚举失败/为空时使用的回退屏幕：当前显示器；再兜底 (0, 0, 1920, 1080)。
    fn fallback_screen(win: &WebviewWindow) -> ScreenBounds {
        win.current_monitor()
            .ok()
            .flatten()
            .map(|monitor| Self::screen_bounds(&monitor))
            .unwrap_or(ScreenBounds::new(0, 0, 1920, 1080))
    }

    /// 当前所有显示器组成的漫游区域；枚举失败时退化为当前显示器。
    fn roam_region(win: &WebviewWindow) -> RoamRegion {
        let fallback = Self::fallback_screen(win);
        let screens: Vec<ScreenBounds> = win
            .available_monitors()
            .map(|monitors| monitors.iter().map(Self::screen_bounds).collect())
            .unwrap_or_default();
        RoamRegion::from_screens(screens, fallback)
    }

    fn emit_if_changed(app: &AppHandle, previous: &mut Option<MotionEvent>, event: MotionEvent) {
        if previous.as_ref() != Some(&event) {
            let _ = app.emit("pet-motion-state", event.clone());
            *previous = Some(event);
        }
    }

    fn ticker_loop(
        app: AppHandle,
        window_label: String,
        fallback_size: PhysicalSize<u32>,
        enabled: Arc<AtomicBool>,
        dragging: Arc<AtomicBool>,
        busy: Arc<AtomicBool>,
    ) {
        let tick_duration = Duration::from_millis(Self::TICK_MS);
        let mut state: Option<MotionState> = None;
        let mut last_tick = Instant::now();
        let mut last_event: Option<MotionEvent> = None;

        loop {
            let frame_started = Instant::now();
            let dt = frame_started
                .duration_since(last_tick)
                .as_secs_f32()
                .clamp(0.0, 0.05);
            last_tick = frame_started;

            if !enabled.load(Ordering::Relaxed)
                || dragging.load(Ordering::Relaxed)
                || busy.load(Ordering::Relaxed)
            {
                state = None;
                Self::emit_if_changed(
                    &app,
                    &mut last_event,
                    MotionEvent {
                        moving: false,
                        direction: "idle",
                    },
                );
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }

            let Some(window) = app.get_webview_window(&window_label) else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            if !window.is_visible().unwrap_or(true) {
                state = None;
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }

            if state.is_none() {
                let Ok(position) = window.outer_position() else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                state = Some(MotionState::new(position.x, position.y));
            }

            let motion = state.as_mut().expect("motion state initialized");
            let region = Self::roam_region(&window);
            let size = window.outer_size().unwrap_or(fallback_size);
            let width = size.width as f32;
            let height = size.height as f32;

            // 地面按宠物当前横向中心所在的**那一块**屏幕计算，跨屏后立即
            // 生效：新地面在下方（y 更大）就走 Falling 落下去，新地面在
            // 上方（y 更小，例如该屏 Dock 占地更少）则直接贴回地面。
            let center_x = motion.x + width / 2.0;
            let screen = region.screen_at(center_x, width);
            let floor = region.floor_at(center_x, width, height);

            if motion.y < floor {
                motion.phase = RoamPhase::Falling;
                motion.vy = (motion.vy + Self::GRAVITY * dt).min(900.0);
                motion.y = (motion.y + motion.vy * dt).min(floor);
                if motion.y >= floor {
                    motion.vy = 0.0;
                    motion.begin_rest();
                }
            } else {
                motion.y = floor;
                match motion.phase {
                    RoamPhase::Falling => motion.begin_rest(),
                    RoamPhase::Resting { remaining } if remaining <= dt => {
                        motion.begin_walk();
                    }
                    RoamPhase::Resting { remaining } => {
                        motion.phase = RoamPhase::Resting {
                            remaining: remaining - dt,
                        };
                    }
                    RoamPhase::Walking {
                        remaining,
                        direction: _,
                    } if remaining <= dt => motion.begin_rest(),
                    RoamPhase::Walking {
                        remaining,
                        direction,
                    } => {
                        // 只在并集外边界掉头，因此可以走过显示器之间的接缝
                        let (next_x, next_direction) =
                            region.walk_step(motion.x, width, direction, Self::WALK_SPEED * dt);
                        motion.x = next_x;
                        motion.phase = RoamPhase::Walking {
                            remaining: remaining - dt,
                            direction: next_direction,
                        };
                    }
                }
            }

            motion.x = region.clamp_x(motion.x, width);
            motion.y = motion.y.clamp(screen.min_y as f32, floor);
            Self::emit_if_changed(&app, &mut last_event, MotionEvent::from_phase(motion.phase));

            let next = PhysicalPosition::new(motion.x.round() as i32, motion.y.round() as i32);
            if window.outer_position().ok() != Some(next) {
                let _ = window.set_position(next);
            }

            let elapsed = frame_started.elapsed();
            if elapsed < tick_duration {
                std::thread::sleep(tick_duration - elapsed);
            }
        }
    }
}

// ============================================================================
// macOS: 通过 NSScreen.visibleFrame 排除 Dock / 菜单栏占地
// ============================================================================

#[cfg(target_os = "macos")]
mod macos_screen {
    use objc2::encode::{Encode, Encoding};
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};

    // 链接 NSScreen 所在的 AppKit framework，确保类在运行时可查
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    /// 64 位 macOS 上 CGFloat 恒为 f64
    type CGFloat = f64;

    /// AppKit 几何类型。
    ///
    /// NSRect/NSPoint/NSSize 在 64 位系统上是 CGRect/CGPoint/CGSize 的
    /// typedef，因此这里按 CoreGraphics 的结构名编码，与 NSScreen 方法
    /// 在运行时中的真实类型编码 `{CGRect={CGPoint=dd}{CGSize=dd}}` 一致，
    /// msg_send! 的静态编码校验才能通过。
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: CGFloat,
        y: CGFloat,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: CGFloat,
        height: CGFloat,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    unsafe impl Encode for CGPoint {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for CGSize {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }
    unsafe impl Encode for CGRect {
        const ENCODING: Encoding =
            Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
    }

    /// 查询与 `full`（Tauri 报告的某显示器全屏物理矩形）对应的
    /// visibleFrame 物理矩形：(min_x, min_y, max_x, max_y)。
    ///
    /// ## 坐标换算原理
    /// - NSScreen 的 frame / visibleFrame 单位是**逻辑点 (point)**，
    ///   原点在屏幕**左下角**；
    /// - Tauri 的 monitor 信息单位是**物理像素**，原点在**左上角**。
    ///
    /// 因此换算分两步：
    /// 1. 乘以 `backingScaleFactor`（Retina 屏通常 2.0）把点变成像素；
    /// 2. 用「主屏高度 − 底边」把左下原点翻成左上原点。
    ///    `screens` 数组首位即带菜单栏的主屏，其 `frame.origin.y` 恒 0，
    ///    它的高度就是整个多屏桌面在逻辑点空间的垂直跨度。
    ///
    /// 屏幕匹配：`full` 的中心点落在哪块屏幕的 frame 内就用哪块，
    /// 这样窗口漫游到副屏、或 Dock 被用户移到其他屏幕时都能取对值。
    ///
    /// 注：NSScreen 按 AppKit 约定应在主线程访问；这里仅做只读的几何
    /// 查询，实践中后台线程调用是安全的（AppKit 对 screens 数组内部
    /// 有缓存），换来 ticker 架构保持简单。
    pub(super) fn visible_bounds(full: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
        unsafe {
            let cls = AnyClass::get(c"NSScreen")?;
            // NSArray<NSScreen *> *screens
            let screens: *mut AnyObject = msg_send![cls, screens];
            let count: usize = msg_send![screens, count];
            if count == 0 {
                return None;
            }

            // 主屏（screens[0]）的逻辑点高度 = 桌面垂直方向总跨度
            let primary: *mut AnyObject = msg_send![screens, firstObject];
            let primary_frame: CGRect = msg_send![primary, frame];
            let primary_height = primary_frame.size.height;

            // Tauri 全屏矩形的中心点，用于判断窗口当前在哪块屏幕
            let center_x = (full.0 + full.2) as CGFloat / 2.0;
            let center_y = (full.1 + full.3) as CGFloat / 2.0;

            for index in 0..count {
                let screen: *mut AnyObject = msg_send![screens, objectAtIndex: index];
                let frame: CGRect = msg_send![screen, frame];
                let scale: CGFloat = msg_send![screen, backingScaleFactor];

                // frame：左下原点逻辑点 → 左上原点物理像素
                let px_x = frame.origin.x * scale;
                let px_y = (primary_height - frame.origin.y - frame.size.height) * scale;
                let px_w = frame.size.width * scale;
                let px_h = frame.size.height * scale;

                let contains_center = center_x >= px_x
                    && center_x < px_x + px_w
                    && center_y >= px_y
                    && center_y < px_y + px_h;
                if !contains_center {
                    continue;
                }

                // 命中屏幕：对同屏 visibleFrame 做完全相同的换算。
                // visibleFrame 相对 frame 缩进去的部分即 Dock / 菜单栏占地。
                let visible: CGRect = msg_send![screen, visibleFrame];
                let vx = visible.origin.x * scale;
                let vy = (primary_height - visible.origin.y - visible.size.height) * scale;
                let vw = visible.size.width * scale;
                let vh = visible.size.height * scale;
                return Some((
                    vx.round() as i32,
                    vy.round() as i32,
                    (vx + vw).round() as i32,
                    (vy + vh).round() as i32,
                ));
            }
            None
        }
    }

    /// 测试辅助：返回主屏 frame 的物理像素矩形。
    ///
    /// AppKit 会把桌面坐标空间平移，使带菜单栏的主屏原点恒为 (0, 0)。
    #[cfg(test)]
    pub(super) fn primary_full_bounds() -> (i32, i32, i32, i32) {
        unsafe {
            let cls = AnyClass::get(c"NSScreen").expect("NSScreen 类应存在");
            let screens: *mut AnyObject = msg_send![cls, screens];
            let primary: *mut AnyObject = msg_send![screens, firstObject];
            let frame: CGRect = msg_send![primary, frame];
            let scale: CGFloat = msg_send![primary, backingScaleFactor];
            (
                0,
                0,
                (frame.size.width * scale).round() as i32,
                (frame.size.height * scale).round() as i32,
            )
        }
    }
}

// ============================================================================
// 单元测试
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(min_x: i32, min_y: i32, max_x: i32, max_y: i32) -> ScreenBounds {
        ScreenBounds::new(min_x, min_y, max_x, max_y)
    }

    /// 默认 fallback 为 (0, 0, 1920, 1080)，与引擎的最终兜底一致。
    fn region(screens: Vec<ScreenBounds>) -> RoamRegion {
        RoamRegion::from_screens(screens, screen(0, 0, 1920, 1080))
    }

    /// 单屏时 floor / clamp / 掉头点必须与旧的单显示器实现逐点一致。
    #[test]
    fn single_screen_matches_legacy_behaviour() {
        let (min_x, min_y, max_x, max_y) = (0_i32, 0_i32, 1920_i32, 1080_i32);
        let region = RoamRegion::from_screens(
            vec![screen(min_x, min_y, max_x, max_y)],
            screen(0, 0, 800, 600),
        );
        let (width, height) = (80.0_f32, 60.0_f32);

        assert_eq!(region.screens, vec![screen(0, 0, 1920, 1080)]);
        assert_eq!(region.outer_bounds(), (min_x, min_y, max_x, max_y));

        // 旧实现：floor = (max_y - height).max(min_y)
        let legacy_floor = (max_y as f32 - height).max(min_y as f32);
        for center_x in [
            -500.0_f32, 0.0, 500.0, 960.0, 1500.0, 1919.0, 1919.5, 2400.0,
        ] {
            assert_eq!(
                region.floor_at(center_x, width, height),
                legacy_floor,
                "center_x={center_x}"
            );
        }

        // 旧实现：x 夹在 [min_x, (max_x - width).max(min_x)]
        let legacy_clamp = |x: f32| x.clamp(min_x as f32, (max_x as f32 - width).max(min_x as f32));
        for x in [-500.0_f32, 0.0, 900.0, 1840.0, 2400.0] {
            assert_eq!(region.clamp_x(x, width), legacy_clamp(x), "x={x}");
        }

        // 旧实现：只在屏幕两端掉头
        assert_eq!(region.walk_step(0.0, width, -1.0, 10.0), (0.0, 1.0));
        assert_eq!(region.walk_step(1840.0, width, 1.0, 10.0), (1840.0, -1.0));
        assert_eq!(region.walk_step(900.0, width, 1.0, 10.0), (910.0, 1.0));
        assert_eq!(region.walk_step(900.0, width, -1.0, 10.0), (890.0, -1.0));
    }

    /// 屏幕比窗口还小 / 还矮时退化为 min_x / min_y，不产生负的可行走范围。
    #[test]
    fn degenerate_single_screen_saturates_at_min_bounds() {
        let region = region(vec![screen(100, 50, 300, 200)]);
        assert_eq!(region.clamp_x(500.0, 4000.0), 100.0);
        assert_eq!(region.clamp_x(-500.0, 4000.0), 100.0);
        assert_eq!(region.floor_at(200.0, 4000.0, 2000.0), 50.0);
        assert_eq!(region.outer_bounds(), (100, 50, 300, 200));
    }

    /// 枚举失败（空列表）时退化为 fallback 单屏。
    #[test]
    fn empty_screen_list_falls_back_to_single_screen() {
        let fallback = screen(-1920, -100, 0, 1080);
        let region = RoamRegion::from_screens(Vec::new(), fallback);

        assert_eq!(region.screens, vec![fallback]);
        assert_eq!(region.outer_bounds(), (-1920, -100, 0, 1080));

        let (width, height) = (80.0_f32, 60.0_f32);
        assert_eq!(region.floor_at(-960.0, width, height), 1020.0);
        assert_eq!(region.clamp_x(-9999.0, width), -1920.0);
        assert_eq!(region.clamp_x(9999.0, width), -80.0);
        assert_eq!(region.walk_step(-1920.0, width, -1.0, 10.0), (-1920.0, 1.0));
        assert_eq!(region.walk_step(-80.0, width, 1.0, 10.0), (-80.0, -1.0));
    }

    /// 两块并排、地面相同的屏幕：地面一致，掉头只发生在并集两端。
    #[test]
    fn side_by_side_screens_share_floor_and_outer_edges() {
        let region = region(vec![screen(0, 0, 1920, 1080), screen(1920, 0, 3840, 1080)]);
        let (width, height) = (80.0_f32, 60.0_f32);

        assert_eq!(region.outer_bounds(), (0, 0, 3840, 1080));
        assert_eq!(region.floor_at(200.0, width, height), 1020.0);
        assert_eq!(region.floor_at(2000.0, width, height), 1020.0);
        assert_eq!(region.floor_at(3600.0, width, height), 1020.0);

        assert_eq!(region.clamp_x(-10.0, width), 0.0);
        assert_eq!(region.clamp_x(9999.0, width), 3760.0);

        assert_eq!(region.walk_step(0.0, width, -1.0, 10.0), (0.0, 1.0));
        assert_eq!(region.walk_step(3760.0, width, 1.0, 10.0), (3760.0, -1.0));
        // 接缝（1920）附近不掉头
        assert_eq!(region.walk_step(1900.0, width, 1.0, 10.0), (1910.0, 1.0));
        assert_eq!(region.walk_step(1900.0, width, -1.0, 10.0), (1890.0, -1.0));
    }

    /// 两块地面高度不同的屏幕：floor_at 按宠物中心所在屏幕取值，
    /// 接缝区域也跟随中心点切换。
    #[test]
    fn floor_at_follows_the_screen_under_the_pet() {
        // 主屏可见区到 1080，副屏 Dock 占地更少、地面更低（y 更大）
        let region = region(vec![screen(0, 0, 1920, 1080), screen(1920, 0, 3840, 1200)]);
        let (width, height) = (80.0_f32, 60.0_f32);

        assert_eq!(region.floor_at(400.0, width, height), 1020.0);
        assert_eq!(region.floor_at(3000.0, width, height), 1140.0);

        // 接缝：宠物矩形同时压住两块屏，按中心点归属
        assert_eq!(region.floor_at(1880.0, width, height), 1020.0);
        assert_eq!(region.floor_at(1900.0, width, height), 1020.0);
        assert_eq!(region.floor_at(1920.0, width, height), 1140.0);
        assert_eq!(region.floor_at(1930.0, width, height), 1140.0);

        // 中心点完全离开所有屏幕时也不 panic，取最近屏幕
        assert_eq!(region.floor_at(-4000.0, width, height), 1020.0);
        assert_eq!(region.floor_at(9000.0, width, height), 1140.0);
    }

    /// 副屏在主屏左侧 / 上方（负坐标原点）时同样正确。
    #[test]
    fn negative_origin_screens_are_supported() {
        let region = region(vec![
            screen(0, 0, 1920, 1080),
            screen(-1280, 0, 0, 1024), // 左侧副屏
            screen(0, -1200, 1920, 0), // 上方副屏
        ]);
        let (width, height) = (80.0_f32, 60.0_f32);

        assert_eq!(region.outer_bounds(), (-1280, -1200, 1920, 1080));
        assert_eq!(region.floor_at(-640.0, width, height), 964.0);
        assert_eq!(region.clamp_x(-9999.0, width), -1280.0);
        assert_eq!(region.clamp_x(9999.0, width), 1840.0);

        // 左侧副屏与主屏贴边相接，可以来回走过去
        assert!(region.has_walkable_neighbour(-40.0, width, 1.0));
        assert!(!region.has_walkable_neighbour(-40.0, width, -1.0));
        assert!(region.has_walkable_neighbour(40.0, width, -1.0));
        assert!(!region.has_walkable_neighbour(40.0, width, 1.0));
    }

    /// 跨接缝行走：并集外边界之前方向不翻转。
    #[test]
    fn walking_crosses_the_seam_without_turning_around() {
        let region = region(vec![screen(0, 0, 1920, 1080), screen(1920, 0, 3840, 1080)]);
        let (width, step) = (80.0_f32, 4.0_f32);
        let outer_right = region.outer_bounds().2 as f32 - width;

        let mut x = 1600.0_f32;
        let mut direction = 1.0_f32;
        let mut flipped_early = false;
        for _ in 0..600 {
            let (next_x, next_direction) = region.walk_step(x, width, direction, step);
            if next_direction != direction && next_x < outer_right {
                flipped_early = true;
            }
            x = next_x;
            direction = next_direction;
            if direction < 0.0 {
                break;
            }
        }

        assert!(!flipped_early, "并集外边界之前不应掉头");
        assert_eq!(x, outer_right);
        assert_eq!(direction, -1.0);

        // 走过接缝两侧都在正常行走（地面正常，不会卡在屏边）
        assert_eq!(region.walk_step(1840.0, width, 1.0, step), (1844.0, 1.0));
        assert_eq!(region.walk_step(1920.0, width, 1.0, step), (1924.0, 1.0));
    }

    /// 两块屏幕之间留有空隙（桌面不连续）时不会走进没有屏幕的区域。
    #[test]
    fn screens_with_a_gap_do_not_walk_into_the_void() {
        let region = region(vec![screen(0, 0, 1920, 1080), screen(2500, 0, 4000, 1080)]);
        let (width, step) = (80.0_f32, 10.0_f32);

        assert!(!region.has_walkable_neighbour(1880.0, width, 1.0));
        // 屏幕中部没有“走到边缘”的问题，方向不变
        assert_eq!(region.walk_step(500.0, width, 1.0, step), (510.0, 1.0));
        // 到达本屏右沿即掉头，而不是继续走进 1920..2500 的空隙
        let (x, direction) = region.walk_step(1840.0, width, 1.0, step);
        assert_eq!(x, 1850.0);
        assert_eq!(direction, -1.0);
        // 反方向行走不受影响
        assert_eq!(region.walk_step(1900.0, width, -1.0, step), (1890.0, -1.0));
    }

    #[test]
    fn walking_phase_reports_direction() {
        assert_eq!(
            MotionEvent::from_phase(RoamPhase::Walking {
                remaining: 1.0,
                direction: -1.0,
            }),
            MotionEvent {
                moving: true,
                direction: "left",
            }
        );
        assert_eq!(
            MotionEvent::from_phase(RoamPhase::Resting { remaining: 1.0 }),
            MotionEvent {
                moving: false,
                direction: "idle",
            }
        );
    }

    #[test]
    fn roam_durations_are_bounded() {
        let mut state = MotionState::new(100, 200);
        state.begin_rest();
        let RoamPhase::Resting { remaining } = state.phase else {
            panic!("expected resting")
        };
        assert!((1.4..=4.2).contains(&remaining));

        state.begin_walk();
        let RoamPhase::Walking { remaining, .. } = state.phase else {
            panic!("expected walking")
        };
        assert!((3.5..=8.5).contains(&remaining));
    }

    #[test]
    fn motion_preference_preserves_other_state() {
        let directory = tempfile::tempdir().unwrap();
        let state_file = directory.path().join("state.json");
        fs::write(&state_file, r#"{"active_skin":"default"}"#).unwrap();

        PetMotionEngine::save_enabled(&state_file, true).unwrap();

        assert!(PetMotionEngine::load_enabled(&state_file));
        let state: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(state_file).unwrap()).unwrap();
        assert_eq!(state["active_skin"], "default");
    }

    /// macOS：visibleFrame 必须落在全屏 frame 内部，且顶部菜单栏 / 底部
    /// Dock 的占地被扣除。此测试真实调用 AppKit，可同时验证 msg_send!
    /// 的结构体类型编码与运行时方法签名一致（编码不匹配会直接 panic）。
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_visible_frame_avoids_dock_and_menu_bar() {
        let full = macos_screen::primary_full_bounds();
        let visible = macos_screen::visible_bounds(full);
        let Some((min_x, min_y, max_x, max_y)) = visible else {
            panic!("主屏可见区域应可查询")
        };

        // 打印物理像素矩形，直观看到菜单栏 / Dock 各扣了多少像素
        eprintln!("全屏矩形: {full:?}");
        eprintln!("可见矩形: ({min_x}, {min_y}) - ({max_x}, {max_y})");
        eprintln!(
            "顶部菜单栏占地 {}px，底部 Dock 占地 {}px",
            min_y - full.1,
            full.3 - max_y
        );

        // 可见区域必在全屏区域内部
        assert!(min_x >= full.0, "左边越界");
        assert!(max_x <= full.2, "右边越界");
        assert!(min_y >= full.1, "顶部越界");
        assert!(max_y <= full.3, "底部越界");
        // 菜单栏常驻顶部，至少顶部一定会被扣除
        assert!(min_y > full.1, "顶部菜单栏占地未被扣除");
        // Dock 未设置自动隐藏时，底部也应被扣除
        assert!(max_y < full.3, "底部 Dock 占地未被扣除");
    }

    /// macOS：中心点不在任何屏幕上的“假矩形”应返回 None，
    /// 调用方会回退到 Tauri 的全屏边界。
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_visible_bounds_returns_none_when_offscreen() {
        assert!(macos_screen::visible_bounds((100_000, 100_000, 100_100, 100_100)).is_none());
    }
}
