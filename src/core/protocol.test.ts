import { describe, it, expect } from "vitest";
import {
  packTransfer,
  unpackTransfer,
  packFrame,
  parseFrame,
  makeFrameHeader,
  streamKey,
  MAX_FILE_BYTES,
} from "./protocol";
import { bytesEqual } from "./checksum";
import { splitmix32 } from "./fountain";

describe("packTransfer / unpackTransfer 容器往返", () => {
  it("小文件不压缩，元数据原样还原", async () => {
    const bytes = new TextEncoder().encode("hello pang");
    const packed = await packTransfer("hello.txt", "text/plain", bytes);
    expect(packed.compressed).toBe(false);

    const result = await unpackTransfer(packed.container);
    expect(result.fileName).toBe("hello.txt");
    expect(result.mimeType).toBe("text/plain");
    expect(result.compressed).toBe(false);
    expect(bytesEqual(result.bytes, bytes)).toBe(true);
  });

  it("高重复长文本自动 gzip 压缩并可还原", async () => {
    const bytes = new TextEncoder().encode("蓝胖子语音唤醒测试内容ABC".repeat(100));
    const packed = await packTransfer("repeat.txt", "text/plain", bytes);
    expect(packed.compressed).toBe(true);
    expect(packed.transmittedBytes).toBeLessThan(bytes.length);

    const result = await unpackTransfer(packed.container);
    expect(result.compressed).toBe(true);
    expect(bytesEqual(result.bytes, bytes)).toBe(true);
  });

  it("不可压缩二进制保持原样且校验通过", async () => {
    const rnd = splitmix32(7);
    const bytes = new Uint8Array(4096);
    for (let i = 0; i < bytes.length; i++) bytes[i] = rnd() & 0xff;

    const packed = await packTransfer("data.bin", "application/octet-stream", bytes);
    const result = await unpackTransfer(packed.container);
    expect(bytesEqual(result.bytes, bytes)).toBe(true);
  });

  it("文件名做路径净化：取基名并阻断目录穿越", async () => {
    const bytes = new TextEncoder().encode("x");
    const packed = await packTransfer("../../etc/secret.txt", "text/plain", bytes);
    expect(packed.fileName).toBe("secret.txt");
  });
});

describe("非法输入与数据损坏", () => {
  it("空文件抛错", async () => {
    await expect(packTransfer("a.txt", "", new Uint8Array(0))).rejects.toThrow();
  });

  it("超过 64 MB 抛错", async () => {
    const bytes = new Uint8Array(MAX_FILE_BYTES + 1);
    await expect(packTransfer("big.bin", "", bytes)).rejects.toThrow();
  });

  it("魔数错误的容器被拒绝", async () => {
    const bytes = new TextEncoder().encode("test data");
    const packed = await packTransfer("a.txt", "text/plain", bytes);
    packed.container[0] = 0x00; // 破坏魔数
    await expect(unpackTransfer(packed.container)).rejects.toThrow();
  });

  it("截断容器被拒绝", async () => {
    const bytes = new TextEncoder().encode("test data");
    const packed = await packTransfer("a.txt", "text/plain", bytes);
    await expect(unpackTransfer(packed.container.subarray(0, 10))).rejects.toThrow();
  });

  it("篡改数据导致 SHA-256 校验失败", async () => {
    const bytes = new TextEncoder().encode("some meaningful payload content here");
    const packed = await packTransfer("a.txt", "text/plain", bytes);
    const last = packed.container.length - 1;
    packed.container[last] = packed.container[last]! ^ 0xff; // 翻转末字节
    await expect(unpackTransfer(packed.container)).rejects.toThrow(/SHA-256|长度/);
  });
});

describe("帧打包 / 解析", () => {
  it("帧往返后头部与块内容一致", () => {
    const payload = new Uint8Array(600);
    for (let i = 0; i < payload.length; i++) payload[i] = i & 0xff;

    const header = makeFrameHeader(payload, 256, 42, 0);
    expect(header.blockCount).toBe(3);

    const frame = packFrame(header, new Uint8Array(256));
    const parsed = parseFrame(frame);
    expect(parsed).not.toBeNull();
    expect(parsed!.header.sessionId).toBe(42);
    expect(parsed!.header.blockCount).toBe(3);
    expect(parsed!.header.totalLength).toBe(600);
    expect(parsed!.block.length).toBe(256);
  });

  it("非法帧（魔数错误/截断）返回 null", () => {
    const header = makeFrameHeader(new Uint8Array(300), 256, 1, 0);
    const frame = packFrame(header, new Uint8Array(256));
    expect(parseFrame(frame.subarray(0, 10))).toBeNull();

    frame[0] = 0;
    expect(parseFrame(frame)).toBeNull();
  });

  it("streamKey 相同参数生成相同键", () => {
    const header = makeFrameHeader(new Uint8Array(300), 256, 9, 1);
    expect(streamKey(header)).toBe(streamKey({ ...header }));
  });
});
