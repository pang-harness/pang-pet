import { describe, it, expect } from "vitest";
import {
  splitmix32,
  solitonCdf,
  frameIndices,
  LTEncoder,
  LTDecoder,
} from "./fountain";
import { bytesEqual } from "./checksum";

describe("splitmix32 确定性伪随机数", () => {
  it("相同种子产生完全相同的序列", () => {
    const a = splitmix32(123);
    const b = splitmix32(123);
    const seqA = Array.from({ length: 16 }, a);
    const seqB = Array.from({ length: 16 }, b);
    expect(seqA).toEqual(seqB);
  });

  it("不同种子产生不同序列", () => {
    const a = Array.from({ length: 8 }, splitmix32(1));
    const b = Array.from({ length: 8 }, splitmix32(2));
    expect(a).not.toEqual(b);
  });

  it("输出始终落在无符号 32 位范围内", () => {
    const rnd = splitmix32(-99);
    for (let i = 0; i < 100; i++) {
      const value = rnd();
      expect(value).toBeGreaterThanOrEqual(0);
      expect(value).toBeLessThanOrEqual(0xffffffff);
    }
  });
});

describe("solitonCdf 度分布累积函数", () => {
  it("k=1 时退化为单点分布", () => {
    expect(Array.from(solitonCdf(1))).toEqual([1]);
  });

  it("CDF 单调非递减且末值恰为 1", () => {
    const cdf = solitonCdf(32);
    for (let i = 1; i < cdf.length; i++) {
      expect(cdf[i]).toBeGreaterThanOrEqual(cdf[i - 1]!);
    }
    expect(cdf[cdf.length - 1]).toBe(1);
  });
});

describe("frameIndices 帧选块", () => {
  it("相同 (session, seq) 选出相同块集合", () => {
    const cdf = solitonCdf(20);
    const a = frameIndices(20, cdf, 7, 3);
    const b = frameIndices(20, cdf, 7, 3);
    expect(a).toEqual(b);
  });

  it("索引全部在 [0, k) 范围内且块不重复", () => {
    const cdf = solitonCdf(40);
    const indices = frameIndices(40, cdf, 1, 9);
    expect(indices.length).toBe(new Set(indices).size);
    for (const index of indices) {
      expect(index).toBeGreaterThanOrEqual(0);
      expect(index).toBeLessThan(40);
    }
  });
});

describe("LTEncoder", () => {
  it("按 payload 长度向上取整计算块数", () => {
    const payload = new Uint8Array(100);
    expect(new LTEncoder(payload, 64, 1).blockCount).toBe(2);
    expect(new LTEncoder(new Uint8Array(64), 64, 1).blockCount).toBe(1);
  });

  it("blockSize 小于 64 字节时抛错", () => {
    expect(() => new LTEncoder(new Uint8Array(10), 32, 1)).toThrow(RangeError);
  });

  it("相同序号编码出相同帧", () => {
    const encoder = new LTEncoder(new Uint8Array([1, 2, 3, 4]), 64, 1);
    expect(encoder.encode(5)).toEqual(encoder.encode(5));
  });
});

// 喷泉码核心价值：帧可乱序到达、允许丢帧和重复帧，接收端最终还原原始数据
describe("LT 端到端：乱序 + 丢帧 + 重复帧", () => {
  it("在不可靠单向信道上完整还原 payload（含非整块尾部）", () => {
    const k = 5;
    const blockSize = 64;
    const totalLength = 300; // 非 blockSize 整数倍，验证尾部拼装

    // 用确定性 PRNG 生成载荷，避免测试依赖随机数
    const rnd = splitmix32(20261002);
    const payload = new Uint8Array(totalLength);
    for (let i = 0; i < totalLength; i++) payload[i] = rnd() & 0xff;

    const encoder = new LTEncoder(payload, blockSize, 88);
    const decoder = new LTDecoder(k, blockSize, 88, totalLength);

    // 生成候选帧序号并洗牌，模拟乱序到达
    const order = Array.from({ length: k * 8 }, (_, i) => i);
    for (let i = order.length - 1; i > 0; i--) {
      const j = rnd() % (i + 1);
      [order[i], order[j]] = [order[j]!, order[i]!];
    }

    let duplicates = 0;
    for (const seq of order) {
      if (rnd() / 2 ** 32 < 0.2) continue; // 模拟 20% 丢帧
      const frame = encoder.encode(seq);
      decoder.add(seq, frame);
      if (seq % 5 === 0 && !decoder.complete) {
        decoder.add(seq, frame); // 模拟重复帧
        duplicates++;
      }
    }

    expect(decoder.complete).toBe(true);
    expect(decoder.framesDuplicate).toBe(duplicates);
    const restored = decoder.assemble();
    expect(restored).not.toBeNull();
    expect(bytesEqual(restored!, payload)).toBe(true);
  });
});
