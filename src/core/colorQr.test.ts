import { describe, it, expect } from "vitest";
import { createQrMatrix, renderColorQr } from "./colorQr";

describe("createQrMatrix", () => {
  it("生成方阵矩阵（modules × modules）", () => {
    const matrix = createQrMatrix(new TextEncoder().encode("pang"), "M");
    expect(matrix.modules).toBeGreaterThan(0);
    expect(matrix.data.length).toBe(matrix.modules * matrix.modules);
  });

  it("数据越大版本号越高", () => {
    const small = createQrMatrix(new Uint8Array(10), "M");
    const large = createQrMatrix(new Uint8Array(1500).fill(7), "M");
    expect(large.version).toBeGreaterThan(small.version);
  });
});

describe("renderColorQr 参数校验（无需画布即可触发）", () => {
  it("帧数不等于 3 时抛错", () => {
    const frames = [new Uint8Array([1]), new Uint8Array([2])];
    expect(() =>
      renderColorQr(null as unknown as HTMLCanvasElement, frames, "M"),
    ).toThrow("三个数据帧");
  });

  it("三帧二维码版本不一致时抛错", () => {
    // 前两帧极小 → 低版本；第三帧很大 → 高版本
    const frames = [
      new TextEncoder().encode("a"),
      new TextEncoder().encode("b"),
      new Uint8Array(1500).fill(9),
    ];
    expect(() =>
      renderColorQr(null as unknown as HTMLCanvasElement, frames, "M"),
    ).toThrow("版本不一致");
  });
});
