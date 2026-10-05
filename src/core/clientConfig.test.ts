import { describe, expect, it } from "vitest";
import { DEFAULT_SERVER_URL, normalizeServerUrl } from "./clientConfig";

describe("normalizeServerUrl", () => {
  it("去掉结尾斜杠", () => {
    expect(normalizeServerUrl("http://192.168.1.10:5000///"))
      .toBe("http://192.168.1.10:5000");
  });

  it("裸 IP 或域名自动补 http 协议", () => {
    expect(normalizeServerUrl("192.168.1.10:5000")).toBe("http://192.168.1.10:5000");
    expect(normalizeServerUrl("pang.local:8080/")).toBe("http://pang.local:8080");
  });

  it("保留 https 与其他端口", () => {
    expect(normalizeServerUrl("https://pang.example.com/api/"))
      .toBe("https://pang.example.com/api");
  });

  it("拒绝空值与非法协议", () => {
    expect(normalizeServerUrl("   ")).toBeNull();
    expect(normalizeServerUrl("ftp://pang.local")).toBeNull();
  });

  it("默认地址是规范化后的形态", () => {
    expect(normalizeServerUrl(DEFAULT_SERVER_URL)).toBe(DEFAULT_SERVER_URL);
  });
});
