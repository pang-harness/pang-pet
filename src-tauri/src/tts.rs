use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsMatchaModelConfig,
    OfflineTtsVitsModelConfig,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

/// 最近一次 TTS 播放的结构化结果标识。对应 `#[serde(rename_all = "camelCase")]` 输出到前端。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TtsPlayState {
    /// 尚无任何播放记录（默认态）。
    Idle,
    /// 正在播放。
    Playing,
    /// 播放完成（成功）。
    Finished,
    /// 合成或播放失败。
    Failed,
}

/// 最近一次 TTS 播放的结构化结果，替代单纯的 `Result<(), String>` 供诊断/展示使用。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsPlayResult {
    /// 触发本次播放的引擎（matcha / melo / piper）。
    pub engine: String,
    /// 音频输出采样率（Hz）。
    pub sample_rate: u32,
    /// 本次播放时长（秒）。
    pub duration_secs: f32,
    /// 播放状态。
    pub state: TtsPlayState,
    /// 失败时的错误分类码；成功或未失败时为 `None`。
    pub error_code: Option<String>,
}

/// 可选用的离线 TTS 引擎。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsEngine {
    /// Matcha(声学模型) + Vocos(声码器)，中文专精，音质自然。
    Matcha,
    /// VITS + MeloTTS（中英混读），中文发音自然，44.1kHz 采样。
    Melo,
    /// VITS-Piper（zh_CN-huayan 中文男声），espeak-ng 音素化，轻量。
    Piper,
}

impl TtsEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            TtsEngine::Matcha => "matcha",
            TtsEngine::Melo => "melo",
            TtsEngine::Piper => "piper",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "matcha" => Some(TtsEngine::Matcha),
            "melo" => Some(TtsEngine::Melo),
            "piper" => Some(TtsEngine::Piper),
            _ => None,
        }
    }
}

impl Default for TtsEngine {
    fn default() -> Self {
        TtsEngine::Melo
    }
}

#[derive(Clone)]
pub struct TtsService {
    tts: Arc<Mutex<Option<OfflineTts>>>,
    engine: Arc<Mutex<TtsEngine>>,
    /// 模型根目录；首次 speak 时按需加载，避免启动时加载数百 MB。
    models_dir: Arc<Mutex<Option<PathBuf>>>,
    playback_generation: Arc<AtomicU64>,
    /// 流式播放队列：ACP 流式 token 按句切片后进入此队列串行播放。
    queue_tx: Arc<Mutex<Option<Sender<TtsCommand>>>>,
    /// 队列代纪元：cancel 时自增，worker 丢弃早于当前纪元的任务；
    /// 同时作为"流式会话"的区分 — 新一轮 begin_stream 会自增并丢弃旧句。
    queue_epoch: Arc<AtomicU64>,
    /// 入队但尚未处理完的句子数：归零 + 刚播完 → 触发 on_idle（Cooldown）。
    pending_count: Arc<AtomicU64>,
    /// 队列空闲回调（如触发 AudioInputService 进入 Cooldown）。
    on_idle: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    /// 最近一次合成/播放的结构化结果，供查询命令返回给前端用于诊断与展示。
    last_result: Arc<Mutex<Option<TtsPlayResult>>>,
}

/// Worker 线程指令：队列化的流式播放协议。
enum TtsCommand {
    /// 入队一段文本；epoch 不匹配时丢弃，确保 cancel 后旧句不再合成。
    Speak { text: String, epoch: u64 },
    /// 停机信号（当前未使用，预留给进程退出清理）。
    #[allow(dead_code)]
    Shutdown,
}

impl TtsService {
    pub fn new() -> Self {
        Self {
            tts: Arc::new(Mutex::new(None)),
            engine: Arc::new(Mutex::new(TtsEngine::default())),
            models_dir: Arc::new(Mutex::new(None)),
            playback_generation: Arc::new(AtomicU64::new(0)),
            queue_tx: Arc::new(Mutex::new(None)),
            queue_epoch: Arc::new(AtomicU64::new(0)),
            pending_count: Arc::new(AtomicU64::new(0)),
            on_idle: Arc::new(Mutex::new(None)),
            last_result: Arc::new(Mutex::new(None)),
        }
    }

    /// 返回最近一次播放的结构化结果（含引擎/采样率/时长/状态/错误码）。
    /// 尚未播放过时返回 `Idle` 状态的占位结果。
    pub fn last_result(&self) -> TtsPlayResult {
        self.last_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or(TtsPlayResult {
                engine: self.current_engine().as_str().to_string(),
                sample_rate: 0,
                duration_secs: 0.0,
                state: TtsPlayState::Idle,
                error_code: None,
            })
    }

    /// 注册队列空闲回调：worker 把队列排空且刚播完一段时触发一次。
    /// 用来让 AudioInputService 从 Speaking 进入 Cooldown。
    pub fn set_on_idle<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        *self.on_idle.lock().unwrap() = Some(Arc::new(callback));
    }

    /// 播放完成后扣减 pending_count 并在计数归零时触发 on_idle。
    /// `pre_epoch` 用于外部已自增的 epoch（如预合成失败时提前扣减）。
    fn decrement_pending(&self, epoch: u64) {
        let mut should_idle = false;
        loop {
            let current = self.pending_count.load(Ordering::SeqCst);
            if current == 0 {
                break; // 已被外部清零（cancel）
            }
            if self
                .pending_count
                .compare_exchange(current, current - 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                should_idle =
                    current == 1 && epoch == self.queue_epoch.load(Ordering::SeqCst);
                break;
            }
        }
        if should_idle {
            if let Some(cb) = self.on_idle.lock().unwrap().clone() {
                cb();
            }
        }
    }

    /// 懒启动 worker 线程并返回命令发送端。
    fn ensure_worker(&self) -> Sender<TtsCommand> {
        let mut guard = self.queue_tx.lock().unwrap();
        if let Some(tx) = guard.as_ref() {
            return tx.clone();
        }
        let (tx, rx) = mpsc::channel::<TtsCommand>();
        let service = self.clone();
        std::thread::spawn(move || {
            let mut pre_synth: Option<(Vec<f32>, u32, u64, u64)> = None; // (samples, rate, gen, epoch)
            loop {
                // 若有上一轮预合成的音频，先播放它（epoch 不匹配则丢弃并扣减计数）
                if let Some((next_samples, next_rate, next_gen, next_epoch)) = pre_synth.take() {
                    let cur_epoch = service.queue_epoch.load(Ordering::SeqCst);
                    if next_epoch != cur_epoch {
                        // 预合成的音频对应的 epoch 已过期（如被 cancel），清理计数
                        service.decrement_pending(next_epoch);
                    } else {
                        // 记录 Playing 状态
                        {
                            let duration = next_samples.len() as f32 / next_rate as f32;
                            service.record_result(next_rate, duration, TtsPlayState::Playing, None);
                        }
                        // 播放预合成音频；播放期间继续预取再下一句
                        match service.play_with_preload(
                            &next_samples,
                            next_rate,
                            next_gen,
                            Some(&rx),
                        ) {
                            Ok((maybe_cmd, pre_synth_audio)) => {
                                let duration = next_samples.len() as f32 / next_rate as f32;
                                service.record_result(next_rate, duration, TtsPlayState::Finished, None);
                                service.decrement_pending(next_epoch);
                                // 优先使用后台合成线程返回的预合成音频
                                if let Some((s, r, ep)) = pre_synth_audio {
                                    if ep == service.queue_epoch.load(Ordering::SeqCst) {
                                        let gen = service.playback_generation.fetch_add(1, Ordering::SeqCst) + 1;
                                        pre_synth = Some((s, r, gen, ep));
                                        continue; // 继续播放预合成
                                    } else {
                                        service.decrement_pending(ep);
                                    }
                                }
                                // 若播放期间又预取到命令（且无预合成结果），走旧路径
                                if let Some(TtsCommand::Speak { text, epoch }) = maybe_cmd {
                                    if pre_synth.is_none() && epoch == service.queue_epoch.load(Ordering::SeqCst) {
                                        match service.synth_audio(&text, epoch) {
                                            Ok((s, r, g)) => {
                                                pre_synth = Some((s, r, g, epoch));
                                                continue;
                                            }
                                            Err(e) => {
                                                service.decrement_pending(epoch);
                                                crate::plog!("[Pang] TTS 预合成失败: {}", e);
                                            }
                                        }
                                    } else if pre_synth.is_none() {
                                        service.decrement_pending(epoch);
                                    }
                                }
                            }
                            Err(e) => {
                                let duration = next_samples.len() as f32 / next_rate as f32;
                                service.record_result(
                                    next_rate, duration, TtsPlayState::Failed,
                                    Some(crate::tts::classify_play_error(&e)),
                                );
                                crate::plog!("[Pang] TTS 流式播放失败: {}", e);
                            }
                        }
                        continue; // 回到循环头看是否还有预合成
                    }
                }

                // 无预合成可用，阻塞等待新命令
                let cmd = match rx.recv() {
                    Ok(cmd) => cmd,
                    Err(_) => break,
                };
                match cmd {
                    TtsCommand::Speak { text, epoch } => {
                        let current_epoch = service.queue_epoch.load(Ordering::SeqCst);
                        if epoch != current_epoch {
                            continue;
                        }
                        // 合成当前句
                        let (samples, rate, gen) = match service.synth_audio(&text, epoch) {
                            Ok(v) => v,
                            Err(e) => {
                                crate::plog!("[Pang] TTS 合成失败: {}", e);
                                service.decrement_pending(epoch);
                                continue;
                            }
                        };
                        // 记录 Playing
                        {
                            let duration = samples.len() as f32 / rate as f32;
                            service.record_result(rate, duration, TtsPlayState::Playing, None);
                        }
                        // 播放并预取下一句
                        match service.play_with_preload(&samples, rate, gen, Some(&rx)) {
                            Ok((maybe_cmd, pre_synth_audio)) => {
                                let duration = samples.len() as f32 / rate as f32;
                                service.record_result(rate, duration, TtsPlayState::Finished, None);
                                service.decrement_pending(epoch);
                                // 优先使用后台合成的结果
                                if let Some((s, r, ep)) = pre_synth_audio {
                                    if ep == service.queue_epoch.load(Ordering::SeqCst) {
                                        let gen = service.playback_generation.fetch_add(1, Ordering::SeqCst) + 1;
                                        pre_synth = Some((s, r, gen, ep));
                                    } else {
                                        service.decrement_pending(ep);
                                    }
                                }
                                // 若无预合成结果但有命令，走旧同步合成路径
                                if let Some(TtsCommand::Speak { text: next_text, epoch: next_epoch }) = maybe_cmd {
                                    if pre_synth.is_none() && next_epoch == service.queue_epoch.load(Ordering::SeqCst) {
                                        match service.synth_audio(&next_text, next_epoch) {
                                            Ok((s, r, g)) => pre_synth = Some((s, r, g, next_epoch)),
                                            Err(e) => {
                                                service.decrement_pending(next_epoch);
                                                crate::plog!("[Pang] TTS 预合成失败: {}", e);
                                            }
                                        }
                                    } else if pre_synth.is_none() {
                                        service.decrement_pending(next_epoch);
                                    }
                                }
                            }
                            Err(e) => {
                                let duration = samples.len() as f32 / rate as f32;
                                service.record_result(
                                    rate, duration, TtsPlayState::Failed,
                                    Some(crate::tts::classify_play_error(&e)),
                                );
                                crate::plog!("[Pang] TTS 流式播放失败: {}", e);
                            }
                        }
                    }
                    TtsCommand::Shutdown => break,
                }
            }
        });
        *guard = Some(tx.clone());
        tx
    }

    /// 记录模型根目录供懒加载使用；不立即加载模型。
    pub fn bind_models_dir(&self, models_dir: &Path) {
        *self.models_dir.lock().unwrap() = Some(models_dir.to_path_buf());
    }

    /// 仅设置当前引擎偏好（用于恢复持久化选择），不加载模型。
    /// 真正加载发生在首次 [`Self::speak`] 时。
    pub fn set_engine(&self, engine: TtsEngine) {
        *self.engine.lock().unwrap() = engine;
    }

    /// 当前生效的引擎（读取失败时回退默认值）。
    pub fn current_engine(&self) -> TtsEngine {
        *self.engine.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 按指定引擎重新加载模型。切换前会中断正在播放的语音。
    pub fn load_engine(&self, models_dir: &Path, engine: TtsEngine) -> Result<()> {
        let config = build_engine_config(models_dir, engine)?;
        let tts = OfflineTts::create(&config).ok_or_else(|| anyhow!("初始化 TTS 引擎失败"))?;
        *self.tts.lock().unwrap() = Some(tts);
        *self.engine.lock().unwrap() = engine;
        *self.models_dir.lock().unwrap() = Some(models_dir.to_path_buf());
        Ok(())
    }

    /// 懒加载：首次 speak 时若模型未加载，尝试用已绑定的模型目录与当前引擎加载。
    fn ensure_loaded(&self) -> Result<()> {
        if self.tts.lock().unwrap().is_some() {
            return Ok(());
        }
        let models_dir = self
            .models_dir
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("TTS 模型目录未绑定，无法加载"))?;
        let engine = *self.engine.lock().unwrap();
        self.load_engine(&models_dir, engine)
    }

    pub fn cancel(&self) {
        // 中断当前 cpal 播放流
        self.playback_generation.fetch_add(1, Ordering::SeqCst);
        // 自增 epoch 让队列中未处理的旧句被丢弃
        self.queue_epoch.fetch_add(1, Ordering::SeqCst);
        // 清零待处理计数：worker 在跑的那一句完成后不会再触发 on_idle
        self.pending_count.store(0, Ordering::SeqCst);
    }

    /// 开启一轮流式播放会话：清空旧队列并建立新纪元。
    /// 调用方（如 ACP 流式回复开始）在送入第一个句子前调用。
    pub fn begin_stream(&self) {
        self.cancel();
        // worker 懒启动：首次 enqueue 时才建线程，这里不强制
    }

    /// 向当前流式会话追加一句待播文本。epoch 不匹配时丢弃。
    /// 空串/纯标点直接跳过，不计入 pending_count。
    pub fn enqueue(&self, text: &str) -> Result<()> {
        let clean = sanitize_text(text);
        if clean.trim().is_empty() {
            return Ok(());
        }
        self.ensure_loaded()?;
        let tx = self.ensure_worker();
        let epoch = self.queue_epoch.load(Ordering::SeqCst);
        self.pending_count.fetch_add(1, Ordering::SeqCst);
        tx.send(TtsCommand::Speak { text: clean, epoch })
            .map_err(|_| anyhow!("TTS 队列已关闭"))?;
        Ok(())
    }

    /// 结束流式会话标记位（当前仅文档用途，预留未来需要显式 flush 的扩展）。
    pub fn end_stream(&self) {
        // 当前实现不需要显式动作：worker 把 pending_count 扣到 0 时自动触发 on_idle。
    }

    /// 仅合成，不播放。返回 (音频采样, 采样率, generation)。
    fn synth_audio(&self, clean_text: &str, epoch: u64) -> Result<(Vec<f32>, u32, u64)> {
        let generation = self.playback_generation.fetch_add(1, Ordering::SeqCst) + 1;

        let (samples, sample_rate) = {
            let tts_guard = self
                .tts
                .lock()
                .map_err(|_| anyhow!("TTS 引擎状态异常，请重启应用"))?;
            let tts = tts_guard
                .as_ref()
                .ok_or_else(|| anyhow!("TTS 引擎未加载"))?;
            let gen_config = GenerationConfig {
                speed: 1.0,
                sid: self.active_sid(),
                ..Default::default()
            };
            if epoch != self.queue_epoch.load(Ordering::SeqCst) {
                return Err(anyhow!("epoch expired"));
            }
            let cb: Option<fn(&[f32], f32) -> bool> = None;
            let audio = tts
                .generate_with_config(clean_text, &gen_config, cb)
                .ok_or_else(|| anyhow!("生成音频失败"))?;
            (audio.samples().to_vec(), audio.sample_rate() as u32)
        };

        Ok((samples, sample_rate, generation))
    }

    /// 合成+播放（无预加载）。内部直接调 synth_audio + play_with_preload(None)。
    fn synth_and_play(&self, clean_text: &str, epoch: u64) -> Result<()> {
        let (samples, sample_rate, generation) = self.synth_audio(clean_text, epoch)?;

        // 记录"正在播放"状态
        {
            let duration = samples.len() as f32 / sample_rate as f32;
            self.record_result(sample_rate, duration, TtsPlayState::Playing, None);
        }

        match self.play_with_preload(&samples, sample_rate, generation, None) {
            Ok((_cmd, _pre_synth)) => {
                let duration = samples.len() as f32 / sample_rate as f32;
                self.record_result(sample_rate, duration, TtsPlayState::Finished, None);
                Ok(())
            }
            Err(e) => {
                let duration = samples.len() as f32 / sample_rate as f32;
                self.record_result(
                    sample_rate,
                    duration,
                    TtsPlayState::Failed,
                    Some(crate::tts::classify_play_error(&e)),
                );
                Err(anyhow!("音频播放异常: {e}"))
            }
        }
    }

    /// 记录一次 `synth_and_play` 的最终结果（引擎恒为当前生效引擎）。
    fn record_result(
        &self,
        _sample_rate: u32,
        duration_secs: f32,
        state: TtsPlayState,
        error_code: Option<String>,
    ) {
        let result = TtsPlayResult {
            engine: self.current_engine().as_str().to_string(),
            sample_rate: _sample_rate,
            duration_secs,
            state,
            error_code,
        };
        *self.last_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    }

    /// 当前引擎默认采用的音色编号（speaker id）。
    ///
    /// 当前各引擎均为单音色：Matcha / Melo / Piper 固定一个音色，sid 都会被忽略，填 0 即可。
    fn active_sid(&self) -> i32 {
        0
    }

    /// 后台合成：在独立线程中执行 TTS 合成，返回 JoinHandle。
    /// 用于在播放当前句的同时并行合成下一句，消除句间停顿。
    /// 注意：不在后台线程中操作 playback_generation，避免干扰当前播放
    /// 的取消检测。generation 在播放时由 worker 主线程分配。
    fn spawn_background_synth(
        tts: Arc<Mutex<Option<OfflineTts>>>,
        queue_epoch: Arc<AtomicU64>,
        sid: i32,
        text: String,
        epoch: u64,
    ) -> std::thread::JoinHandle<Result<(Vec<f32>, u32)>> {
        std::thread::spawn(move || {
            let (samples, sample_rate) = {
                let tts_guard = tts.lock().map_err(|_| anyhow!("TTS 引擎状态异常"))?;
                let tts = tts_guard
                    .as_ref()
                    .ok_or_else(|| anyhow!("TTS 引擎未加载"))?;
                let gen_config = GenerationConfig {
                    speed: 1.0,
                    sid,
                    ..Default::default()
                };
                if epoch != queue_epoch.load(Ordering::SeqCst) {
                    return Err(anyhow!("epoch expired"));
                }
                let cb: Option<fn(&[f32], f32) -> bool> = None;
                let audio = tts
                    .generate_with_config(&text, &gen_config, cb)
                    .ok_or_else(|| anyhow!("生成音频失败"))?;
                (audio.samples().to_vec(), audio.sample_rate() as u32)
            };
            Ok((samples, sample_rate))
        })
    }

    /// 播放音频。若提供 rx，则在播放等待期间通过 recv_timeout 预取下一句命令，
    /// 并启动后台合成线程，与当前播放并行。播放结束后 join 合成线程获取结果。
    /// 返回 `(预取到的命令, 后台合成的音频)`，其中合成音频的 (samples, rate, gen, epoch)。
    fn play_with_preload(
        &self,
        samples: &[f32],
        source_rate: u32,
        generation: u64,
        rx: Option<&mpsc::Receiver<TtsCommand>>,
    ) -> Result<(Option<TtsCommand>, Option<(Vec<f32>, u32, u64)>)> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("找不到默认音频输出设备"))?;
        let output_config = device.default_output_config()?;
        let sample_format = output_config.sample_format();
        let config = output_config.config();
        let output_rate = config.sample_rate.0;
        let channels = config.channels as usize;
        let samples = Arc::new(resample_linear(samples, source_rate, output_rate));

        crate::plog!(
            "[Pang] TTS 输出: {}Hz -> {}Hz, {} 声道, {:?}",
            source_rate,
            output_rate,
            channels,
            sample_format
        );

        let stream = match sample_format {
            SampleFormat::F32 => self.build_stream::<f32>(
                &device,
                &config,
                Arc::clone(&samples),
                channels,
                generation,
            )?,
            SampleFormat::I16 => self.build_stream::<i16>(
                &device,
                &config,
                Arc::clone(&samples),
                channels,
                generation,
            )?,
            SampleFormat::U16 => self.build_stream::<u16>(
                &device,
                &config,
                Arc::clone(&samples),
                channels,
                generation,
            )?,
            format => return Err(anyhow!("暂不支持音频输出格式 {format:?}")),
        };
        stream.play()?;

        let duration_secs = samples.len() as f32 / output_rate as f32;
        let steps = (duration_secs * 20.0).ceil() as u32;
        crate::plog!(
            "[Pang] TTS 播放等待: 采样={}, 时长={:.3}s, steps={}, gen={}",
            samples.len(),
            duration_secs,
            steps,
            generation
        );

        let mut pre_cmd: Option<TtsCommand> = None;
        let mut synth_epoch: Option<u64> = None;
        let mut synth_handle: Option<std::thread::JoinHandle<Result<(Vec<f32>, u32)>>> = None;
        for i in 0..steps {
            let cur_gen = self.playback_generation.load(Ordering::Relaxed);
            if cur_gen != generation {
                crate::plog!(
                    "[Pang] TTS 播放中断: gen 不匹配 (期望={}, 当前={}), step={}/{}",
                    generation,
                    cur_gen,
                    i,
                    steps
                );
                break; // 被取消
            }
            // 播放等待期间尝试预取下一句（仅当 rx 提供且尚未预取到命令时）
            if let Some(ref rx) = rx {
                if pre_cmd.is_none() {
                    if let Ok(cmd) = rx.recv_timeout(std::time::Duration::from_millis(50)) {
                        // 收到 Speak 命令时立即后台启动合成，与当前播放并行
                        if let TtsCommand::Speak { ref text, epoch } = cmd {
                            synth_epoch = Some(epoch);
                            synth_handle = Some(Self::spawn_background_synth(
                                Arc::clone(&self.tts),
                                Arc::clone(&self.queue_epoch),
                                self.active_sid(),
                                text.clone(),
                                epoch,
                            ));
                            crate::plog!("[Pang] TTS 预取并行合成: epoch={}", epoch);
                        }
                        pre_cmd = Some(cmd);
                        // 不休眠继续等待当前播放完成
                        continue;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        // 丢弃 stream，停止播放
        drop(stream);

        // Join 后台合成线程，拿到预合成的音频（不含 gen，播放时由 worker 分配）
        let pre_synth = synth_handle
            .and_then(|h| {
                match h.join() {
                    Ok(Ok((samples, rate))) => {
                        crate::plog!("[Pang] TTS 后台合成完成: {} 采样", samples.len());
                        Some((samples, rate, synth_epoch?))
                    }
                    Ok(Err(e)) => {
                        crate::plog!("[Pang] TTS 后台合成失败: {}", e);
                        None
                    }
                    Err(_) => {
                        crate::plog!("[Pang] TTS 后台合成线程 panic");
                        None
                    }
                }
            });

        Ok((pre_cmd, pre_synth))
    }

    fn build_stream<T>(
        &self,
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        samples: Arc<Vec<f32>>,
        channels: usize,
        generation: u64,
    ) -> Result<cpal::Stream>
    where
        T: SizedSample + FromSample<f32>,
    {
        let playback_generation = Arc::clone(&self.playback_generation);
        let mut frame_index = 0usize;
        Ok(device.build_output_stream(
            config,
            move |output: &mut [T], _: &cpal::OutputCallbackInfo| {
                let cancelled = playback_generation.load(Ordering::Relaxed) != generation;
                for frame in output.chunks_mut(channels) {
                    let value = if cancelled {
                        0.0
                    } else {
                        samples.get(frame_index).copied().unwrap_or(0.0)
                    };
                    let value = T::from_sample(value);
                    for channel in frame {
                        *channel = value;
                    }
                    frame_index += 1;
                }
            },
            |error| crate::plog!("[Pang] TTS 音频输出错误: {}", error),
            None,
        )?)
    }
}

// ---------------------------------------------------------------------------
// 引擎配置构建
// ---------------------------------------------------------------------------

/// 根据引擎类型在当前模型根目录下装配 sherpa-onnx 的模型配置。
fn build_engine_config(models_dir: &Path, engine: TtsEngine) -> Result<OfflineTtsConfig> {
    let mut config = OfflineTtsConfig::default();
    config.model.num_threads = 1;
    config.model.debug = false;
    config.model.provider = Some("cpu".to_string());

    match engine {
        TtsEngine::Matcha => {
            let matcha_dir = models_dir.join("matcha-icefall-zh-baker");
            let vocos_dir = models_dir.join("vocos-22khz-univ");
            config.model.matcha = OfflineTtsMatchaModelConfig {
                acoustic_model: Some(
                    matcha_dir
                        .join("model-steps-3.onnx")
                        .to_string_lossy()
                        .into_owned(),
                ),
                vocoder: Some(
                    vocos_dir
                        .join("vocos-22khz-univ.onnx")
                        .to_string_lossy()
                        .into_owned(),
                ),
                lexicon: Some(
                    matcha_dir
                        .join("lexicon.txt")
                        .to_string_lossy()
                        .into_owned(),
                ),
                tokens: Some(matcha_dir.join("tokens.txt").to_string_lossy().into_owned()),
                dict_dir: Some(matcha_dir.join("dict").to_string_lossy().into_owned()),
                ..Default::default()
            };
            config.rule_fsts = Some(format!(
                "{},{}",
                matcha_dir.join("phone.fst").to_string_lossy(),
                matcha_dir.join("date.fst").to_string_lossy(),
            ));
        }
        TtsEngine::Melo => {
            let dir = models_dir.join("vits-melo-tts-zh_en");
            config.model.vits = OfflineTtsVitsModelConfig {
                model: Some(dir.join("model.onnx").to_string_lossy().into_owned()),
                lexicon: Some(dir.join("lexicon.txt").to_string_lossy().into_owned()),
                tokens: Some(dir.join("tokens.txt").to_string_lossy().into_owned()),
                // MeloTTT 依赖 jieba 做中文 G2P 分词。
                dict_dir: Some(dir.join("dict").to_string_lossy().into_owned()),
                ..Default::default()
            };
            config.rule_fsts = Some(format!(
                "{},{},{},{}",
                dir.join("phone.fst").to_string_lossy(),
                dir.join("date.fst").to_string_lossy(),
                dir.join("number.fst").to_string_lossy(),
                dir.join("new_heteronym.fst").to_string_lossy(),
            ));
        }
        TtsEngine::Piper => {
            // VITS-Piper（中文男声 huayan），用 espeak-ng 做音素化，无需 lexicon/fst。
            let dir = models_dir.join("vits-piper-zh_CN-huayan-medium");
            config.model.vits = OfflineTtsVitsModelConfig {
                model: Some(
                    dir.join("zh_CN-huayan-medium.onnx")
                        .to_string_lossy()
                        .into_owned(),
                ),
                tokens: Some(dir.join("tokens.txt").to_string_lossy().into_owned()),
                // espeak-ng 音素数据目录（模型包自带）。
                data_dir: Some(
                    dir.join("espeak-ng-data").to_string_lossy().into_owned(),
                ),
                ..Default::default()
            };
        }
    }
    Ok(config)
}

fn resample_linear(samples: &[f32], source_rate: u32, target_rate: u32) -> Vec<f32> {
    if samples.is_empty() || source_rate == target_rate {
        return samples.to_vec();
    }
    let output_len = ((samples.len() as u64 * target_rate as u64) / source_rate as u64) as usize;
    let ratio = source_rate as f64 / target_rate as f64;
    (0..output_len)
        .map(|output_index| {
            let source_position = output_index as f64 * ratio;
            let left = source_position.floor() as usize;
            let right = (left + 1).min(samples.len() - 1);
            let fraction = (source_position - left as f64) as f32;
            samples[left] + (samples[right] - samples[left]) * fraction
        })
        .collect()
}

/// 依据播放错误信息返回稳定的分类错误码，供前端诊断面板做可读展示。
fn classify_play_error(err: &dyn std::fmt::Display) -> String {
    let msg = err.to_string().to_ascii_lowercase();
    if msg.contains("找不到默认音频输出设备")
        || msg.contains("default_output_device")
    {
        "output_device_unavailable".to_string()
    } else if msg.contains("sample") || msg.contains("输出格式") {
        "unsupported_output_format".to_string()
    } else {
        "output_stream_failed".to_string()
    }
}

fn sanitize_text(text: &str) -> String {
    text.replace("TTS", "语音合成")
        .replace("ACP", "智能代理")
        .chars()
        .map(|character| match character {
            '`' | '*' | '#' | '_' | '/' | '\\' | '|' | '~' | '^' | '～' => ' ',
            _ => character,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{build_engine_config, resample_linear, sanitize_text, TtsEngine, TtsService};
    use std::path::Path;

    #[test]
    fn resample_preserves_duration() {
        let input = vec![0.0; 22_050];
        let output = resample_linear(&input, 22_050, 48_000);
        assert_eq!(output.len(), 48_000);
    }

    #[test]
    fn sanitize_replaces_known_oov_tokens() {
        let output = sanitize_text("TTS / ACP ～");
        assert_eq!(output.trim(), "语音合成   智能代理");
    }

    #[test]
    fn engine_str_roundtrip_is_supported() {
        for engine in [TtsEngine::Matcha, TtsEngine::Melo, TtsEngine::Piper] {
            assert_eq!(TtsEngine::from_str(engine.as_str()), Some(engine));
        }
        assert_eq!(TtsEngine::from_str("MATCHA"), Some(TtsEngine::Matcha));
        assert_eq!(TtsEngine::from_str("Melo"), Some(TtsEngine::Melo));
        assert_eq!(TtsEngine::from_str("Piper"), Some(TtsEngine::Piper));
        assert_eq!(TtsEngine::from_str("pocket"), None);
        assert_eq!(TtsEngine::from_str("kokoro"), None);
        assert_eq!(TtsEngine::from_str("unknown"), None);
        assert_eq!(TtsEngine::default(), TtsEngine::Melo);
        // 各引擎均为单音色，默认 sid=0
        let s = TtsService::new();
        assert_eq!(s.active_sid(), 0);
    }

    #[test]
    fn engine_configs_use_correct_model_paths() {
        let root = Path::new("/fake/models");
        for engine in [TtsEngine::Matcha, TtsEngine::Melo, TtsEngine::Piper] {
            let config = build_engine_config(root, engine).expect("应能装配引擎配置");
            match engine {
                TtsEngine::Matcha => assert!(config.model.matcha.acoustic_model.is_some()),
                TtsEngine::Melo | TtsEngine::Piper => assert!(config.model.vits.model.is_some()),
            }
        }
    }

    #[test]
    #[ignore = "需要 PANG_TEST_TTS_MODEL_DIR 指向已下载的 TTS 模型根目录和可用音频设备"]
    fn native_tts_generates_and_plays() {
        let model_root =
            std::env::var("PANG_TEST_TTS_MODEL_DIR").expect("缺少 PANG_TEST_TTS_MODEL_DIR");
        let service = TtsService::new();
        // 与生产一致：绑定目录 + 设置引擎，开启流式会话后入队触发懒加载合成。
        service.bind_models_dir(Path::new(&model_root));
        service.begin_stream();
        service
            .enqueue("蓝胖子语音测试正常。")
            .expect("入队 TTS 文本");
        service.end_stream();
    }
}
