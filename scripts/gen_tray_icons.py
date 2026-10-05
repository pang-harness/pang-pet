#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""重新生成 Pang 托盘的「空心圆环脸」图标（PNG + SVG 源文件）。

设计说明：
- 严格保留更新前的原版造型：横向椭圆环脸 + 左下层叠弧 + 两只实心圆眼睛，
  不改造型，仅做适当加粗与放大。
- 主脸环：横向椭圆，外圈约占画布 96%，环粗约 128px（原版约 87px）。
- 左下层叠弧：第二个略偏左下的椭圆环，只保留探出主脸环外圈的部分（同原版 mask 逻辑），
  营造层叠感。
- 眼睛：两只实心圆，r 由 81 增至 108。
- 托盘以 icon_as_template 渲染，只取单色 alpha 自适应明暗菜单栏，故只关心轮廓形状。
"""
import os

from PIL import Image, ImageChops, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
ICONS = os.path.normpath(os.path.join(HERE, "../src-tauri/icons"))

# ---------- 几何参数（1024 画布坐标系）----------
# 主脸环（椭圆路径中心、半径、描边宽）
MAIN = dict(cx=520, cy=470, rx=430, ry=350, sw=128)
# 左下层叠弧（椭圆路径中心、半径、描边宽）
BACK = dict(cx=452, cy=528, rx=404, ry=322, sw=96)
# 层叠遮罩 = 主脸环外圈（BACK 只显示探出该外圈的部分）
MASK = dict(cx=MAIN["cx"], cy=MAIN["cy"],
            rx=MAIN["rx"] + MAIN["sw"] // 2, ry=MAIN["ry"] + MAIN["sw"] // 2)
# 两只圆眼睛
EYE_R = 108
EYES = [(388, 470), (652, 470)]


def _annulus(img, cx, cy, rx_o, ry_o, rx_i, ry_i):
    """在 L 图上画一个椭圆环（外实内空）。"""
    d = ImageDraw.Draw(img)
    d.ellipse([cx - rx_o, cy - ry_o, cx + rx_o, cy + ry_o], fill=255)
    d.ellipse([cx - rx_i, cy - ry_i, cx + rx_i, cy + ry_i], fill=0)


def render(sizes=(22, 32, 44, 128, 1024)):
    for size in sizes:
        s = 8
        big = size * s
        k = big / 1024

        def cv(v):
            return round(v * k)

        # 主脸环
        region = Image.new("L", (big, big), 0)
        m = MAIN
        _annulus(region, cv(m["cx"]), cv(m["cy"]),
                 cv(m["rx"] + m["sw"] / 2), cv(m["ry"] + m["sw"] / 2),
                 cv(m["rx"] - m["sw"] / 2), cv(m["ry"] - m["sw"] / 2))

        # 左下层叠弧：独立图层画环，再挖掉主脸外圈以内的部分
        sec = Image.new("L", (big, big), 0)
        b = BACK
        _annulus(sec, cv(b["cx"]), cv(b["cy"]),
                 cv(b["rx"] + b["sw"] / 2), cv(b["ry"] + b["sw"] / 2),
                 cv(b["rx"] - b["sw"] / 2), cv(b["ry"] - b["sw"] / 2))
        ImageDraw.Draw(sec).ellipse(
            [cv(MASK["cx"] - MASK["rx"]), cv(MASK["cy"] - MASK["ry"]),
             cv(MASK["cx"] + MASK["rx"]), cv(MASK["cy"] + MASK["ry"])], fill=0)

        # 合并两层（取并集），再画眼睛
        region = ImageChops.lighter(region, sec)
        d = ImageDraw.Draw(region)
        for ex, ey in EYES:
            d.ellipse([cv(ex - EYE_R), cv(ey - EYE_R),
                       cv(ex + EYE_R), cv(ey + EYE_R)], fill=255)

        alpha = region.resize((size, size), Image.LANCZOS)
        img = Image.new("RGBA", (size, size), (255, 255, 255, 255))
        img.putalpha(alpha)
        name = "tray-icon.png" if size == 1024 else f"tray-icon-{size}.png"
        img.save(os.path.join(ICONS, name))
        print("saved", name, size)


def write_svg(path):
    """同步写出 SVG 源文件（描边 + mask，结构与原版一致）。"""
    svg = f'''<svg width="1024" height="1024" viewBox="0 0 1024 1024" xmlns="http://www.w3.org/2000/svg">
  <!-- Pang 托盘图标：加粗放大的横向椭圆环脸 + 左下层叠弧 + 实心圆眼，纯白透明底（icon_as_template 自适应明暗菜单栏） -->
  <defs>
    <mask id="hideInner">
      <rect width="1024" height="1024" fill="#fff"/>
      <ellipse cx="{MASK['cx']}" cy="{MASK['cy']}" rx="{MASK['rx']}" ry="{MASK['ry']}" fill="#000"/>
    </mask>
  </defs>

  <g fill="none" stroke="#FFFFFF">
    <ellipse cx="{BACK['cx']}" cy="{BACK['cy']}" rx="{BACK['rx']}" ry="{BACK['ry']}" stroke-width="{BACK['sw']}" mask="url(#hideInner)"/>
    <ellipse cx="{MAIN['cx']}" cy="{MAIN['cy']}" rx="{MAIN['rx']}" ry="{MAIN['ry']}" stroke-width="{MAIN['sw']}"/>
  </g>

  <circle cx="{EYES[0][0]}" cy="{EYES[0][1]}" r="{EYE_R}" fill="#FFFFFF"/>
  <circle cx="{EYES[1][0]}" cy="{EYES[1][1]}" r="{EYE_R}" fill="#FFFFFF"/>
</svg>'''
    with open(path, "w", encoding="utf-8") as f:
        f.write(svg)
    print("saved", path)


if __name__ == "__main__":
    render()
    write_svg(os.path.join(ICONS, "tray-icon.svg"))