use anyhow::{anyhow, Result};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, OnlineModelConfig,
    OnlineRecognizer, OnlineRecognizerConfig, OnlineStream, OnlineTransducerModelConfig,
};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    mpsc::{self, SyncSender, TrySendError},
    Arc, Mutex,
};
use tauri::{AppHandle, Emitter};

pub type VoiceActivityCallback = Arc<dyn Fn() + Send + Sync>;

const REFINEMENT_QUEUE_CAPACITY: usize = 8;

struct RefinementJob {
    samples: Vec<f32>,
    sample_rate: u32,
    streaming_text: String,
    event: &'static str,
    generation: u64,
}

pub struct OnlineSttService {
    recognizer: Arc<OnlineRecognizer>,
    stream: Arc<Mutex<OnlineStream>>,
    refinement_tx: Option<SyncSender<RefinementJob>>,
    refinement_generation: Arc<Mutex<u64>>,
    segment_audio: Arc<Mutex<Vec<f32>>>,
    sample_rate: AtomicU32,
    app_handle: AppHandle,
    voice_activity_cb: Option<VoiceActivityCallback>,
    /// 相同的中间识别结果只发送一次，避免音频帧持续触发前端 IPC。
    last_partial: Mutex<String>,
}

impl OnlineSttService {
    pub fn new(
        app_handle: AppHandle,
        streaming_model_dir: &str,
        refinement_model_dir: &str,
        voice_activity_cb: Option<VoiceActivityCallback>,
    ) -> Result<Self> {
        let encoder_path = format!("{}/encoder.int8.onnx", streaming_model_dir);
        let decoder_path = format!("{}/decoder.onnx", streaming_model_dir);
        let joiner_path = format!("{}/joiner.int8.onnx", streaming_model_dir);
        let tokens_path = format!("{}/tokens.txt", streaming_model_dir);

        let mut config = OnlineRecognizerConfig::default();
        config.feat_config.sample_rate = 16000;
        config.feat_config.feature_dim = 80;
        config.model_config = OnlineModelConfig {
            transducer: OnlineTransducerModelConfig {
                encoder: Some(encoder_path),
                decoder: Some(decoder_path),
                joiner: Some(joiner_path),
            },
            tokens: Some(tokens_path),
            num_threads: 2,
            provider: Some("cpu".to_string()),
            debug: false,
            ..Default::default()
        };
        config.enable_endpoint = true;
        config.rule1_min_trailing_silence = 2.4;
        config.rule2_min_trailing_silence = 1.2;
        config.rule3_min_utterance_length = 0.0;
        config.decoding_method = Some("greedy_search".to_string());

        let recognizer = OnlineRecognizer::create(&config)
            .ok_or_else(|| anyhow!("Failed to create Sherpa-ONNX recognizer"))?;

        let refinement_recognizer = create_refinement_recognizer(refinement_model_dir);
        let refinement_generation = Arc::new(Mutex::new(0_u64));
        let (refinement_tx, refinement_rx) =
            mpsc::sync_channel::<RefinementJob>(REFINEMENT_QUEUE_CAPACITY);
        let worker_generation = Arc::clone(&refinement_generation);
        let worker_app = app_handle.clone();
        std::thread::Builder::new()
            .name("stt-refinement".to_string())
            .spawn(move || {
                while let Ok(job) = refinement_rx.recv() {
                    let refined_text = refinement_recognizer
                        .as_ref()
                        .and_then(|recognizer| {
                            let stream = recognizer.create_stream();
                            stream.accept_waveform(job.sample_rate as i32, &job.samples);
                            recognizer.decode(&stream);
                            stream.get_result().map(|result| result.text)
                        })
                        .filter(|text| !text.trim().is_empty());
                    let text = refined_text
                        .as_deref()
                        .unwrap_or(&job.streaming_text)
                        .trim();
                    let generation = worker_generation
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if !text.is_empty() && *generation == job.generation {
                        // 与 reset 共用锁：reset 返回后，旧任务不可能再越过此处 emit。
                        let _ = worker_app.emit(job.event, text.to_string());
                    }
                }
            })
            .map_err(|error| anyhow!("Failed to start STT refinement worker: {error}"))?;
        let stream = recognizer.create_stream();

        Ok(Self {
            recognizer: Arc::new(recognizer),
            stream: Arc::new(Mutex::new(stream)),
            refinement_tx: Some(refinement_tx),
            refinement_generation,
            segment_audio: Arc::new(Mutex::new(Vec::new())),
            sample_rate: AtomicU32::new(16000),
            app_handle,
            voice_activity_cb,
            last_partial: Mutex::new(String::new()),
        })
    }

    pub fn process_audio(&self, samples: &[f32], sample_rate: u32) {
        if samples.is_empty() {
            return;
        }

        self.sample_rate.store(sample_rate, Ordering::Relaxed);

        let endpoint = {
            let mut segment_guard = self
                .segment_audio
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            segment_guard.extend_from_slice(samples);

            let stream_guard = self
                .stream
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            stream_guard.accept_waveform(sample_rate as i32, samples);

            self.decode_ready(&stream_guard)
                .map(|text| (std::mem::take(&mut *segment_guard), text))
        };

        if let Some((segment_audio, streaming_text)) = endpoint {
            self.emit_refined_result(&segment_audio, sample_rate, &streaming_text, "stt-result");
        }
    }

    pub fn finish(&self) {
        crate::plog!("[STT] finishing current utterance");
        let sample_rate = self.sample_rate.load(Ordering::Relaxed);
        let segment_audio = {
            let mut segment_guard = self
                .segment_audio
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *segment_guard)
        };
        let streaming_text = {
            let stream_guard = self
                .stream
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            stream_guard.input_finished();
            self.decode_ready(&stream_guard).or_else(|| {
                self.recognizer
                    .get_result(&stream_guard)
                    .map(|result| result.text)
                    .filter(|text| !text.is_empty())
            })
        };

        if !segment_audio.is_empty() || streaming_text.is_some() {
            self.emit_refined_result(
                &segment_audio,
                sample_rate,
                streaming_text.as_deref().unwrap_or_default(),
                "stt-final",
            );
        }

        let mut stream_guard = self
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *stream_guard = self.recognizer.create_stream();
        self.last_partial
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        crate::plog!("[STT] current utterance finished");
    }

    /// 静默重置 STT 流与音频缓冲，不产出任何识别结果。
    /// 用于 TTS 播报开始时清空之前残留的音频特征，防止回声被识别。
    pub fn reset(&self) {
        // 先使所有已排队/正在推理的任务失效；worker 在 emit 前会再次核对代次。
        {
            let mut generation = self
                .refinement_generation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *generation = (*generation).wrapping_add(1);
        }
        let mut segment_guard = self
            .segment_audio
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        segment_guard.clear();
        let mut stream_guard = self
            .stream
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *stream_guard = self.recognizer.create_stream();
        self.last_partial
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        crate::plog!("[STT] stream reset (silent)");
    }

    fn decode_ready(&self, stream: &OnlineStream) -> Option<String> {
        let mut endpoint_text = None;

        while self.recognizer.is_ready(stream) {
            self.recognizer.decode(stream);

            if self.recognizer.is_endpoint(stream) {
                if let Some(result) = self.recognizer.get_result(stream) {
                    if !result.text.is_empty() {
                        endpoint_text = Some(result.text);
                        self.trigger_voice_activity();
                    }
                }
                self.recognizer.reset(stream);
                self.last_partial
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                break;
            }
        }

        if endpoint_text.is_none() {
            if let Some(result) = self.recognizer.get_result(stream) {
                if !result.text.is_empty() {
                    let mut last = self.last_partial.lock().unwrap_or_else(|e| e.into_inner());
                    if *last != result.text {
                        let _ = self.app_handle.emit("stt-partial", &result.text);
                        *last = result.text;
                    }
                    self.trigger_voice_activity();
                }
            }
        }

        endpoint_text
    }

    fn trigger_voice_activity(&self) {
        if let Some(cb) = &self.voice_activity_cb {
            cb();
        }
    }

    fn emit_refined_result(
        &self,
        samples: &[f32],
        sample_rate: u32,
        streaming_text: &str,
        event: &'static str,
    ) {
        let job = RefinementJob {
            samples: samples.to_vec(),
            sample_rate,
            streaming_text: streaming_text.to_string(),
            event,
            generation: *self
                .refinement_generation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        };
        let Some(tx) = &self.refinement_tx else {
            return;
        };
        match tx.try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // 采集线程绝不能等待离线推理；有界队列也避免异常输入无限吃内存。
                crate::plog!("[STT] refinement queue full, dropping newest result");
            }
            Err(TrySendError::Disconnected(_)) => {
                crate::plog!("[STT] refinement worker disconnected");
            }
        }
    }
}

fn create_refinement_recognizer(model_dir: &str) -> Option<OfflineRecognizer> {
    let model_path = format!("{}/model.int8.onnx", model_dir);
    let tokens_path = format!("{}/tokens.txt", model_dir);

    if !std::path::Path::new(&model_path).is_file() || !std::path::Path::new(&tokens_path).is_file()
    {
        return None;
    }

    let mut config = OfflineRecognizerConfig::default();
    config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
        model: Some(model_path),
        language: Some("zh".to_string()),
        use_itn: true,
    };
    config.model_config.tokens = Some(tokens_path);
    config.model_config.num_threads = 1;
    config.model_config.provider = Some("cpu".to_string());
    config.decoding_method = Some("greedy_search".to_string());

    OfflineRecognizer::create(&config)
}
