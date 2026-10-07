//! 一次性工具：合成三个 TTS 引擎的中文测试音，供人工试听对比。
//! 运行：cargo run --release --example gen_tts -- <输出目录>
use std::path::Path;

use sherpa_onnx::{
    OfflineTts, OfflineTtsConfig, OfflineTtsMatchaModelConfig, OfflineTtsPocketModelConfig,
    OfflineTtsVitsModelConfig,
};

fn main() {
    let out_dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/Users/bytedance/01_projects/pang/tts_samples".to_string());
    std::fs::create_dir_all(&out_dir).expect("创建输出目录失败");

    let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("sherpa-models");
    let text = "你好，辉哥。我是你的桌宠蓝胖子，今天想听一首歌，还是一篇散文？";

    render(
        &out_dir,
        &models,
        "matcha_baker.wav",
        matcha_config(&models),
        text,
        0,
    );
    render(&out_dir, &models, "melo.wav", melo_config(&models), text, 0);
    render(
        &out_dir,
        &models,
        "piper.wav",
        piper_config(&models),
        text,
        0,
    );

    // Pocket 为零样本克隆：用官方自带的无污染参考音频（bria）评估真实自然度。
    let bria_ref = models.join("sherpa-onnx-pocket-tts-int8-2026-01-26/test_wavs/bria.wav");
    let bria_str = bria_ref.to_string_lossy().into_owned();
    render_pocket(&out_dir, &models, &bria_str, text, 48);

    println!("完成，样例输出在 {}", out_dir);
}

fn matcha_config(models: &Path) -> OfflineTtsConfig {
    let matcha_dir = models.join("matcha-icefall-zh-baker");
    let vocos_dir = models.join("vocos-22khz-univ");
    let mut config = OfflineTtsConfig::default();
    config.model.num_threads = 1;
    config.model.debug = false;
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
    config
}

fn melo_config(models: &Path) -> OfflineTtsConfig {
    let dir = models.join("vits-melo-tts-zh_en");
    let mut config = OfflineTtsConfig::default();
    config.model.num_threads = 1;
    config.model.debug = false;
    config.model.vits = OfflineTtsVitsModelConfig {
        model: Some(dir.join("model.onnx").to_string_lossy().into_owned()),
        lexicon: Some(dir.join("lexicon.txt").to_string_lossy().into_owned()),
        tokens: Some(dir.join("tokens.txt").to_string_lossy().into_owned()),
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
    config
}

fn piper_config(models: &Path) -> OfflineTtsConfig {
    let dir = models.join("vits-piper-zh_CN-huayan-medium");
    let mut config = OfflineTtsConfig::default();
    config.model.num_threads = 1;
    config.model.debug = false;
    // VITS-Piper（中文男声 huayan）用 espeak-ng 做音素化，无需 lexicon/fst。
    config.model.vits = OfflineTtsVitsModelConfig {
        model: Some(
            dir.join("zh_CN-huayan-medium.onnx")
                .to_string_lossy()
                .into_owned(),
        ),
        tokens: Some(dir.join("tokens.txt").to_string_lossy().into_owned()),
        data_dir: Some(dir.join("espeak-ng-data").to_string_lossy().into_owned()),
        ..Default::default()
    };
    config
}

fn render(
    out_dir: &str,
    models: &Path,
    name: &str,
    config: OfflineTtsConfig,
    text: &str,
    sid: i32,
) {
    let tts = match OfflineTts::create(&config) {
        Some(tts) => tts,
        None => {
            eprintln!("引擎初始化失败: {}", models.display());
            return;
        }
    };
    // 一次合成到文件（sid 用于多音色模型选说话人）
    let gen = sherpa_onnx::GenerationConfig {
        speed: 0.6,
        sid,
        ..Default::default()
    };
    let cb: Option<fn(&[f32], f32) -> bool> = None;
    let audio = match tts.generate_with_config(&text, &gen, cb) {
        Some(a) => a,
        None => {
            eprintln!("{} 合成失败", name);
            return;
        }
    };
    let path = format!("{}/{}", out_dir, name);
    if audio.save(&path) {
        let secs = audio.samples().len() as f32 / audio.sample_rate() as f32;
        println!(
            "已生成 {}  ({:.1}s @ {}Hz)",
            path,
            secs,
            audio.sample_rate()
        );
    } else {
        eprintln!("{} 写出失败", path);
    }
}

fn pocket_config(models: &Path) -> OfflineTtsConfig {
    let dir = models.join("sherpa-onnx-pocket-tts-int8-2026-01-26");
    let mut config = OfflineTtsConfig::default();
    config.model.num_threads = 2;
    config.model.debug = false;
    config.model.pocket = OfflineTtsPocketModelConfig {
        lm_flow: Some(dir.join("lm_flow.int8.onnx").to_string_lossy().into_owned()),
        lm_main: Some(dir.join("lm_main.int8.onnx").to_string_lossy().into_owned()),
        encoder: Some(dir.join("encoder.onnx").to_string_lossy().into_owned()),
        decoder: Some(dir.join("decoder.int8.onnx").to_string_lossy().into_owned()),
        text_conditioner: Some(
            dir.join("text_conditioner.onnx")
                .to_string_lossy()
                .into_owned(),
        ),
        vocab_json: Some(dir.join("vocab.json").to_string_lossy().into_owned()),
        token_scores_json: Some(dir.join("token_scores.json").to_string_lossy().into_owned()),
        voice_embedding_cache_capacity: 4,
    };
    config
}

fn render_pocket(out_dir: &str, models: &Path, ref_path: &str, text: &str, num_steps: i32) {
    let tts = match OfflineTts::create(&pocket_config(models)) {
        Some(tts) => tts,
        None => {
            eprintln!("Pocket 引擎初始化失败");
            return;
        }
    };
    let (ref_samples, ref_rate) = match read_wav(ref_path) {
        Some(r) => r,
        None => {
            eprintln!("读取参考音频失败: {ref_path}");
            return;
        }
    };
    let gen = sherpa_onnx::GenerationConfig {
        num_steps,
        reference_audio: Some(ref_samples),
        reference_sample_rate: ref_rate,
        ..Default::default()
    };
    let cb: Option<fn(&[f32], f32) -> bool> = None;
    let audio = match tts.generate_with_config(text, &gen, cb) {
        Some(a) => a,
        None => {
            eprintln!("pocket_bria.wav 合成失败");
            return;
        }
    };
    let path = format!("{}/{}", out_dir, "pocket_bria.wav");
    if audio.save(&path) {
        let secs = audio.samples().len() as f32 / audio.sample_rate() as f32;
        println!(
            "已生成 {}  ({:.1}s @ {}Hz, num_steps={})",
            path,
            secs,
            audio.sample_rate(),
            num_steps
        );
    } else {
        eprintln!("{} 写出失败", path);
    }
}

/// 简易 WAV 读取器：解析 RIFF 块，支持 16-bit PCM 与 32-bit float，
/// 多声道取第一声道，返回归一化 f32 samples 与采样率。
fn read_wav(path: &str) -> Option<(Vec<f32>, i32)> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" {
        return None;
    }
    let mut i = 12usize;
    let (mut channels, mut rate, mut bits) = (1i32, 0i32, 16i32);
    let mut samples: Vec<f32> = Vec::new();
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let sz =
            u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
        let body = i + 8;
        if id == b"fmt " {
            channels = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]) as i32;
            rate = i32::from_le_bytes([
                bytes[body + 4],
                bytes[body + 5],
                bytes[body + 6],
                bytes[body + 7],
            ]);
            bits = u16::from_le_bytes([bytes[body + 20], bytes[body + 21]]) as i32;
        } else if id == b"data" {
            if bits == 32 {
                for frame in bytes[body..body + sz].chunks(channels as usize * 4) {
                    let v = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                    samples.push(v);
                }
            } else {
                for frame in bytes[body..body + sz].chunks(channels as usize * 2) {
                    let v = i16::from_le_bytes([frame[0], frame[1]]) as f32 / 32768.0;
                    samples.push(v);
                }
            }
        }
        if sz == 0 {
            break;
        }
        i += 8 + sz + (sz & 1);
    }
    if rate == 0 || samples.is_empty() {
        None
    } else {
        Some((samples, rate))
    }
}
