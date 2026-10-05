#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""从 SVG/PNG 源文件统一生成所有平台的应用图标。

源文件优先级：
  1. app-icon.svg（矢量，最清晰。需要 cairosvg，无则降级）
  2. app-icon-512.png（512×512 高清 PNG，缩放质量足够）

生成内容：
  - Windows: icon.ico（16/32/48/256，256 用 PNG 压缩以减小体积）
  - macOS:   各尺寸 PNG（32/64/128/256/512 + @2x），由 iconutil 在需要时合成 .icns
  - Linux/通用: 32x32.png, 128x128.png, 128x128@2x.png 等

设计原则：
  - SVG 是唯一真源，PNG 只是中间产物，不应手工编辑
  - 小尺寸（<= 64px）用 LANCZOS 缩放 + 轻微锐化，避免发虚
  - ICO 的 256px 档嵌入 PNG 而非 BMP，体积减少约 60%
"""
import os
import struct
import io
import sys

from PIL import Image, ImageFilter

HERE = os.path.dirname(os.path.abspath(__file__))
ICONS = os.path.normpath(os.path.join(HERE, "../src-tauri/icons"))

# ---------- 配置 ----------

# 源文件（按优先级尝试）
SOURCE_CANDIDATES = [
    os.path.join(ICONS, "app-icon.svg"),
    os.path.join(ICONS, "app-icon-512.png"),
]

# Windows ICO 包含的尺寸（从小到大）
# 小尺寸保留 BMP（兼容性好），256 用 PNG 压缩
ICO_SIZES_BMP = [16, 32, 48]   # BMP 格式，兼容 Win95+
ICO_SIZES_PNG = [256]          # PNG 格式，Vista+ 支持，体积小

# macOS / 通用 PNG 尺寸
PNG_SIZES = [32, 64, 128, 256, 512]

# Tauri bundle.icon 要求的命名
TAURI_BUNDLE_NAMES = {
    32: "32x32.png",
    128: "128x128.png",
    256: "128x128@2x.png",  # 256px = 128@2x
}


def load_source(size: int = 1024) -> Image.Image:
    """加载源图像，返回 RGBA 格式。

    优先尝试 SVG（需要 cairosvg），否则用 512px PNG。
    """
    svg_path = os.path.join(ICONS, "app-icon.svg")
    if os.path.exists(svg_path):
        try:
            import cairosvg
            png_data = cairosvg.svg2png(
                url=svg_path,
                output_width=size,
                output_height=size,
            )
            img = Image.open(io.BytesIO(png_data)).convert("RGBA")
            print(f"  源: SVG ({size}x{size}, via cairosvg)")
            return img
        except ImportError:
            pass  # cairosvg 未安装，降级到 PNG

    png_path = os.path.join(ICONS, "app-icon-512.png")
    if os.path.exists(png_path):
        img = Image.open(png_path).convert("RGBA")
        print(f"  源: app-icon-512.png ({img.size[0]}x{img.size[1]})")
        return img

    raise FileNotFoundError(
        f"找不到源图标文件。尝试过: {SOURCE_CANDIDATES}"
    )


def resize_icon(src: Image.Image, size: int) -> Image.Image:
    """缩放图标，小尺寸做轻微锐化以保持清晰。"""
    img = src.resize((size, size), Image.LANCZOS)
    if size <= 64:
        # 小尺寸轻微锐化，抵消缩放带来的模糊
        img = img.filter(ImageFilter.UnsharpMask(radius=0.5, percent=80, threshold=2))
    return img


def save_png(img: Image.Image, path: str):
    """保存为优化过的 PNG。"""
    img.save(path, "PNG", optimize=True)
    kb = os.path.getsize(path) / 1024
    print(f"  ✓ {os.path.basename(path)} ({img.size[0]}x{img.size[1]}, {kb:.1f}KB)")


# ---------- ICO 生成 ----------

def _img_to_bmp32(img: Image.Image) -> bytes:
    """将 RGBA 图像转为 ICO 格式的 32bit BMP 数据（含 AND mask）。

    ICO 中的 BMP 结构：
      - BITMAPINFOHEADER (40 bytes), biHeight = 2 * h
      - XOR mask: h 行 BGRA 像素（自底向上）
      - AND mask: h 行 1bpp mask（自底向上，每行 4 字节对齐）
    """
    w, h = img.size

    # XOR mask: BGRA，自底向上
    xor_data = bytearray()
    for y in range(h - 1, -1, -1):
        for x in range(w):
            r, g, b, a = img.getpixel((x, y))
            xor_data.extend([b, g, r, a])

    # AND mask: 1bpp，自底向上，每行 4 字节对齐
    # alpha < 128 视为透明（AND mask 中为 1）
    row_bytes = (w + 31) // 32 * 4
    and_data = bytearray()
    for y in range(h - 1, -1, -1):
        # 逐字节构建一行
        for byte_i in range(row_bytes):
            byte_val = 0
            for bit_i in range(8):
                x = byte_i * 8 + bit_i
                if x >= w:
                    break
                a = img.getpixel((x, y))[3]
                if a < 128:
                    byte_val |= 1 << (7 - bit_i)
            and_data.append(byte_val)

    # BMP INFOHEADER
    info_header = struct.pack(
        "<IiiHHIIiiII",
        40,                 # biSize
        w,                  # biWidth
        h * 2,              # biHeight (XOR + AND)
        1,                  # biPlanes
        32,                 # biBitCount
        0,                  # biCompression (BI_RGB)
        len(xor_data) + len(and_data),  # biSizeImage
        0, 0,               # biXPelsPerMeter, biYPelsPerMeter
        0, 0,               # biClrUsed, biClrImportant
    )

    return info_header + xor_data + and_data


def _img_to_png(img: Image.Image) -> bytes:
    """将图像转为 PNG 字节流。"""
    buf = io.BytesIO()
    img.save(buf, "PNG", optimize=True)
    return buf.getvalue()


def save_ico(images: list, path: str, png_sizes: set[int] | None = None):
    """保存多尺寸 ICO 文件。

    images: list of (size, Image)
    png_sizes: 哪些尺寸用 PNG 格式嵌入（其余用 BMP，兼容性更好）

    256px 用 PNG 压缩可减少约 70% 体积，且 Windows Vista+ 均支持。
    """
    png_sizes = png_sizes or set()
    images_sorted = sorted(images, key=lambda x: x[0])

    # 生成每个条目的数据
    entries = []
    for size, img in images_sorted:
        w = size if size < 256 else 0  # ICO 中 256 用 0 表示宽度
        h = size if size < 256 else 0

        if size in png_sizes:
            data = _img_to_png(img)
        else:
            data = _img_to_bmp32(img)

        entries.append({
            "width": w,
            "height": h,
            "colors": 0,       # 0 = 256 色以上
            "reserved": 0,
            "planes": 1,
            "bpp": 32,
            "data": data,
        })

    # 计算 offset
    data_start = 6 + 16 * len(entries)
    current_offset = data_start
    for entry in entries:
        entry["offset"] = current_offset
        current_offset += len(entry["data"])

    # 写文件
    with open(path, "wb") as f:
        # ICONDIR
        f.write(struct.pack("<HHH", 0, 1, len(entries)))
        # ICONDIRENTRY
        for e in entries:
            f.write(struct.pack(
                "<BBBBHHII",
                e["width"], e["height"], e["colors"], e["reserved"],
                e["planes"], e["bpp"], len(e["data"]), e["offset"],
            ))
        # 图像数据
        for e in entries:
            f.write(e["data"])

    kb = os.path.getsize(path) / 1024
    sizes_str = "/".join(str(s) for s, _ in images_sorted)
    png_str = f" (PNG压缩: {','.join(str(s) for s in sorted(png_sizes))})" if png_sizes else ""
    print(f"  ✓ icon.ico ({sizes_str}{png_str}, {kb:.1f}KB)")


# ---------- 主流程 ----------

def main():
    print("生成应用图标...")
    print()

    # 加载源图（1024px 用于高质量缩放）
    src = load_source(1024)
    print()

    # 生成各尺寸 PNG
    print("PNG 尺寸:")
    png_images = {}
    for size in PNG_SIZES:
        img = resize_icon(src, size)
        png_images[size] = img

        # 标准命名
        path = os.path.join(ICONS, f"app-icon-{size}.png")
        save_png(img, path)

        # Tauri bundle.icon 命名
        if size in TAURI_BUNDLE_NAMES:
            tauri_path = os.path.join(ICONS, TAURI_BUNDLE_NAMES[size])
            save_png(img, tauri_path)

    print()

    # 生成 ICO（Windows）
    print("Windows ICO:")
    ico_images = []
    for size in ICO_SIZES_BMP + ICO_SIZES_PNG:
        ico_images.append((size, png_images[size] if size in png_images else resize_icon(src, size)))

    ico_path = os.path.join(ICONS, "icon.ico")
    save_ico(ico_images, ico_path, png_sizes=set(ICO_SIZES_PNG))

    print()
    print("✓ 全部生成完成。")
    print()
    print("提示:")
    print("  - 安装 cairosvg 可获得更清晰的矢量缩放: pip install cairosvg")
    print("  - macOS 的 .icns 建议在 macOS 上用 iconutil 从 .iconset 生成")


if __name__ == "__main__":
    main()
