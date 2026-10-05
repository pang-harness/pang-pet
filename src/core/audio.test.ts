import { describe, it, expect } from "vitest";
import {
  encodeAudioFrame,
  audioFrameDurationMs,
  AudioFrameDecoder,
  AUDIO_SAMPLE_RATE,
  type AudioProfile,
} from "./audio";
import { bytesEqual } from "./checksum";

describe("audioFrameDurationMs", () => {
  it("时长为正且随帧长单调增长", () => {
    expect(audioFrameDurationMs(8, "stable")).toBeGreaterThan(0);
    expect(audioFrameDurationMs(32, "stable")).toBeGreaterThan(
      audioFrameDurationMs(8, "stable"),
    );
  });

  it("fast 模式不比 stable 模式慢", () => {
    expect(audioFrameDurationMs(16, "fast")).toBeLessThanOrEqual(
      audioFrameDurationMs(16, "stable"),
    );
  });
});

describe("声学调制解调器端到端（编码 → 分块喂入解码）", () => {
  // 同一段信号在两种 profile 下都应被还原
  const profiles: AudioProfile[] = ["stable", "fast"];

  it.each(profiles)("profile=%s 时还原原始帧且不产生伪帧", (profile) => {
    const frame = new Uint8Array(16);
    for (let i = 0; i < frame.length; i++) frame[i] = (i * 17 + 3) & 0xff;

    const signal = encodeAudioFrame(frame, profile);
    const recovered: Uint8Array[] = [];
    const errors: string[] = [];
    const decoder = new AudioFrameDecoder(
      (data) => recovered.push(data),
      (message) => errors.push(message),
      AUDIO_SAMPLE_RATE,
    );

    // 模拟麦克风：把信号前后补静音，并按 100ms 数据块分块喂入
    const silence = new Float32Array(AUDIO_SAMPLE_RATE * 0.1);
    decoder.feed(silence);
    const chunkSize = Math.round(AUDIO_SAMPLE_RATE * 0.1);
    for (let offset = 0; offset < signal.length; offset += chunkSize) {
      decoder.feed(signal.subarray(offset, offset + chunkSize));
    }
    decoder.feed(silence);

    // CRC 失败只重同步，不算交付；最终必须恰好交付一帧且内容一致
    expect(recovered.length).toBe(1);
    expect(bytesEqual(recovered[0]!, frame)).toBe(true);
  });

  it("纯静音不会交付任何帧", () => {
    const recovered: Uint8Array[] = [];
    const decoder = new AudioFrameDecoder((data) => recovered.push(data));
    decoder.feed(new Float32Array(AUDIO_SAMPLE_RATE)); // 整整 1 秒静音
    expect(recovered.length).toBe(0);
  });

  it("reset 后解码器状态完全清空", () => {
    const decoder = new AudioFrameDecoder(() => {});
    decoder.feed(encodeAudioFrame(new Uint8Array([1, 2, 3, 4]), "stable"));
    decoder.reset();
    const diag = decoder.diagnostics();
    expect(diag.analyzedWindows).toBe(0);
    expect(diag.acceptedSymbols).toBe(0);
    expect(diag.bufferedSymbols).toBe(0);
  });
});
