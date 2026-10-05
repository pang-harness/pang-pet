use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// Listening 状态下的空闲超时：超过该时长没有检测到语音活动则自动回到 Sleeping
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// TTS 播报后的冷却时长：给扬声器余音和房间回响留出消散时间
const COOLDOWN_DURATION: Duration = Duration::from_millis(1500);

/// TTS 播报结束后的额外静默保护期：进入 Listening 后的前 N 毫秒丢弃 STT 输入，
/// 防止 cpal 设备缓冲尾部或硬件回声被误识别成新的用户语音。
const POST_TTS_SILENCE_GUARD: Duration = Duration::from_millis(1000);

/// `pet-reaction` 事件负载 — 与前端 `reactions.ts` 的 `PetReactionPayload` 对应
#[derive(Debug, Clone, Serialize)]
struct PetReactionPayload {
    reaction: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioState {
    Sleeping,     // 正在监听唤醒词
    WakeDetected, // 已检测到唤醒词
    Listening,    // 正在录音/识别中
    Processing,   // 正在处理识别结果
    Speaking,     // 正在播放语音（TTS）
    Cooldown,     // 播报后的冷却期
    Muted,        // 静音：暂停唤醒词与语音识别
}

pub struct AudioInputService {
    state: Arc<Mutex<AudioState>>,
    muted: Arc<Mutex<bool>>,
    mic_active: Arc<AtomicBool>,
    /// 喇叭（音频输出）静音：关闭后 TTS 合成播放停止，后续扩展其他桌宠音效。
    speaker_muted: Arc<AtomicBool>,
    app_handle: AppHandle,
    last_state_change: Arc<Mutex<Instant>>,
    last_voice_activity: Arc<Mutex<Instant>>,
    /// TTS 播报结束时间戳，用于实现后 TTS 静默保护
    tts_finished_at: Arc<Mutex<Instant>>,
}

impl Clone for AudioInputService {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            muted: Arc::clone(&self.muted),
            mic_active: Arc::clone(&self.mic_active),
            speaker_muted: Arc::clone(&self.speaker_muted),
            app_handle: self.app_handle.clone(),
            last_state_change: Arc::clone(&self.last_state_change),
            last_voice_activity: Arc::clone(&self.last_voice_activity),
            tts_finished_at: Arc::clone(&self.tts_finished_at),
        }
    }
}

/// 计算给定 TTS 播报结束时间戳是否仍处于后 TTS 静默保护期内（纯函数，便于单测）
///
/// 锁中毒（Mutex 被其它线程 panic 后 poisoned）时返回 `false`，让 STT 正常处理，
/// 以"降级"方式避免拖垮整个程序——静默保护只是防自对话的软保护，不应成为崩溃点。
fn in_post_tts_silence_guard_at(tts_finished_at: &Mutex<Instant>) -> bool {
    tts_finished_at
        .lock()
        .map(|guard| guard.elapsed() < POST_TTS_SILENCE_GUARD)
        .unwrap_or(false)
}

impl AudioInputService {
    pub fn new(app_handle: AppHandle) -> Self {
        let state = Arc::new(Mutex::new(AudioState::Sleeping));
        let muted = Arc::new(Mutex::new(false));
        let last_voice_activity = Arc::new(Mutex::new(Instant::now()));
        let last_state_change = Arc::new(Mutex::new(Instant::now()));
        let tts_finished_at = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(3600)));

        // 启动空闲超时检测线程
        spawn_idle_watchdog(
            Arc::clone(&state),
            Arc::clone(&muted),
            Arc::clone(&last_voice_activity),
            Arc::clone(&last_state_change),
            app_handle.clone(),
        );

        Self {
            state,
            muted,
            mic_active: Arc::new(AtomicBool::new(true)),
            speaker_muted: Arc::new(AtomicBool::new(false)),
            app_handle,
            last_state_change,
            last_voice_activity,
            tts_finished_at,
        }
    }

    pub fn get_state(&self) -> AudioState {
        *self.state.lock().unwrap()
    }

    pub fn is_muted(&self) -> bool {
        *self.muted.lock().unwrap()
    }

    // 记录麦克风应处于启用/停用状态，供采集线程据此暂停/恢复采集流
    pub fn set_mic_active(&self, active: bool) {
        self.mic_active.store(active, Ordering::Relaxed);
    }

    pub fn mic_active(&self) -> bool {
        self.mic_active.load(Ordering::Relaxed)
    }

    /// 标记 TTS 播报刚结束，启动后 TTS 静默保护计时
    /// 锁中毒时忽略写入并继续运行（静默保护只是软保护，不应成为崩溃点）。
    pub fn mark_tts_finished(&self) {
        let _ = self
            .tts_finished_at
            .lock()
            .map(|mut guard| *guard = Instant::now());
    }

    /// 当前是否处于 TTS 播报后的静默保护期内（保护期内丢弃 STT 输入）
    pub fn in_post_tts_silence_guard(&self) -> bool {
        in_post_tts_silence_guard_at(&self.tts_finished_at)
    }

    pub fn set_muted(&self, muted: bool) {
        // 先更新静音标志，再落到目标状态，避免 set_state 的静音守卫反复覆盖
        *self.muted.lock().unwrap() = muted;
        if muted {
            self.set_state_inner(AudioState::Muted);
        } else {
            self.set_state(AudioState::Sleeping);
        }
    }

    /// 喇叭静音切换：关闭后阻断 TTS 播放与所有桌宠音效。
    pub fn set_speaker_muted(&self, muted: bool) {
        self.speaker_muted.store(muted, Ordering::SeqCst);
    }

    /// 当前是否喇叭静音。
    pub fn is_speaker_muted(&self) -> bool {
        self.speaker_muted.load(Ordering::SeqCst)
    }

    /// 通知有语音活动（检测到说话），重置空闲计时器
    pub fn notify_voice_activity(&self) {
        *self.last_voice_activity.lock().unwrap() = Instant::now();
    }

    pub fn set_state(&self, new_state: AudioState) {
        // 静音守卫：静音期间不允许离开 Muted 状态（防止 stop_stt/start_stt/冷却 把状态切走）
        if self.is_muted() {
            return;
        }
        self.set_state_inner(new_state);
    }

    fn set_state_inner(&self, new_state: AudioState) {
        let mut state_guard = self.state.lock().unwrap();
        if *state_guard != new_state {
            let old_state = *state_guard;
            *state_guard = new_state;
            *self.last_state_change.lock().unwrap() = Instant::now();

            // 进入 Listening 时重置空闲计时器，确保从唤醒时刻开始计时
            if new_state == AudioState::Listening {
                *self.last_voice_activity.lock().unwrap() = Instant::now();
            }

            // 通知前端状态变更
            let _ = self.app_handle.emit("audio-state-changed", new_state);

            // 同步发射语义 Reaction 事件，驱动宠物的 CSS 动画和气泡
            self.emit_pet_reaction(new_state);

            crate::plog!("Audio state changed: {:?} -> {:?}", old_state, new_state);
        }
    }

    /// 根据音频状态发射 `pet-reaction` 事件
    fn emit_pet_reaction(&self, state: AudioState) {
        let payload = match state {
            AudioState::WakeDetected => PetReactionPayload {
                reaction: "waving".into(),
                message: None,
            },
            AudioState::Listening => PetReactionPayload {
                reaction: "listening".into(),
                message: None,
            },
            AudioState::Processing => PetReactionPayload {
                reaction: "thinking".into(),
                message: None,
            },
            AudioState::Speaking => PetReactionPayload {
                reaction: "speaking".into(),
                message: None,
            },
            AudioState::Sleeping => PetReactionPayload {
                reaction: "idle".into(),
                message: None,
            },
            // Cooldown / Muted 不改变当前 reaction
            _ => return,
        };
        let _ = self.app_handle.emit("pet-reaction", payload);
    }

    pub fn enter_cooldown(&self) {
        self.set_state(AudioState::Cooldown);
        // 注意：不在冷却开始时调用 mark_tts_finished()。后 TTS 静默保护要在真正
        // 进入 Listening 的瞬间再武装（下方线程切回状态时重置 tts_finished_at），
        // 否则 1s 保护窗口会落在 Cooldown 段——该状态期间 STT 不运行、guard 永不被查询。
        let app_handle = self.app_handle.clone();
        let service_state = Arc::clone(&self.state);
        let muted = Arc::clone(&self.muted);
        let last_state_change = Arc::clone(&self.last_state_change);
        let tts_finished_at = Arc::clone(&self.tts_finished_at);

        std::thread::spawn(move || {
            std::thread::sleep(COOLDOWN_DURATION);
            let mut state_guard = service_state.lock().unwrap();
            // 对话窗口负责在关闭或手动停止时切回 Sleeping。
            if *state_guard == AudioState::Cooldown {
                // 静音期间冷却结束也回到 Muted，避免误恢复唤醒监听
                let target = if *muted.lock().unwrap() {
                    AudioState::Muted
                } else {
                    AudioState::Listening
                };
                *state_guard = target;
                *last_state_change.lock().unwrap() = Instant::now();
                // 重置后 TTS 静默保护计时：进入 Listening/Muted 后的头 POST_TTS_SILENCE_GUARD
                // 毫秒内丢弃 STT 输入，防止扬声器尾奏/回响被误识别成新一轮自对话。
                let _ = tts_finished_at
                    .lock()
                    .map(|mut guard| *guard = Instant::now());
                let _ = app_handle.emit("audio-state-changed", target);
                crate::plog!("Audio state changed to: {:?} (after cooldown)", target);
            }
        });
    }
}

/// 空闲超时守护线程：Listening 状态下长时间无语音活动则自动回到 Sleeping
fn spawn_idle_watchdog(
    state: Arc<Mutex<AudioState>>,
    muted: Arc<Mutex<bool>>,
    last_voice_activity: Arc<Mutex<Instant>>,
    last_state_change: Arc<Mutex<Instant>>,
    app_handle: AppHandle,
) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(2));

            // 静音时跳过检测
            if *muted.lock().unwrap() {
                continue;
            }

            let current_state = *state.lock().unwrap();
            if current_state != AudioState::Listening {
                continue;
            }

            let idle_duration = last_voice_activity.lock().unwrap().elapsed();
            if idle_duration >= IDLE_TIMEOUT {
                let mut state_guard = state.lock().unwrap();
                // 双重检查，避免在获取锁的过程中状态已变化
                if *state_guard == AudioState::Listening {
                    *state_guard = AudioState::Sleeping;
                    *last_state_change.lock().unwrap() = Instant::now();
                    let _ = app_handle.emit("audio-state-changed", AudioState::Sleeping);
                    // 发射 idle reaction
                    let _ = app_handle.emit(
                        "pet-reaction",
                        PetReactionPayload {
                            reaction: "idle".into(),
                            message: None,
                        },
                    );
                    crate::plog!(
                        "[Audio] idle timeout ({:?}), auto back to Sleeping",
                        IDLE_TIMEOUT
                    );
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{in_post_tts_silence_guard_at, Duration, Instant, Mutex};

    /// 验证后 TTS 静默保护逻辑：mark_tts_finished 对应的时间戳设置后立即进入保护期，
    /// 超过 POST_TTS_SILENCE_GUARD 后自动失效。这对应 enter_cooldown / cancel_tts
    /// 切回 Listening 时靠重置 tts_finished_at 丢弃扬声器尾奏的关键行为。
    #[test]
    fn post_tts_silence_guard_turns_on_then_off() {
        // 模拟：初始时间戳已是 1 小时前（等价于新服务实例的初始值）
        let finished_at = Mutex::new(Instant::now() - Duration::from_secs(3600));
        assert!(!in_post_tts_silence_guard_at(&finished_at));

        // 等价于 mark_tts_finished() 重置时间戳，立即进入保护期
        *finished_at.lock().unwrap() = Instant::now();
        assert!(in_post_tts_silence_guard_at(&finished_at));

        // 等待超过保护窗口后保护失效
        std::thread::sleep(super::POST_TTS_SILENCE_GUARD + Duration::from_millis(50));
        assert!(!in_post_tts_silence_guard_at(&finished_at));
    }
}
