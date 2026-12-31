#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
pinvou_pptx —— spec 驱动的本地 PPT 渲染器（Phase A：10 版式 + 3 主题）

用法：
    python pinvou_pptx.py <spec.json> <out.pptx>

版式：cover / agenda / section / bullets / two_col / kpi / chart / table / image / end
主题：business-blue / tech-dark / gov-red
字体：Noto Sans SC（思源黑体同源，跨平台 + 本机可预览；Phase C 做字体嵌入彻底锁死）
原则：模型只填 layout + 内容；坐标/配色/字体由模板定死 → 稳、不会摆崩；单页失败兜底不崩。
"""
import argparse
import difflib
import copy
import errno
import json
import os
import shutil
import stat
import sys
import tempfile
import time

from pptx import Presentation
from pptx.util import Inches, Pt
from pptx.dml.color import RGBColor
from pptx.enum.text import PP_ALIGN, MSO_ANCHOR
from pptx.enum.shapes import MSO_SHAPE
from pptx.chart.data import CategoryChartData
from pptx.enum.chart import XL_CHART_TYPE, XL_LEGEND_POSITION

SLIDE_W = Inches(13.333)
SLIDE_H = Inches(7.5)
FONT = "Noto Sans SC"  # 思源黑体同源；跨平台

THEMES = {
    "business-blue": {
        "bg": "FFFFFF", "primary": "0B57D0", "primary_dark": "0842A0", "accent": "4A90D9",
        "ink": "1F2A44", "muted": "6B7280", "light": "EAF1FB", "on_primary": "FFFFFF",
        "title_font": FONT, "body_font": FONT,
    },
    "tech-dark": {
        "bg": "0E1116", "primary": "3DDC97", "primary_dark": "1FB67A", "accent": "5AC8FA",
        "ink": "E6EDF3", "muted": "8B98A5", "light": "1B2330", "on_primary": "0E1116",
        "title_font": FONT, "body_font": FONT,
    },
    "gov-red": {
        "bg": "FFFFFF", "primary": "C0282D", "primary_dark": "8E1C20", "accent": "D4AF37",
        "ink": "2B2B2B", "muted": "6B6B6B", "light": "F7EAEA", "on_primary": "FFFFFF",
        "title_font": FONT, "body_font": FONT,
    },
    # ── 新增主题 ──
    "creative-purple": {  # 创意 / 品牌 / 互联网发布会
        "bg": "FFFFFF", "primary": "6D28D9", "primary_dark": "581C9E", "accent": "A78BFA",
        "ink": "2A2342", "muted": "6B7280", "light": "F4EFFC", "on_primary": "FFFFFF",
        "title_font": FONT, "body_font": FONT,
    },
    "fresh-green": {  # 教育 / 环保 / 医疗健康
        "bg": "FFFFFF", "primary": "13795B", "primary_dark": "0E5C45", "accent": "34D399",
        "ink": "1E2B27", "muted": "6B7280", "light": "E7F6F0", "on_primary": "FFFFFF",
        "title_font": FONT, "body_font": FONT,
    },
    "warm-orange": {  # 营销 / 消费 / 活动促销
        "bg": "FFFFFF", "primary": "DA5B1B", "primary_dark": "AE4814", "accent": "F5A623",
        "ink": "33261C", "muted": "6B7280", "light": "FDF0E6", "on_primary": "FFFFFF",
        "title_font": FONT, "body_font": FONT,
    },
    "navy-gold": {  # 金融 / 高端商务 / 年报
        "bg": "FFFFFF", "primary": "1B2A4A", "primary_dark": "0F1B33", "accent": "C8A04A",
        "ink": "1B2333", "muted": "6B7280", "light": "EDF0F6", "on_primary": "FFFFFF",
        "title_font": FONT, "body_font": FONT,
    },
    "minimal-mono": {  # 极简 / 咨询 / 设计感
        "bg": "FFFFFF", "primary": "1A1A1A", "primary_dark": "000000", "accent": "5B6470",
        "ink": "1A1A1A", "muted": "8A8F98", "light": "F3F4F6", "on_primary": "FFFFFF",
        "title_font": FONT, "body_font": FONT,
    },
    "midnight": {  # 深色商务(藏青底,区别于 tech-dark 的绿)
        "bg": "0F1A2E", "primary": "6AA6E0", "primary_dark": "4886C8", "accent": "FFC857",
        "ink": "E8EEF6", "muted": "93A1B3", "light": "1B2A44", "on_primary": "0F1A2E",
        "title_font": FONT, "body_font": FONT,
    },
}
DEFAULT_THEME = "business-blue"

# 模型常传中文主题名或近似词(THEMES 的 key 是英文)→ 归一到合法 key。
THEME_ALIASES = {
    "商务蓝": "business-blue", "商务": "business-blue", "蓝色": "business-blue", "蓝": "business-blue", "blue": "business-blue",
    "科技深色": "tech-dark", "科技黑": "tech-dark", "科技": "tech-dark", "极客": "tech-dark", "tech": "tech-dark", "dark": "tech-dark",
    "政务红": "gov-red", "政务": "gov-red", "党政": "gov-red", "红色": "gov-red", "红": "gov-red", "gov": "gov-red", "red": "gov-red",
    "创意紫": "creative-purple", "创意": "creative-purple", "品牌": "creative-purple", "发布会": "creative-purple", "紫色": "creative-purple", "紫": "creative-purple", "purple": "creative-purple", "creative": "creative-purple",
    "清新绿": "fresh-green", "清新": "fresh-green", "教育": "fresh-green", "环保": "fresh-green", "医疗": "fresh-green", "健康": "fresh-green", "绿色": "fresh-green", "绿": "fresh-green", "green": "fresh-green", "fresh": "fresh-green",
    "暖橙": "warm-orange", "营销": "warm-orange", "活动": "warm-orange", "促销": "warm-orange", "消费": "warm-orange", "橙色": "warm-orange", "橙": "warm-orange", "orange": "warm-orange", "warm": "warm-orange",
    "藏青金": "navy-gold", "金融": "navy-gold", "年报": "navy-gold", "高端": "navy-gold", "藏青": "navy-gold", "navy": "navy-gold", "gold": "navy-gold",
    "极简黑白": "minimal-mono", "极简": "minimal-mono", "黑白": "minimal-mono", "咨询": "minimal-mono", "设计感": "minimal-mono", "minimal": "minimal-mono", "mono": "minimal-mono",
    "午夜蓝": "midnight", "午夜": "midnight", "深色商务": "midnight", "深蓝": "midnight", "midnight": "midnight",
}


def _resolve_theme(name):
    """把模型传来的 theme(可能是中文/近似词/英文)归一到 THEMES 的合法 key;认不出回默认。"""
    if not name:
        return DEFAULT_THEME
    key = str(name).strip()
    if key in THEMES:
        return key
    low = key.lower()
    if low in THEMES:
        return low
    if key in THEME_ALIASES:
        return THEME_ALIASES[key]
    if low in THEME_ALIASES:
        return THEME_ALIASES[low]
    # 兜底:模型传"商务蓝色风格"之类长串 —— 用包含匹配,长别名优先(更具体)。
    for alias in sorted(THEME_ALIASES, key=len, reverse=True):
        if alias in key or alias in low:
            return THEME_ALIASES[alias]
    return DEFAULT_THEME


def C(h):
    return RGBColor.from_string(h)


# ── 基础 helper ─────────────────────────────────────────────────────────────

def rect(slide, x, y, w, h, fill_hex, line_hex=None, line_w=1.0):
    sp = slide.shapes.add_shape(MSO_SHAPE.RECTANGLE, x, y, w, h)
    sp.fill.solid()
    sp.fill.fore_color.rgb = C(fill_hex)
    if line_hex:
        sp.line.color.rgb = C(line_hex)
        sp.line.width = Pt(line_w)
    else:
        sp.line.fill.background()
    sp.shadow.inherit = False
    return sp


def textbox(slide, x, y, w, h, anchor=MSO_ANCHOR.TOP):
    tb = slide.shapes.add_textbox(x, y, w, h)
    tf = tb.text_frame
    tf.word_wrap = True
    tf.vertical_anchor = anchor
    tf.margin_left = 0
    tf.margin_right = 0
    tf.margin_top = 0
    tf.margin_bottom = 0
    return tf


def para(tf, text, size, color_hex, bold=False, align=PP_ALIGN.LEFT,
         font=FONT, space_after=6, line_spacing=1.1, first=False):
    p = tf.paragraphs[0] if first else tf.add_paragraph()
    p.alignment = align
    p.space_after = Pt(space_after)
    p.line_spacing = line_spacing
    r = p.add_run()
    r.text = text
    r.font.size = Pt(size)
    r.font.bold = bold
    r.font.color.rgb = C(color_hex)
    r.font.name = font
    return p


def bg(slide, hex_color):
    rect(slide, 0, 0, SLIDE_W, SLIDE_H, hex_color)


def _title_block(slide, th, title):
    rect(slide, Inches(0.9), Inches(0.85), Inches(0.16), Inches(0.5), th["primary"])
    tf = textbox(slide, Inches(1.2), Inches(0.8), Inches(11.2), Inches(0.8))
    para(tf, title or "", 28, th["ink"], bold=True, font=th["title_font"], first=True)
    rect(slide, Inches(0.9), Inches(1.55), Inches(11.5), Inches(0.025), th["light"])


# ── Layouts ────────────────────────────────────────────────────────────────
# Always read slide fields as `s.get(k) or default` / `or []`, never
# `get(k, default)`: DeepSeek strict tool mode rewrites the schema-declared
# optional properties into required+nullable (the engine's
# enforce_strict_subset; the already-required layout gains no nullable), so
# the model explicitly sends null for fields it does not use — and dict.get's
# default does not apply when the key exists with a null value, carrying None
# straight into rendering. Exception: a kpi/agenda num/label of 0 is valid
# data that `or` would swallow, so those fall back on None only
# (_item_num_label).

def _item_num_label(it):
    """Unified read for the items string|{num,label} anyOf.

    String elements are returned verbatim, except a null element falls back
    to the empty string (same None-only rule as a dict's fields — str(None)
    must never reach a slide); a dict element's num/label fall back to the
    empty string on None only (`or ""` would swallow a legitimate numeric 0
    into a blank card). Renderers must not truthiness-test the return value.
    """
    if not isinstance(it, dict):
        return ("" if it is None else str(it), "")
    num, label = it.get("num"), it.get("label")
    return (
        "" if num is None else str(num),
        "" if label is None else str(label),
    )


def layout_cover(slide, th, s):
    bg(slide, th["bg"])
    rect(slide, 0, 0, Inches(0.28), SLIDE_H, th["primary"])
    tf = textbox(slide, Inches(1.1), Inches(2.5), Inches(11.0), Inches(2.6), MSO_ANCHOR.MIDDLE)
    para(tf, s.get("title") or "未命名演示", 46, th["ink"], bold=True, font=th["title_font"], first=True, space_after=14)
    if s.get("subtitle"):
        para(tf, s["subtitle"], 22, th["muted"], font=th["body_font"])
    rect(slide, Inches(1.13), Inches(5.25), Inches(1.6), Inches(0.08), th["primary"])
    if s.get("date"):
        tf2 = textbox(slide, Inches(1.1), Inches(6.7), Inches(11), Inches(0.5))
        para(tf2, s["date"], 14, th["muted"], font=th["body_font"], first=True)


def layout_agenda(slide, th, s):
    bg(slide, th["bg"])
    _title_block(slide, th, s.get("title") or "目录")
    raw_items = s.get("items")
    # Non-list items and non-(str, dict) elements are schema-illegal but the
    # JSON-string salvage path bypasses schema validation; drop them before
    # the ordinal numbering so garbage neither renders nor consumes a slot.
    items = [it for it in (raw_items if isinstance(raw_items, list) else [])
             if isinstance(it, (str, dict))][:6]
    y0 = Inches(2.05)
    step = Inches(0.78)
    for i, it in enumerate(items):
        yy = y0 + i * step
        tfn = textbox(slide, Inches(1.2), yy, Inches(1.1), step, MSO_ANCHOR.MIDDLE)
        para(tfn, "%02d" % (i + 1), 30, th["primary"], bold=True, font=th["title_font"], first=True)
        rect(slide, Inches(2.25), yy + Inches(0.12), Inches(0.04), step - Inches(0.28), th["light"])
        tft = textbox(slide, Inches(2.55), yy, Inches(9.3), step, MSO_ANCHOR.MIDDLE)
        num, label = _item_num_label(it)
        para(tft, " ".join(t for t in (num, label) if t), 20, th["ink"], font=th["body_font"], first=True)


def layout_section(slide, th, s):
    bg(slide, th["primary"])
    rect(slide, Inches(1.1), Inches(3.05), Inches(0.9), Inches(0.1), th["accent"])
    tf = textbox(slide, Inches(1.1), Inches(3.3), Inches(11), Inches(1.5))
    para(tf, s.get("title") or "", 40, th["on_primary"], bold=True, font=th["title_font"], first=True)


def layout_bullets(slide, th, s):
    bg(slide, th["bg"])
    _title_block(slide, th, s.get("title"))
    tf = textbox(slide, Inches(1.2), Inches(2.0), Inches(11.0), Inches(4.8))
    rendered = 0
    for b in s.get("bullets") or []:
        if not isinstance(b, str):
            # Non-string elements (null included) are schema-illegal but the
            # JSON-string salvage path bypasses schema validation; skip them
            # so no str() repr (None, True, lists, dicts) reaches the slide.
            continue
        para(tf, "▸  " + b, 19, th["ink"], font=th["body_font"], space_after=14, line_spacing=1.2, first=(rendered == 0))
        rendered += 1


def layout_two_col(slide, th, s):
    bg(slide, th["bg"])
    _title_block(slide, th, s.get("title"))

    def col(x, ctitle, items):
        if ctitle:
            tf = textbox(slide, x, Inches(2.0), Inches(5.4), Inches(0.6))
            para(tf, ctitle, 18, th["primary"], bold=True, font=th["title_font"], first=True)
        tf2 = textbox(slide, x, Inches(2.7), Inches(5.4), Inches(4.0))
        rendered = 0
        for b in items if isinstance(items, list) else []:
            if not isinstance(b, str):
                # Same salvage-path rule as the bullets lane: skip
                # non-string elements instead of rendering their repr.
                continue
            para(tf2, "•  " + b, 17, th["ink"], font=th["body_font"], space_after=12, line_spacing=1.2, first=(rendered == 0))
            rendered += 1

    col(Inches(1.2), s.get("leftTitle"), s.get("left"))
    col(Inches(6.9), s.get("rightTitle"), s.get("right"))


def layout_kpi(slide, th, s):
    bg(slide, th["bg"])
    _title_block(slide, th, s.get("title"))
    raw_items = s.get("items")
    # Same salvage-path rule as the agenda lane: drop non-list items and
    # non-(str, dict) elements before layout so garbage neither renders nor
    # widens the card row.
    items = [it for it in (raw_items if isinstance(raw_items, list) else [])
             if isinstance(it, (str, dict))][:4]
    n = max(1, len(items))
    gap = Inches(0.4)
    total_w = Inches(11.5)
    card_w = int((total_w - gap * (n - 1)) / n)
    x0, y, h = Inches(0.9), Inches(2.6), Inches(2.4)
    for i, it in enumerate(items):
        x = x0 + i * (card_w + gap)
        rect(slide, x, y, card_w, h, th["light"])
        rect(slide, x, y, card_w, Inches(0.12), th["primary"])
        # The schema's items is a string|{num,label} anyOf (shared with the
        # agenda lane): string elements render as the big number, a dict's
        # num/label fall back to the empty string on null — neither may crash;
        # num/label fall back on None only, a numeric 0 renders as data (see
        # _item_num_label).
        num, label = _item_num_label(it)
        tfn = textbox(slide, x, y + Inches(0.55), card_w, Inches(1.1), MSO_ANCHOR.MIDDLE)
        para(tfn, num, 40, th["primary"], bold=True, align=PP_ALIGN.CENTER, font=th["title_font"], first=True)
        tfl = textbox(slide, x, y + Inches(1.65), card_w, Inches(0.6), MSO_ANCHOR.MIDDLE)
        para(tfl, label, 15, th["muted"], align=PP_ALIGN.CENTER, font=th["body_font"], first=True)


_CHART_TYPES = {
    "bar": XL_CHART_TYPE.COLUMN_CLUSTERED,
    "line": XL_CHART_TYPE.LINE_MARKERS,
    "pie": XL_CHART_TYPE.PIE,
}


def layout_chart(slide, th, s):
    bg(slide, th["bg"])
    _title_block(slide, th, s.get("title"))
    ctype = _CHART_TYPES.get(s.get("chartType") or "bar", XL_CHART_TYPE.COLUMN_CLUSTERED)
    cd = CategoryChartData()
    # A non-list categories node is schema-illegal but the JSON-string salvage
    # path bypasses schema validation; drop it like the series/rows lanes
    # (iterating a dict or string would otherwise mint phantom labels).
    raw_categories = s.get("categories")
    raw_categories = raw_categories if isinstance(raw_categories, list) else []
    # Non-string categories are dropped together with the SAME position in
    # every series' data: labels and values must shift atomically, or a
    # surviving category silently re-labels its neighbour's value
    # (["Q1", None, "Q3"] + [10, 20, 30] would otherwise label 20 with Q3).
    keep = [i for i, c in enumerate(raw_categories) if isinstance(c, str)]
    cd.categories = [raw_categories[i] for i in keep]
    # Non-dict entries are schema-illegal but the JSON-string salvage path
    # bypasses schema validation; drop them so the legend count matches what
    # is actually drawn.
    series = [ser for ser in (s.get("series") or []) if isinstance(ser, dict)]
    for ser in series:
        data = ser.get("data") or []
        cd.add_series(ser.get("name") or "",
                      tuple(data[i] for i in keep if i < len(data)))
    gframe = slide.shapes.add_chart(ctype, Inches(1.0), Inches(1.95), Inches(11.3), Inches(4.85), cd)
    chart = gframe.chart
    chart.has_legend = (len(series) > 1) or (ctype == XL_CHART_TYPE.PIE)
    if chart.has_legend:
        chart.legend.position = XL_LEGEND_POSITION.BOTTOM
        chart.legend.include_in_layout = False
    palette = [th["primary"], th["accent"], th["primary_dark"], th["muted"]]
    try:
        if ctype == XL_CHART_TYPE.PIE:
            for i, pt in enumerate(chart.plots[0].series[0].points):
                pt.format.fill.solid()
                pt.format.fill.fore_color.rgb = C(palette[i % len(palette)])
        elif ctype == XL_CHART_TYPE.LINE_MARKERS:
            for i, ser in enumerate(chart.series):
                ser.format.line.color.rgb = C(palette[i % len(palette)])
                ser.format.line.width = Pt(2.25)
        else:
            for i, ser in enumerate(chart.series):
                ser.format.fill.solid()
                ser.format.fill.fore_color.rgb = C(palette[i % len(palette)])
    except Exception:
        pass
    try:
        chart.font.size = Pt(12)
        chart.font.name = th["body_font"]
        chart.font.color.rgb = C(th["ink"])
    except Exception:
        pass


def _cell(cell, fill_hex, text, size, color_hex, th, bold=False, align=PP_ALIGN.LEFT):
    cell.fill.solid()
    cell.fill.fore_color.rgb = C(fill_hex)
    cell.vertical_anchor = MSO_ANCHOR.MIDDLE
    cell.margin_left = Inches(0.14)
    cell.margin_right = Inches(0.14)
    cell.margin_top = Inches(0.04)
    cell.margin_bottom = Inches(0.04)
    tf = cell.text_frame
    tf.word_wrap = True
    p = tf.paragraphs[0]
    p.alignment = align
    r = p.add_run()
    r.text = text
    r.font.size = Pt(size)
    r.font.bold = bold
    r.font.color.rgb = C(color_hex)
    r.font.name = th["body_font"]


def layout_table(slide, th, s):
    bg(slide, th["bg"])
    _title_block(slide, th, s.get("title"))
    headers = s.get("headers") or []
    # Non-list rows are schema-illegal but the JSON-string salvage path
    # bypasses schema validation; a null row would crash len()/indexing into
    # the per-page guard, so drop it and keep the grid consistent.
    rows = [row for row in (s.get("rows") or []) if isinstance(row, (list, tuple))]
    ncol = len(headers) if headers else (len(rows[0]) if rows else 0)
    nrow = len(rows) + (1 if headers else 0)
    if ncol == 0 or nrow == 0:
        return
    x, y, w = Inches(0.9), Inches(2.0), Inches(11.5)
    h = Inches(min(4.6, 0.62 * nrow))
    tbl = slide.shapes.add_table(nrow, ncol, x, y, w, h).table
    tbl.first_row = False
    tbl.horz_banding = False
    r0 = 0
    if headers:
        for j, htext in enumerate(headers):
            _cell(tbl.cell(0, j), th["primary"], "" if htext is None else str(htext), 14, th["on_primary"], th,
                  bold=True, align=PP_ALIGN.LEFT if j == 0 else PP_ALIGN.CENTER)
        r0 = 1
    for ri, row in enumerate(rows):
        zebra = th["light"] if ri % 2 == 0 else th["bg"]
        for j in range(ncol):
            val = ("" if row[j] is None else str(row[j])) if j < len(row) else ""
            _cell(tbl.cell(ri + r0, j), zebra, val, 13, th["ink"], th,
                  align=PP_ALIGN.LEFT if j == 0 else PP_ALIGN.CENTER)


def _img_placeholder(slide, th, x, y, w, h, text):
    rect(slide, x, y, w, h, th["light"], line_hex=th["muted"])
    tf = textbox(slide, x, y, w, h, MSO_ANCHOR.MIDDLE)
    para(tf, text, 14, th["muted"], align=PP_ALIGN.CENTER, font=th["body_font"], first=True)


def layout_image(slide, th, s):
    bg(slide, th["bg"])
    _title_block(slide, th, s.get("title"))
    img = s.get("image")
    bullets = [b for b in (s.get("bullets") or []) if isinstance(b, str)]
    if bullets:
        tf = textbox(slide, Inches(0.9), Inches(2.2), Inches(5.0), Inches(4.4))
        for i, b in enumerate(bullets):
            para(tf, "•  " + b, 17, th["ink"], font=th["body_font"], space_after=12, line_spacing=1.25, first=(i == 0))
        ix, iy, iw, ih = Inches(6.3), Inches(2.0), Inches(6.1), Inches(4.3)
    else:
        ix, iy, iw, ih = Inches(2.6), Inches(2.0), Inches(8.1), Inches(4.3)
    if img and os.path.isfile(img):
        try:
            slide.shapes.add_picture(img, ix, iy, width=iw)
        except Exception as e:
            _img_placeholder(slide, th, ix, iy, iw, ih, "图片加载失败: %s" % e)
    else:
        _img_placeholder(slide, th, ix, iy, iw, ih, "（图片缺失）")
    if s.get("caption"):
        tfc = textbox(slide, ix, iy + ih + Inches(0.12), iw, Inches(0.4))
        para(tfc, str(s["caption"]), 12, th["muted"], align=PP_ALIGN.CENTER, font=th["body_font"], first=True)


def layout_end(slide, th, s):
    bg(slide, th["primary"])
    tf = textbox(slide, Inches(1), Inches(3.0), Inches(11.3), Inches(1.6), MSO_ANCHOR.MIDDLE)
    para(tf, s.get("title") or "谢谢", 48, th["on_primary"], bold=True, align=PP_ALIGN.CENTER, font=th["title_font"], first=True)
    if s.get("subtitle"):
        para(tf, s["subtitle"], 18, th["light"], align=PP_ALIGN.CENTER, font=th["body_font"])


LAYOUTS = {
    "cover": layout_cover, "agenda": layout_agenda, "section": layout_section,
    "bullets": layout_bullets, "two_col": layout_two_col, "kpi": layout_kpi,
    "chart": layout_chart, "table": layout_table, "image": layout_image, "end": layout_end,
}


# ── 封面缩略图(方案 A):Pillow 画封面 → 注入 pptx 的 docProps/thumbnail.jpeg ──
def _load_cjk_font(size):
    """跨平台找一个能渲染中文的 TTF;找不到返回 None(宁可不画也别出方块)。"""
    try:
        from PIL import ImageFont
    except Exception:
        return None
    candidates = [
        "C:/Windows/Fonts/msyh.ttc", "C:/Windows/Fonts/msyhl.ttc", "C:/Windows/Fonts/simhei.ttf",  # Win
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",  # Debian/Ubuntu
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",        # Arch/其它
        # mac:PingFang 仅预装到 macOS 14(Sonoma)。macOS 15 起苹方改为按需资产字体
        # (Font Book 手动下载;下载后落 AssetsV2/com_apple_MobileAsset_Font8/<内容hash>.asset/,
        # 路径含内容 hash 且未必存在,无法硬编码——mpv#14878/Chromium#380313555 同类受害者)。
        # 冬青/黑体/宋体在本机 macOS 27.3 实测仍在固定路径且 Pillow 能加载。
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/Supplemental/Songti.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    ]
    for p in candidates:
        if os.path.isfile(p):
            try:
                return ImageFont.truetype(p, size)
            except Exception:
                pass
    return None


def _cover_thumbnail(spec, th):
    """画一张 16:9 封面(bg + 色条 + 标题 + 副标题 + 角标),返回 JPEG bytes;失败/无字体返回 None。
    整体兜底返回 None 而不是抛异常:render() 只认 None 才走占位剥离,
    若绘制中途抛上去,剥离不执行,模板白图又会留下(全白"封面"回归)。"""
    try:
        from PIL import Image, ImageDraw
        from io import BytesIO
    except Exception:
        return None
    try:
        tf = _load_cjk_font(76)
        if tf is None:
            return None  # 没中文字体 → 放弃缩略图,避免方块
        sf = _load_cjk_font(34) or tf
        ff = _load_cjk_font(22) or tf
        W, H, M = 1280, 720, 96
        img = Image.new("RGB", (W, H), "#" + th["bg"])
        d = ImageDraw.Draw(img)
        d.rectangle([M, 300, M + 150, 314], fill="#" + th["accent"])  # 色条
        # 标题优先取封面页(layout=cover)的,退回 spec 级,让缩略图跟真封面一致
        slides = spec.get("slides", [])
        cover = next((s for s in slides if s.get("layout") == "cover"), (slides[0] if slides else {}))
        title = spec.get("title") or cover.get("title") or "未命名演示"
        sub = spec.get("subtitle") or cover.get("subtitle") or ""
        d.text((M, 196), str(title)[:32], fill="#" + th["ink"], font=tf)
        if sub:
            d.text((M, 344), str(sub)[:48], fill="#" + th["muted"], font=sf)
        n = len(spec.get("slides", []))
        d.text((M, H - 84), "Pinvou · %d 页 · %s" % (n, spec.get("theme", DEFAULT_THEME)),
               fill="#" + th["muted"], font=ff)
        buf = BytesIO()
        img.save(buf, format="JPEG", quality=86)
        return buf.getvalue()
    except Exception:
        return None  # 绘制/编码任何一步失败 → 走占位剥离,绝不留白图


def _inject_thumbnail(pptx_path, jpeg_bytes):
    """封面写入 pptx 包:docProps/thumbnail.jpeg + .rels 关系 + Content_Types(让 PowerPoint/资源管理器也认)。
    jpeg_bytes 为 None 时反向剥离:python-pptx 默认模板自带一张纯白占位缩略图,
    画不出真封面时若把它留在包里,产物卡会提取到全白图渲染成一大块空白封面
    (macOS 15 起苹方改为按需资产字体后,mac 生成的每一份 PPT 都中招)。
    剥离时连 .rels 里的 thumbnail 关系一起删(悬空关系会让严格解析器报错),
    前端读不到缩略图即回退紧凑图标态。两种模式共用同一次包重写。"""
    import zipfile
    import re
    # The rewrite goes through a hidden temp name (consistent with the
    # hidden-name convention of the session inventory / stage directories):
    # pptx_path is always the pending file inside a hidden stage (make_pptx's
    # .pptx-* stage), so the thumbnail temp file — and any mid-rewrite
    # failure — stays inside the hidden stage and never lands in the visible
    # artifacts directory; the finally block removes it as a backstop, and
    # after a successful replace the temp name no longer exists, so cleanup
    # is a no-op. Publishing remains an atomic os.replace (within the same
    # directory).
    tmp = os.path.join(os.path.dirname(pptx_path), "." + os.path.basename(pptx_path) + ".tmp")
    try:
        with zipfile.ZipFile(pptx_path, "r") as zin:
            ct = zin.read("[Content_Types].xml").decode("utf-8")
            rels = zin.read("_rels/.rels").decode("utf-8")
            if jpeg_bytes:
                if 'Extension="jpeg"' not in ct:
                    ct = ct.replace("</Types>", '<Default Extension="jpeg" ContentType="image/jpeg"/></Types>')
                if "thumbnail.jpeg" not in rels:
                    rel = ('<Relationship Id="rIdThumb" '
                           'Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail" '
                           'Target="docProps/thumbnail.jpeg"/>')
                    rels = rels.replace("</Relationships>", rel + "</Relationships>")
            else:
                # Strip mode: remove the thumbnail relationship (attribute
                # order is irrelevant; the match is bounded to a single tag).
                rels = re.sub(r'<Relationship\b[^>]*\bTarget="docProps/thumbnail\.jpeg"[^>]*/>', "", rels)
            with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as zout:
                for n in zin.namelist():
                    # Skip these: [Content_Types].xml and _rels/.rels are
                    # written separately after the rewrite; an old thumbnail
                    # is replaced/removed by ours (avoids duplicate names).
                    if n in ("[Content_Types].xml", "_rels/.rels", "docProps/thumbnail.jpeg"):
                        continue
                    zout.writestr(n, zin.read(n))
                zout.writestr("[Content_Types].xml", ct)
                zout.writestr("_rels/.rels", rels)
                if jpeg_bytes:
                    zout.writestr("docProps/thumbnail.jpeg", jpeg_bytes)
        os.replace(tmp, pptx_path)
    finally:
        if os.path.lexists(tmp):
            try:
                os.unlink(tmp)
            except OSError:
                pass


def render(spec, out_path):
    th = THEMES.get(spec.get("theme"), THEMES[DEFAULT_THEME])
    prs = Presentation()
    prs.slide_width = SLIDE_W
    prs.slide_height = SLIDE_H
    blank = prs.slide_layouts[6]
    for s in spec.get("slides", []):
        slide = prs.slides.add_slide(blank)
        fn = LAYOUTS.get(s.get("layout"), layout_bullets)
        try:
            fn(slide, th, s)
        except Exception as e:
            bg(slide, th["bg"])
            tf = textbox(slide, Inches(1), Inches(3), Inches(11), Inches(1))
            para(tf, "[本页渲染失败: %s]" % e, 14, "C0282D", first=True)
    prs.save(out_path)
    try:
        # 封面缩略图(方案 A):画得出真封面就注入,画不出就把模板白图占位剥掉,
        # 两条路都不给产物卡留一张全白"封面"。失败不影响主产物。
        _inject_thumbnail(out_path, _cover_thumbnail(spec, th))
    except Exception as e:
        print("  (缩略图处理跳过: %s)" % e, file=sys.stderr)  # 别写 stdout,MCP 模式下会污染 JSON-RPC
    return len(spec.get("slides", []))


# ════════════════════════════════════════════════════════════════
#  MCP server 部分(make_pptx 工具 + JSON-RPC over stdio,骨架对齐 obsidian)
#  上面是内联的渲染器(THEMES/版式/封面/render);下面是工具包装。
# ════════════════════════════════════════════════════════════════
import re

# The MCP protocol requires UTF-8 stdio: Windows defaults to GBK, and the
# C/legacy POSIX locales passed through by the engine break JSON encoding of
# Chinese text too. reconfigure() keeps the stream object alive (replacing
# TextIOWrapper directly raises "I/O operation on closed file" when pytest
# capture is torn down); streams that do not support reconfigure are left as
# they are. stdin/stdout set errors="strict" explicitly (identical to the
# default when errors is omitted — no semantic change); stderr must carry
# errors="backslashreplace" explicitly — passing only encoding to reconfigure
# resets errors to "strict", and exception messages often carry lone-surrogate
# escapes for paths GBK cannot decode, so render()'s fallback thumbnail print
# would raise UnicodeEncodeError in the graceful-degradation path and turn a
# degradable diagnostic into a -32603 internal error. Diagnostics must
# degrade, never blow up the handler.
for _stream, _errors in ((sys.stdin, "strict"), (sys.stdout, "strict"),
                         (sys.stderr, "backslashreplace")):
    try:
        _stream.reconfigure(encoding="utf-8", errors=_errors)
    except (AttributeError, ValueError):
        pass


def _sanitize_filename(name):
    name = str(name or "演示文稿").strip()
    name = re.sub(r'[\\/:*?"<>|\x00-\x1f]', "", name)   # 去非法字符
    name = name.replace("..", "").strip(". ") or "演示文稿"
    return name[:80]


# DELIBERATE DUPLICATION: pptx and gongwen ship as self-contained packages
# (mcp_catalog.rs extracts a per-file list for each package; no shared import
# across packages), so the session-artifacts staging/publish/sweep machinery is
# intentionally duplicated — every guard/security fix must be applied to BOTH
# copies (gongwen/server.py). Suffix styles intentionally differ per server's
# pre-PR convention: pptx <name>(1).ext, gongwen <title> (2).ext.
# Adversarial occupancy cap: when every candidate name is permanently
# occupied (e.g. an attacker fills stem(1..N).ext), suffix stepping just
# burns CPU with no termination guarantee — raise OSError at the cap and let
# make_pptx's try/except turn it into an error dict: fail gracefully instead
# of spinning forever.
_PUBLISH_CLAIM_MAX_SUFFIX_STEPS = 10000


def _publish_claim(pending, directory, stem, ext):
    """Publish the staged deck to the first free visible name, never overwriting.

    Claiming `stem + ext`, then `stem(1).ext`, `stem(2).ext`..., via os.link makes
    probe+claim atomic on hard-link filesystems and moves past any occupied name
    (including a dangling symlink) on EEXIST. On link-less filesystems or where
    os.link fails with another OSError (EPERM/EACCES/EXDEV/ENOTSUP), the fallback
    reserves the candidate name exclusively with O_CREAT|O_EXCL instead of an
    atomic hardlink claim: a concurrent reader may briefly see file size grow
    while bytes are copied, but an existing file or dangling symlink is never
    overwritten and concurrent publishers never pick the same name. Windows
    CREATE_NEW follows a dangling symlink, so the fallback checks lexists(out)
    and the post-open lstat before copying; non-EEXIST errors from os.open
    propagate immediately rather than spinning. Fallback unlinks `pending` after
    a complete copy (and on partial-write failure removes the claimed output);
    stage cleanup by the caller tolerates a missing pending. Known tradeoff: a
    SIGKILL/OOM mid-copy on a link-less filesystem can leave a partial file under
    the claimed visible name (never overwrites anything; the next publish takes
    the next suffix).
    """
    n = 0
    while True:
        if n >= _PUBLISH_CLAIM_MAX_SUFFIX_STEPS:
            raise OSError(
                errno.EEXIST,
                "no free artifact name after %d candidates" % _PUBLISH_CLAIM_MAX_SUFFIX_STEPS,
            )
        out = (os.path.join(directory, stem + ext) if n == 0
               else "%s(%d)%s" % (os.path.join(directory, stem), n, ext))
        n += 1
        try:
            os.link(pending, out)
            return out
        except FileExistsError:
            continue
        except OSError:
            pass
        # Windows os.open(O_CREAT|O_EXCL) maps to CreateFile(CREATE_NEW), which
        # follows a dangling symlink and creates its target (CPython #160446).
        # Treat any existing directory entry — including a dangling link or
        # reparse point — as occupied before touching it.
        if os.path.lexists(out):
            continue
        try:
            fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o666)
        except FileExistsError:
            continue
        fd_owned = True
        try:
            entry = os.lstat(out)
            if (stat.S_ISLNK(entry.st_mode)
                    or getattr(entry, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
                    or not stat.S_ISREG(entry.st_mode)):
                # Race: a link/reparse point appeared after the lexists preflight.
                os.close(fd)
                fd_owned = False
                continue
            handle = os.fdopen(fd, "wb")
            fd_owned = False
            with handle:
                with open(pending, "rb") as source:
                    shutil.copyfileobj(source, handle)
        except BaseException:
            if fd_owned:
                try:
                    os.close(fd)
                except OSError:
                    pass
            try:
                os.unlink(out)
            except OSError:
                pass
            raise
        try:
            os.unlink(pending)
        except OSError:
            # Tolerate every OSError, not just FileNotFoundError: the caller's
            # TemporaryDirectory cleanup removes the stage anyway, and a
            # transient AV/indexer lock on the fresh file must not flip a
            # completed publish into a reported failure.
            pass
        return out


def _coerce_slides(slides):
    """把模型传来的 slides 归一成 list[dict]。
    - list → 过滤出 dict;
    - str → 先严格 json.loads;失败则逐个抠出顶层 {...} 对象各自解析、坏的跳过
      (模型大纲一长常生成非法 JSON:对象提前闭合 / 数组里塞 key 等)。
    把"整份解析失败 → 空 PPT"降级成"最多丢一两页"。"""
    if isinstance(slides, list):
        return [s for s in slides if isinstance(s, dict)]
    if not isinstance(slides, str):
        return []
    s = slides.strip()
    try:
        v = json.loads(s)
        if isinstance(v, list):
            return [x for x in v if isinstance(x, dict)]
        if isinstance(v, dict):
            return [v]
    except Exception:
        pass
    # 尽力抢救:扫顶层平衡的 {...},逐个解析(字符串内的括号不计深度)
    out, depth, start, in_str, esc = [], 0, -1, False, False
    for i, ch in enumerate(s):
        if in_str:
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch == "{":
            if depth == 0:
                start = i
            depth += 1
        elif ch == "}":
            if depth > 0:
                depth -= 1
                if depth == 0 and start >= 0:
                    try:
                        obj = json.loads(s[start:i + 1])
                        if isinstance(obj, dict):
                            out.append(obj)
                    except Exception:
                        pass
                    start = -1
    return out


_session_artifacts_dir = None


class _SessionArtifactsInvalidError(OSError):
    """Configured artifacts path is relative/malformed (path is never echoed)."""


class _SessionArtifactsRedirectError(OSError):
    """Session/artifacts directory is a symlink/junction redirect."""


def _prepare_session_artifacts_dir(directory):
    # Normalize lexically before the guard: a trailing separator or "/." suffix
    # is stripped by os.path.dirname and makes os.lstat resolve (follow) the
    # final component, so a symlinked redirect could slip past the checks
    # below. normpath does not resolve symlinks, which is exactly what lets
    # lstat see the final component itself; ordinary paths normalize to
    # themselves.
    directory = os.path.normpath(directory)
    if not os.path.isabs(directory):
        raise _SessionArtifactsInvalidError("Invalid session output directory")
    if os.name == "nt" and not os.path.splitdrive(directory)[0]:
        # ntpath.isabs("/foo") is true with an empty drive; resolving it against
        # the process's current drive would silently publish outside the session.
        raise _SessionArtifactsInvalidError("Invalid session output directory")
    session = os.path.dirname(directory)
    if session == directory:
        # Reject filesystem roots ("/", "C:\\", "\\\\server\\share"): the sweep
        # would otherwise scan/delete stage directories at the root.
        raise _SessionArtifactsInvalidError("Invalid session output directory")
    # The application can relocate its sessions root. Reject redirects below
    # that trust anchor, where each session and its artifacts have one owner.
    for path in (session, directory):
        os.makedirs(path, exist_ok=True)
        metadata = os.lstat(path)
        if not stat.S_ISDIR(metadata.st_mode) or (
            getattr(metadata, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
        ):
            raise _SessionArtifactsRedirectError("Redirected session output directory")
    return directory


def _default_artifacts_dir():
    return os.path.join(os.path.expanduser("~"), ".pinvou3", "sessions", "default", "artifacts")


def _session_artifacts_root():
    """Single resolved root shared by startup sweep and publishing: the
    --session-artifacts-dir override when set, otherwise PINVOU3_SESSION_ARTIFACTS
    (or the default session artifacts directory)."""
    if _session_artifacts_dir is not None:
        return _session_artifacts_dir
    return os.environ.get("PINVOU3_SESSION_ARTIFACTS") or _default_artifacts_dir()


def _looks_like_session_artifacts_flag(token):
    """True for abbreviations/near-miss spellings of --session-artifacts-dir.

    Exact rule, applied to the option name (text before "=", lowercased,
    leading dashes stripped, "_" normalized to "-"):
      1. starts with (has as a prefix) any of {"session", "sessions",
         "sesion"}; or
      2. a prefix of the canonical "session-artifacts-dir" at least 4
         characters long — shorter than 4 ("--s", "--se", "--ses") is the
         documented cutoff and is NOT treated as a near-miss; or
      3. otherwise a difflib similarity ratio >= 0.6 against the canonical
         name.
    """
    if not token.startswith("-") or token in ("-", "--"):
        return False
    name = token.split("=", 1)[0].lstrip("-").lower().replace("_", "-")
    if not name:
        return False
    if name.startswith(("session", "sessions", "sesion")):
        return True
    if len(name) >= 4 and "session-artifacts-dir".startswith(name):
        # Short truncations (--sess, --sessio, --session-arti) slip past the
        # prefix list and the similarity ratio and would be silently swallowed
        # into the env/default root; the canonical-prefix rule catches them
        # (mid-string prefixes included) while leaving sub-4-char tokens alone.
        return True
    return difflib.SequenceMatcher(None, name, "session-artifacts-dir").ratio() >= 0.6


def _parse_session_artifacts_arg(argv):
    """Return the --session-artifacts-dir value (None when flag is not given).

    Both `--session-artifacts-dir=/abs/dir` and `--session-artifacts-dir /abs/dir`
    are accepted. Prefer the `=` form when a value could start with `-` (argparse
    treats a leading `-` token in space form as an option). Unknown arguments
    pass through so host/MCP flags are unaffected — except abbreviations and
    near-miss spellings of this flag (see `_looks_like_session_artifacts_flag`
    for the exact rule: session*/sesion prefixes, canonical-name prefixes of 4+
    characters, similarity >= 0.6), which fail fast on stderr with SystemExit(2)
    instead of being silently swallowed into a publish into the env/default
    root. Empty/whitespace values raise ValueError; a bare
    `--session-artifacts-dir` without a value raises SystemExit(2).
    """
    parser = argparse.ArgumentParser(prog="pinvou3-pptx", add_help=False,
                                     allow_abbrev=False)
    parser.add_argument("--session-artifacts-dir", default=None)
    args, unknown = parser.parse_known_args(argv)
    for token in unknown:
        # allow_abbrev=False already rejects prefix shortcuts; this scan also
        # catches near-miss spellings. The correctly spelled flag is consumed
        # by the parser and never lands in unknown.
        if _looks_like_session_artifacts_flag(token):
            print("Unknown flag: %s (expected --session-artifacts-dir)"
                  % token.split("=", 1)[0], file=sys.stderr)
            raise SystemExit(2)
    value = args.session_artifacts_dir
    if value is not None and not value.strip():
        raise ValueError("--session-artifacts-dir must be a non-empty path")
    return value


# Crash residue: when a process is killed by SIGKILL/OOM, its hidden .pptx-*
# stage directories stay in the artifacts directory forever (the session
# inventory skips them by the hidden-name convention, so the growth is
# invisible). At startup, sweep prefix directories whose mtime is older than
# 1 hour: an active render lasts seconds to a few minutes, so a stage just
# created by a concurrent process is never swept by mistake. The sweep
# ignores all failures and never blocks server startup; it deletes only
# directories with this tool's prefix and never follows symlinks.
_STAGE_DIR_PREFIX = ".pptx-"
_STAGE_DIR_MAX_AGE_SECONDS = 3600


# DELIBERATE DUPLICATION: same rationale as _publish_claim above — pptx and
# gongwen are self-contained packages, so this sweep is duplicated on purpose;
# sync every guard/security fix to gongwen/server.py (the stage prefix and
# suffix styles stay per-server by design).
def _sweep_stale_stage_dirs(artifacts_root, now=None):
    now = time.time() if now is None else now
    # Validate the root before sweeping: a symlinked artifacts root makes the
    # scan land inside a real directory this session does not own (the link
    # TARGET), deleting someone else's staging leftovers; a relative root
    # depends on the unvalidated startup cwd (the publish guard rejects
    # relative session directories too). lstat each of dirname and the root
    # itself (same idiom as the publish guard: relocation above the sessions
    # root stays allowed); symlinked ancestor components (macOS /var →
    # /private/var) resolve to the same directory publishing uses and are
    # unaffected. Skip the sweep entirely when validation fails — it is
    # opportunistic cleanup, never worth deleting in the wrong place.
    root = os.path.normpath(artifacts_root)
    if not os.path.isabs(root):
        return
    if os.path.dirname(root) == root:
        # Same filesystem-root rejection as the publish guard: the sweep must
        # not scan (let alone delete stage directories at) "/", "C:\\", or a
        # UNC root — publishing rejects such a root, so sweeping it would be
        # asymmetric.
        return
    for path in (os.path.dirname(root), root):
        try:
            metadata = os.lstat(path)
        except OSError:
            return
        if not stat.S_ISDIR(metadata.st_mode) or (
            getattr(metadata, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
        ):
            return
    try:
        entries = list(os.scandir(root))
    except OSError:
        return
    for entry in entries:
        if not entry.name.startswith(_STAGE_DIR_PREFIX):
            continue
        try:
            if not entry.is_dir(follow_symlinks=False):
                continue
            st = entry.stat(follow_symlinks=False)  # lstat via the DirEntry cache
            if now - st.st_mtime < _STAGE_DIR_MAX_AGE_SECONDS:
                continue
            # rmtree only rejects symlinks (os.path.islink); a Windows junction
            # is not a symlink (islink has returned False for junctions since
            # 3.8) but is a reparse point — a junction passes
            # is_dir(follow_symlinks=False) while rmtree would delete straight
            # through the junction's TARGET. The publish guard rejects junction
            # directories with the same reparse-bit test, so this must skip
            # them on the same terms before deleting: a planted
            # ".pptx-old" junction may only be skipped, never followed.
            # On POSIX, symlinks are already excluded by
            # is_dir(follow_symlinks=False), so this check is inert there.
            if getattr(st, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                continue  # never rmtree through a junction/reparse point
            shutil.rmtree(entry.path, ignore_errors=True)
        except OSError:
            continue


def make_pptx(theme="business-blue", slides=None, filename="演示文稿"):
    # 模型常把 slides 序列化成 JSON 字符串传入,且大纲一长就容易生成非法 JSON。
    # _coerce_slides 严格失败时逐个抢救顶层 {...}(坏页跳过);彻底空则下面 loud error,
    # 让模型重试 —— 绝不静默产出空 PPT。
    slides = _coerce_slides(slides)
    if not slides:
        return {"ok": False,
                "error": "slides 为空或无法解析为合法 JSON 数组。请重新调用 make_pptx,"
                         "slides 传一个数组,每页一个对象,例如 "
                         "[{\"layout\":\"cover\",\"title\":\"...\"},{\"layout\":\"bullets\",\"title\":\"...\",\"bullets\":[\"...\"]}]。"}
    theme = _resolve_theme(theme)
    # 落盘目录:优先用 app 注入的会话产物目录;否则用用户可写的 ~/.pinvou3 默认产物目录。
    # 绝不用 os.getcwd() —— MCP server 的 cwd 是 app 安装目录(release 下是 Program Files,
    # 写入会因无权限直接失败,且文件也不该落进程序目录)。
    # Publish the same root whether configured via flag or PINVOU3_SESSION_ARTIFACTS:
    # stage hidden inside art and claim a fresh visible name without overwriting.
    name = _sanitize_filename(filename) + ".pptx"
    if name.startswith("~$"):
        # Session inventories skip office lock files, so add a prefix to keep
        # the artifact visible. _sanitize_filename already strips leading
        # dots, so the "." branch here is unreachable (dot-leading names are
        # visible after normalization anyway).
        name = "PPT-" + name
    spec = {"theme": theme, "slides": slides}
    try:
        art = _prepare_session_artifacts_dir(_session_artifacts_root())
    except (ValueError, OSError) as e:
        # Structured exception types never echo the configured path.
        if isinstance(e, _SessionArtifactsRedirectError):
            return {"ok": False,
                    "error": "配置的会话产物目录是符号链接/junction 重定向，已拒绝写入。"}
        if isinstance(e, (_SessionArtifactsInvalidError, ValueError)):
            return {"ok": False, "error": "已配置的会话产物目录路径无效（必须是绝对路径且不能是文件系统根目录）。"}
        return {"ok": False, "error": "无法创建已配置的 PPT 产物目录。"}
    try:
        # The remote inventory scans this directory as soon as the turn
        # succeeds. Publish only a completed deck, on the same filesystem.
        # A stage-cleanup failure after publishing (a scanner or indexer
        # holding the freshly written temp) must not flip an already
        # published deck into a reported failure and a colliding retry.
        published = False
        try:
            with tempfile.TemporaryDirectory(prefix=".pptx-", dir=art) as stage:
                pending = os.path.join(stage, "deck.tmp")
                n = render(spec, pending)
                stem, ext = os.path.splitext(name)
                out = _publish_claim(pending, art, stem, ext)
                published = True
        except Exception:
            if not published:
                raise
        return {"ok": True, "path": out, "slides": n, "theme": theme}
    except Exception as e:
        return {"ok": False, "error": str(e)}


# ── per-layout anyOf branches for slides.items (2026-11-04) ───────────────
# Background: Kimi K3 constrained decoding tends toward minimal legal
# completions on "large payloads with deeply nested optional fields" — the
# old flat items marked only layout required, so the model repeatedly
# produced layout+title shells and dropped every other optional field
# (2026-11-04 real user session: 7 calls, 5 with dropped fields). Incident
# anchor: k3 once emitted slides:[] 27 times in a row (an itemless array
# gets completed to the minimal legal value []); a 2026-11-04 retest showed
# the old schema already producing 4KB+ complete bodies in a fresh single
# turn, and the 27-in-a-row run did not reproduce — but field loss under
# long-context / multi-turn failure anchoring is still real.
# Mitigation = per-layout anyOf: each branch is an explicit type:object,
# the layout enum collapses to a single value (picking the branch picks the
# layout), and required carries only the fields the layout's render function
# reads whose absence yields a blank body (2026-11-05 required final ruling:
# a field may be required only when leaving it blank is a business error;
# agenda/end render the semantically complete fallback pages 「目录」/「谢谢」
# (table of contents / thank you) for a blank title, so title left those two
# branches' required). 2026-11-04 live probe A2: this shape was the only run
# where all 10 pages met the layout brief, at +6% byte cost; the control
# group ("every field required") produced blank values + enum guessing
# (+76% tokens, disproved). The walle validator lists anyOf as a first-class
# member (upstream ValidateAnyOf); "branches must be explicit type:object
# and type must not share a level with anyOf" is the CodeWhale engine
# mirror's own stricter policy (in place since f1eb10efc; walle lite accepts
# type beside anyOf — verified against MoonshotAI/walle upstream main on
# 2026-11-05). The resource budgets were aligned to the walle conf.go source
# defaults on 2026-11-05 (anyOf ≤500, total properties ≤3000, nesting depth
# ≤30, enum values ≤1000, enum literals ≤75000 bytes; encoded bytes 120000
# and the enum-length check threshold 250 unchanged; source comparison, not
# a documented clause). Loosening them means changing the CodeWhale
# constants and syncing the parent-repo mirror scripts. The T11 engine
# batch (CodeWhale #143–#146) landed on the parent gitlink through the
# 2026-11-24 close-out re-pin, so the aligned budgets are the shipped
# caps: the union's ceiling is the layout count and an 11th layout is an
# ordinary branch addition ("just add a branch"). The union itself is
# legal on the shipped engine: nested multi-branch anyOf is kept and
# accepted as-is (flattening happens only at the root combination level).
def _slides_item_branch(layout, layout_label, required, blurb, fields):
    """Build one per-layout branch of slides.items: explicit type:object
    plus that layout's own required.

    required takes only the fields the render function reads whose absence
    yields a blank body (2026-11-05 final ruling, single criterion: a field
    may be required only when leaving it blank is a business error);
    pure-decoration fields (cover's subtitle/date, two_col's column titles)
    stay optional, so constrained decoding's minimal-completion tendency is
    not pushed into filling blanks (disproved by the probe's control group).
    agenda/end fall back on the render side to 「目录」/「谢谢」 for a blank
    title — a complete page either way — so their title stays out of
    required.
    """
    properties = {
        "layout": {
            "type": "string",
            "enum": [layout],
            "description": "版式:%s" % layout_label,
        },
    }
    # The fields constants (_SLIDE_TITLE, _ITEMS_LEAF) are shared by several
    # branches; deepcopy gives each branch its own copy — otherwise any
    # future in-process schema rewrite (such as strict mode's nullable
    # annotation) would leak through the shared nodes into every layout
    # branch. tools/list goes through JSON serialization, so the copies are
    # byte-identical to the originals on the wire.
    properties.update(copy.deepcopy(fields))
    return {
        "type": "object",
        "description": blurb,
        "properties": properties,
        "required": required,
    }


_SLIDE_TITLE = {"type": "string", "description": "页标题"}

# Shared items anyOf for agenda/kpi: a whole-string entry is used as-is; an
# object goes through {num, label}. Neither num nor label enters required:
# agenda draws its own numbering and a label-only entry is legal — the
# renderer falls back to "" for None (_item_num_label); the object branch
# therefore must not carry required.
_ITEMS_LEAF = {
    "type": "array",
    "items": {
        "anyOf": [
            {"type": "string"},
            {
                "type": "object",
                "properties": {
                    "num": {"type": "string", "description": "大数字,如 68%"},
                    "label": {"type": "string", "description": "指标说明"},
                },
            },
        ],
    },
}

_SLIDES_ITEMS_ANY_OF = [
    _slides_item_branch(
        "cover", "封面页", ["layout", "title"],
        "封面页:必填 title;subtitle/date 可选",
        {
            "title": {"type": "string", "description": "主标题"},
            "subtitle": {"type": "string", "description": "副标题"},
            "date": {"type": "string", "description": "日期"},
        },
    ),
    _slides_item_branch(
        "agenda", "目录页", ["layout", "items"],
        "目录页:必填 items(章节条目数组,最多 6 条);title 可选,缺省「目录」",
        {
            "title": _SLIDE_TITLE,
            "items": dict(_ITEMS_LEAF, description="章节条目数组(最多 6 条):字符串,或 {num, label}"),
        },
    ),
    _slides_item_branch(
        "section", "章节分隔页", ["layout", "title"],
        "章节分隔页:只要 layout+title",
        {"title": _SLIDE_TITLE},
    ),
    _slides_item_branch(
        "bullets", "要点页", ["layout", "title", "bullets"],
        "要点页:必填 bullets(要点字符串数组)",
        {
            "title": _SLIDE_TITLE,
            "bullets": {"type": "array", "items": {"type": "string"},
                        "description": "要点,每条一个字符串"},
        },
    ),
    _slides_item_branch(
        "two_col", "双栏对比页", ["layout", "title", "left", "right"],
        "双栏对比页:必填 left/right 两栏要点;leftTitle/rightTitle 可选",
        {
            "title": _SLIDE_TITLE,
            "leftTitle": {"type": "string", "description": "左栏标题"},
            "left": {"type": "array", "items": {"type": "string"}, "description": "左栏要点"},
            "rightTitle": {"type": "string", "description": "右栏标题"},
            "right": {"type": "array", "items": {"type": "string"}, "description": "右栏要点"},
        },
    ),
    _slides_item_branch(
        "kpi", "大数字指标页", ["layout", "title", "items"],
        "大数字指标页:必填 items(最多 4 个 {num, label})",
        {
            "title": _SLIDE_TITLE,
            "items": dict(_ITEMS_LEAF, description="指标数组(最多 4 个):{num, label} 或字符串"),
        },
    ),
    _slides_item_branch(
        "chart", "图表页", ["layout", "title", "categories", "series"],
        "图表页:必填 categories+series;chartType 缺省 bar",
        {
            "title": _SLIDE_TITLE,
            "chartType": {"type": "string", "enum": ["bar", "line", "pie"],
                          "description": "图表类型,缺省 bar"},
            "categories": {"type": "array", "items": {"type": "string"},
                           "description": "类目轴标签"},
            "series": {
                "type": "array",
                "description": "数据系列,data 与 categories 等长",
                "items": {
                    "type": "object",
                    "properties": {
                        # name optional: single-series charts hide the
                        # legend, so a forced invented name is pure
                        # friction; the renderer falls back to "".
                        "name": {"type": "string", "description": "系列名"},
                        "data": {"type": "array", "items": {"type": "number"},
                                 "description": "与 categories 等长的数值"},
                    },
                    "required": ["data"],
                },
            },
        },
    ),
    _slides_item_branch(
        "table", "表格页", ["layout", "title", "headers", "rows"],
        "表格页:必填 headers+rows,每行与 headers 等长",
        {
            "title": _SLIDE_TITLE,
            "headers": {"type": "array", "items": {"type": "string"}, "description": "表头"},
            "rows": {
                "type": "array",
                "description": "行数据,每行是与 headers 等长的单元格数组",
                "items": {"type": "array", "items": {"type": "string"}},
            },
        },
    ),
    _slides_item_branch(
        "image", "图片页", ["layout", "title"],
        "图片页:image 缺了显示占位框(不强制编造路径);bullets 作侧栏说明,caption 作图注",
        {
            "title": _SLIDE_TITLE,
            "bullets": {"type": "array", "items": {"type": "string"},
                        "description": "图片旁的说明要点"},
            "image": {"type": "string", "description": "本地图片绝对路径(可选,缺了显示占位框)"},
            "caption": {"type": "string", "description": "图注"},
        },
    ),
    _slides_item_branch(
        "end", "结尾页", ["layout"],
        "结尾页:layout 即完整,标题缺省「谢谢」;subtitle 可选",
        {
            "title": _SLIDE_TITLE,
            "subtitle": {"type": "string", "description": "副标题"},
        },
    ),
]

TOOL_DEFS = [{
    "name": "make_pptx",
    "description": (
        "本地直出可编辑 PowerPoint(.pptx):输入结构化 deck(主题 + slides 数组),"
        "套主题模板渲染生成,真·可编辑图表,数据不出机。生成后拿到 path,需再调 present_artifact 上卡。"
    ),
    "inputSchema": {
        "type": "object",
        "properties": {
            "theme": {
                "type": "string",
                "description": ("主题(按 PPT 内容自动选):business-blue/tech-dark/gov-red/creative-purple/"
                                "fresh-green/warm-orange/navy-gold/minimal-mono/midnight。缺省 business-blue"),
            },
            "slides": {
                "type": "array",
                "description": (
                    "deck 的 slides 数组。每页一个对象,`layout` 选版式,并**按版式填该分支"
                    "required 的正文字段**(agenda/bullets/two_col/kpi/chart/table 缺正文"
                    "字段会得到空白正文页)。每版式的必填字段已写进对应分支的 required:\n"
                    "- cover: {title}(subtitle/date 可选)\n"
                    "- agenda: {items}  章节条目数组;title 可选,缺省「目录」\n"
                    "- section: {title}  ← 章节分隔页\n"
                    "- bullets: {title, bullets}  要点数组\n"
                    "- two_col: {title, left, right}(leftTitle/rightTitle 可选)\n"
                    "- kpi: {title, items}  最多4个大数字\n"
                    "- chart: {title, chartType?, categories, series}\n"
                    "- table: {title, headers, rows}\n"
                    "- image: {title}(image/bullets/caption 可选)\n"
                    "- end: layout 即完整(subtitle 可选;标题缺省「谢谢」)  ← 结尾页\n"
                    "正文版式(agenda/bullets/two_col/kpi/chart/table)要有真实内容/数据,不要只放标题。"
                ),
                # Per-layout anyOf: one branch per layout, each branch's
                # required listing that layout's semantically required fields
                # — the mitigation for constrained decoding's (Kimi K3 et
                # al.) minimal legal-completion tendency. Incident anchor:
                # k3 once emitted slides:[] 27 times in a row (an itemless
                # array gets completed to []); the 2026-11-04 retest no
                # longer reproduced it on a fresh single turn, but field
                # loss under long context / multi-turn remains (real
                # session: 7 calls, 5 dropped) — see the full comment above
                # _SLIDES_ITEMS_ANY_OF. Note: the items node allows only
                # description beside anyOf (MFJS spec: type must not share
                # a level with anyOf).
                "items": {
                    "description": (
                        "一页 = 一个版式分支:layout 的单值 enum 选中分支,"
                        "各分支 required 列出该版式必填字段"
                    ),
                    "anyOf": _SLIDES_ITEMS_ANY_OF,
                },
            },
            "filename": {"type": "string", "description": "文件名(不含扩展名),缺省 演示文稿"},
        },
        "required": ["slides"],
    },
}]
DISPATCH = {"make_pptx": make_pptx}


def _send(msg):
    sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def _result(req_id, result):
    _send({"jsonrpc": "2.0", "id": req_id, "result": result})


def _error(req_id, code, message):
    _send({"jsonrpc": "2.0", "id": req_id, "error": {"code": code, "message": message}})


def _handle(msg):
    method = msg.get("method")
    req_id = msg.get("id")
    if req_id is None:
        return
    if method == "initialize":
        _result(req_id, {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "pinvou3-pptx", "version": "1.0.0"},
        })
    elif method == "tools/list":
        _result(req_id, {"tools": TOOL_DEFS})
    elif method == "tools/call":
        params = msg.get("params") or {}
        name = params.get("name")
        fn = DISPATCH.get(name)
        if fn is None:
            _error(req_id, -32601, "unknown tool: %s" % name)
            return
        args = params.get("arguments") or {}
        result = fn(**args)
        _result(req_id, {"content": [{"type": "text", "text": json.dumps(result, ensure_ascii=False)}]})
    else:
        _error(req_id, -32601, "method not found: %s" % method)


def main():
    global _session_artifacts_dir
    try:
        requested = _parse_session_artifacts_arg(sys.argv[1:])
        if requested is not None:
            _session_artifacts_dir = _prepare_session_artifacts_dir(requested)
    except (ValueError, OSError) as exc:
        if isinstance(exc, _SessionArtifactsRedirectError):
            reason = "redirected path"
        elif isinstance(exc, (_SessionArtifactsInvalidError, ValueError)):
            reason = "invalid or relative path"
        else:
            reason = "creation failed"
        print("Invalid session artifacts directory: %s" % reason, file=sys.stderr)
        raise SystemExit(2)
    # Sweep the same resolved root that make_pptx publishes into.
    _sweep_stale_stage_dirs(_session_artifacts_root())
    for line in sys.stdin:
        line = line.lstrip("﻿").strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue
        try:
            _handle(msg)
        except Exception as e:
            rid = msg.get("id") if isinstance(msg, dict) else None
            if rid is not None:
                _error(rid, -32603, "internal error: %s" % e)


if __name__ == "__main__":
    main()
