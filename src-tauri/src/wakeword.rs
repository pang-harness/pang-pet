use anyhow::{anyhow, Result};
use sherpa_onnx::{
    KeywordSpotter, KeywordSpotterConfig, OnlineModelConfig, OnlineStream,
    OnlineTransducerModelConfig,
};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter};

// 同一把锁保护 stream 和 spotter，音频回调不会混用新旧识别器。
struct Runtime {
    stream: OnlineStream,
    spotter: KeywordSpotter,
}

pub struct WakewordService {
    runtime: Mutex<Runtime>,
    config: KeywordSpotterConfig,
    app_handle: AppHandle,
}

impl WakewordService {
    pub fn new(
        app_handle: AppHandle,
        model_dir: &str,
        keywords: &str,
        score: f64,
        threshold: f64,
    ) -> Result<Self> {
        let config = Self::configuration(model_dir, keywords, score, threshold)?;
        let spotter = KeywordSpotter::create(&config)
            .ok_or_else(|| anyhow!("无法创建唤醒识别器，请检查模型和唤醒词配置"))?;
        crate::plog!("[KWS] 已加载唤醒词配置");
        let stream = spotter.create_stream();
        Ok(Self {
            runtime: Mutex::new(Runtime { stream, spotter }),
            config,
            app_handle,
        })
    }

    fn configuration(
        model_dir: &str,
        keywords: &str,
        score: f64,
        threshold: f64,
    ) -> Result<KeywordSpotterConfig> {
        let encoder_path = format!(
            "{}/encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
            model_dir
        );
        let decoder_path = format!("{}/decoder-epoch-13-avg-2-chunk-16-left-64.onnx", model_dir);
        let joiner_path = format!(
            "{}/joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
            model_dir
        );
        let tokens_path = format!("{}/tokens.txt", model_dir);

        let mut config = KeywordSpotterConfig::default();
        config.feat_config.sample_rate = 16000;
        config.feat_config.feature_dim = 80;
        config.model_config = OnlineModelConfig {
            transducer: OnlineTransducerModelConfig {
                encoder: Some(encoder_path),
                decoder: Some(decoder_path),
                joiner: Some(joiner_path),
            },
            tokens: Some(tokens_path.clone()),
            num_threads: 1,
            provider: Some("cpu".to_string()),
            debug: false,
            ..Default::default()
        };
        crate::wakeword_settings::validate_tokens(keywords, std::path::Path::new(&tokens_path))?;
        config.keywords_buf = Some(keywords.to_string());
        config.keywords_score = score as f32;
        config.keywords_threshold = threshold as f32;

        Ok(config)
    }

    /// 构造完成前不阻塞音频；持有音频锁时提交文件及内存状态。
    pub fn replace_keywords(
        &self,
        keywords: &str,
        persist: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut config = self.config.clone();
        config.keywords_buf = Some(keywords.to_string());
        let spotter = KeywordSpotter::create(&config)
            .ok_or_else(|| anyhow!("无法加载新唤醒词，原配置保持不变"))?;
        let stream = spotter.create_stream();
        let mut runtime = self
            .runtime
            .lock()
            .map_err(|_| anyhow!("唤醒识别器锁异常"))?;
        persist()?;
        *runtime = Runtime { stream, spotter };
        Ok(())
    }

    pub fn process_audio(&self, samples: &[f32], sample_rate: u32) -> Option<String> {
        let runtime = self.runtime.lock().unwrap();
        let stream_guard = &runtime.stream;
        stream_guard.accept_waveform(sample_rate as i32, samples);

        let mut detected_keyword = None;
        while runtime.spotter.is_ready(stream_guard) {
            runtime.spotter.decode(stream_guard);
            if let Some(result) = runtime.spotter.get_result(stream_guard) {
                if !result.keyword.is_empty() {
                    crate::plog!("[KWS] detected: keyword={}", result.keyword);
                    let _ = self
                        .app_handle
                        .emit("wakeword-detected", result.keyword.clone());
                    detected_keyword = Some(result.keyword);
                }
            }
        }
        detected_keyword
    }

    pub fn reset(&self) {
        let mut runtime = self.runtime.lock().unwrap();
        // 使用当前识别器创建新流，重置后仍保留用户的唤醒词。
        runtime.stream = runtime.spotter.create_stream();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "需要 PANG_TEST_KWS_MODEL_DIR 指向已下载的真实唤醒模型"]
    fn native_model_accepts_default_and_custom_keywords() {
        let model_dir = std::env::var("PANG_TEST_KWS_MODEL_DIR").unwrap();
        for phrase in ["你好蓝胖子", "小小蓝胖", "你好小明"] {
            let keywords = crate::wakeword_settings::keyword_line(phrase, 1.5, 0.35).unwrap();
            let config = WakewordService::configuration(&model_dir, &keywords, 1.5, 0.35).unwrap();
            let spotter = KeywordSpotter::create(&config).expect("模型应接受合法自定义词");
            let stream = spotter.create_stream();
            stream.accept_waveform(16000, &vec![0.0; 16000]);
            while spotter.is_ready(&stream) {
                spotter.decode(&stream);
            }
            assert!(spotter
                .get_result(&stream)
                .is_none_or(|result| result.keyword.is_empty()));
        }
    }
}
