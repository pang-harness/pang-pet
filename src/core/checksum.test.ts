import { describe, it, expect } from "vitest";
import { crc32, sha256, bytesEqual, hex } from "./checksum";

// 校验工具测试：CRC-32 使用标准校验向量，SHA-256 使用 NIST 已知答案
describe("crc32", () => {
  it("空输入返回 0", () => {
    expect(crc32(new Uint8Array([]))).toBe(0);
  });

  it("标准校验向量 '123456789' = 0xcbf43926", () => {
    const bytes = new TextEncoder().encode("123456789");
    expect(crc32(bytes)).toBe(0xcbf43926);
  });

  it("结果始终为无符号 32 位整数", () => {
    const bytes = new Uint8Array(200).map((_, i) => i % 256);
    const value = crc32(bytes);
    expect(value).toBeGreaterThanOrEqual(0);
    expect(value).toBeLessThanOrEqual(0xffffffff);
  });
});

describe("sha256", () => {
  it("'abc' 的摘要与 NIST 标准向量一致", async () => {
    const bytes = new TextEncoder().encode("abc");
    const digest = await sha256(bytes);
    expect(hex(digest)).toBe(
      "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    );
  });
});

describe("bytesEqual", () => {
  it("长度不同直接返回 false", () => {
    expect(bytesEqual(new Uint8Array([1]), new Uint8Array([1, 2]))).toBe(false);
  });

  it("内容相同返回 true", () => {
    expect(bytesEqual(new Uint8Array([1, 2, 3]), new Uint8Array([1, 2, 3]))).toBe(true);
  });

  it("任一位置不同返回 false", () => {
    expect(bytesEqual(new Uint8Array([1, 2, 3]), new Uint8Array([1, 9, 3]))).toBe(false);
  });
});

describe("hex", () => {
  it("每个字节补零到两位并按序拼接", () => {
    expect(hex(new Uint8Array([0x0, 0xf, 0xff, 0xa1]))).toBe("000fffa1");
  });
});
