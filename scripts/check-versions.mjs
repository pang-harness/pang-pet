#!/usr/bin/env node
/**
 * 版本号一致性检查
 *
 * 目的：发布新版本时版本号散落在 5 处，人工同步容易漏改某处，
 * 导致安装包版本与文档、锁文件不一致。本脚本在构建期统一拦截。
 *
 * 校验位置（版本号必须完全一致）：
 *   1. package.json                        → version
 *   2. src-tauri/tauri.conf.json           → version（安装包文件名的真实来源）
 *   3. src-tauri/Cargo.toml                → version
 *   4. src-tauri/Cargo.lock                → pet 包的 version（cargo 更新，校验兜底）
 *   5. README.md                           → 「当前版本：**x.y.z**」
 *
 * 接入方式：`npm run check`（与功能窗口检查串行），并作为 `npm run build` 的前置步骤。
 */

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (relative) => readFileSync(join(root, relative), "utf8");

const errors = [];

/** 各处版本号的提取方式；找不到即视为该项缺失并报错。 */
function collectVersions() {
  const versions = [];

  const push = (file, version) => {
    if (version) {
      versions.push({ file, version });
    } else {
      errors.push(`${file} 中未找到版本号`);
    }
  };

  push("package.json", JSON.parse(read("package.json")).version);

  push("src-tauri/tauri.conf.json", JSON.parse(read("src-tauri/tauri.conf.json")).version);

  const cargoToml = read("src-tauri/Cargo.toml");
  push("src-tauri/Cargo.toml", cargoToml.match(/^version\s*=\s*"([^"]+)"/m)?.[1]);

  // 按 [[package]] 块定位 pet，再在块内取 version。
  // 不依赖 name/version 的相邻关系（字段顺序由 cargo 决定，理论上可能变动），
  // 也不会像跨块的惰性匹配那样在 version 缺失时静默偷取下一个包的版本号。
  const cargoLock = read("src-tauri/Cargo.lock");
  const lockBlock = cargoLock
    .split(/^\[\[package\]\][ \t]*\r?$/m)
    .find((block) => /^[ \t]*name[ \t]*=[ \t]*"pet"[ \t]*\r?$/m.test(block));
  push("src-tauri/Cargo.lock", lockBlock?.match(/^[ \t]*version[ \t]*=[ \t]*"([^"]+)"/m)?.[1]);

  const readme = read("README.md");
  push("README.md（当前版本）", readme.match(/^当前版本：\*\*([^*]+)\*\*/m)?.[1]);

  return versions;
}

const versions = collectVersions();

// 4. README 版本记录最新条目应与当前版本一致（记录缺失或落后即提醒）
const readme = read("README.md");
const latestRelease = readme.match(/^### (\d+\.\d+\.\d+)$/m)?.[1];
const current = versions[0]?.version;
if (latestRelease && current && latestRelease !== current) {
  errors.push(
    `README.md 版本记录最新条目是 ${latestRelease}，落后于当前版本 ${current}；` +
    "发布前请补充新版本记录",
  );
}

// 一致性：以 package.json 为基准
for (const { file, version } of versions) {
  if (version !== current) {
    errors.push(`${file} 的版本号为 ${version}，与 package.json 的 ${current} 不一致`);
  }
}

if (errors.length > 0) {
  console.error("✗ 版本号一致性检查未通过：\n");
  for (const message of errors) console.error(`  - ${message}`);
  console.error("\n请将上述位置同步为同一版本后重试（npm run check）。");
  process.exit(1);
}

console.log(`✓ 版本号一致：${current}（package.json / tauri.conf.json / Cargo.toml / Cargo.lock / README）。`);
