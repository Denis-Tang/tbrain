"""Render publication-style README figures from docs/eval/v24_summary.json.

Usage:  python docs/figures/make_figures.py
Requires: matplotlib and an available Chinese sans-serif font (e.g. Microsoft YaHei).
Style:  Publication semantic palette (inspired by Nature/engineering-figure-agent).
        Quantitative values are read from docs/eval/v24_summary.json; descriptive
        footnotes follow the frozen V2.4 evaluation record.
"""

from __future__ import annotations

import json
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.patches import FancyArrowPatch, FancyBboxPatch, Patch  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
DATA = json.loads((ROOT / "docs" / "eval" / "v24_summary.json").read_text(encoding="utf-8"))
OUT = ROOT / "docs" / "figures"

# Semantic Publication Palette (consistent across all figures & architecture diagram)
BLUE_MAIN = "#0F4D92"
BLUE_SOFT = "#3775BA"
BLUE_TINT = "#D6E6F5"
GREEN_MAIN = "#2E8B57"
AMBER_MAIN = "#D9822B"
AMBER_TINT = "#FBE7C6"
RED_MAIN = "#B64342"
RED_TINT = "#F5D7D6"
NEUTRAL = "#CBD5E1"
NEUTRAL_DARK = "#64748B"
INK = "#1E293B"
SPINE = "#475569"
GRID = "#E2E8F0"
WHITE = "#FFFFFF"

plt.rcParams.update({
    "font.family": ["Microsoft YaHei", "DengXian", "SimHei", "Arial", "sans-serif"],
    "font.size": 10,
    "axes.edgecolor": SPINE,
    "axes.linewidth": 1.0,
    "axes.labelcolor": INK,
    "axes.titlecolor": INK,
    "axes.titlesize": 11.5,
    "axes.titleweight": "bold",
    "axes.titlelocation": "left",
    "axes.spines.top": False,
    "axes.spines.right": False,
    "axes.grid": True,
    "axes.grid.axis": "y",
    "grid.color": GRID,
    "grid.linewidth": 0.75,
    "grid.linestyle": "--",
    "xtick.color": INK,
    "ytick.color": NEUTRAL_DARK,
    "xtick.major.size": 4,
    "ytick.major.size": 4,
    "text.color": INK,
    "legend.frameon": False,
    "figure.facecolor": WHITE,
    "axes.facecolor": WHITE,
    "axes.unicode_minus": False,
})


def save(fig, name: str) -> None:
    path = OUT / f"{name}.png"
    fig.savefig(path, dpi=300, facecolor=WHITE, bbox_inches="tight", pad_inches=0.18)
    plt.close(fig)
    print("wrote", path.relative_to(ROOT))


def pct_err(p: float, ci: list[float]) -> list[list[float]]:
    return [[(p - ci[0]) * 100], [(ci[1] - p) * 100]]


def add_header(fig, title: str, subtitle: str, y_title: float = 0.99, y_sub: float = 0.925) -> None:
    fig.text(0.01, y_title, title, fontsize=13, fontweight="bold", color=INK, ha="left", va="top")
    fig.text(0.01, y_sub, subtitle, fontsize=9.2, color=NEUTRAL_DARK, ha="left", va="top")


def add_footnote(fig, text: str) -> None:
    fig.text(0.01, -0.02, text, fontsize=8.2, color=NEUTRAL_DARK, ha="left", va="top")


# ── 1. LoCoMo 1,986 by category (Capability Profile, no internal V2.2) ───────
def fig_locomo() -> None:
    d = DATA["locomo_full_1986"]
    ab = DATA["dreaming_ablation"]["locomo_100q_correct"]
    zh_meta = {
        "Adversarial": ("对抗拒答", "不胡编未提及事实", BLUE_MAIN),
        "Single-hop": ("单跳检索", "找回单条历史原话", BLUE_MAIN),
        "Temporal": ("时间推理", "按先后顺序判断", BLUE_SOFT),
        "Multi-hop": ("多跳推理", "跨多场拼合线索", "#64748B"),
        "Open-domain": ("开放推断", "结合上下文联想", "#64748B"),
    }
    order = ["Adversarial", "Single-hop", "Temporal", "Multi-hop", "Open-domain"]
    cat_map = {c["name"]: c for c in d["categories"]}
    cats = [cat_map[name] for name in order]

    fig, ax = plt.subplots(figsize=(9.2, 4.7))
    fig.subplots_adjust(top=0.79, bottom=0.18, left=0.08, right=0.98)

    o = d["overall"]
    overall_pct = o["v24"] / o["n"] * 100
    ax.axhline(overall_pct, color=AMBER_MAIN, linestyle="--", linewidth=1.35, zorder=2)
    ax.text(
        len(cats) - 0.52, overall_pct + 2.0,
        f"全量总分 {overall_pct:.2f}% ({o['v24']:,}/{o['n']:,})",
        ha="right", va="bottom", fontsize=8.8, fontweight="bold", color="#9A5B13",
        bbox={"boxstyle": "round,pad=0.22", "fc": "#FFFBEB", "ec": AMBER_MAIN, "lw": 0.8},
        zorder=6,
    )

    w = 0.52
    for i, c in enumerate(cats):
        title_zh, desc_zh, col = zh_meta[c["name"]]
        p = c["v24"] / c["n"]
        ci_hi = c["v24_ci95"][1] * 100

        ax.bar(
            i, p * 100, w,
            color=col, edgecolor=col, linewidth=0.8, zorder=3,
            yerr=pct_err(p, c["v24_ci95"]), ecolor=INK, capsize=4.0,
            error_kw={"lw": 1.05, "capthick": 1.05, "zorder": 4},
        )
        ax.text(
            i, ci_hi + 2.2, f"{p * 100:.1f}%",
            ha="center", va="bottom", color=col, fontsize=9.6, fontweight="bold", zorder=5,
        )

    ax.set_xticks(
        range(len(cats)),
        [f"{zh_meta[c['name']][0]}\n{zh_meta[c['name']][1]}\n(n={c['n']})" for c in cats],
        fontsize=8.8,
    )
    ax.set_ylim(0, 112)
    ax.set_yticks(range(0, 101, 20))
    ax.set_ylabel("盲判准确率 (%)", fontsize=10, labelpad=6)

    add_header(
        fig,
        f"LoCoMo 公开长记忆基准（全量 {o['n']:,} 题）分能力表现",
        f"V2.4 + Dreaming + P2 全量总分 {overall_pct:.2f}% · 默认关闭 Dreaming 的 {ab['n']} 题配对抽测为 {ab['off']}%（开启 {ab['on']}%）",
        y_title=0.98, y_sub=0.915,
    )
    ax.legend(
        handles=[
            Patch(facecolor=BLUE_MAIN, edgecolor=BLUE_MAIN, label="强项：拒答 / 单跳检索（>90%）"),
            Patch(facecolor=BLUE_SOFT, edgecolor=BLUE_SOFT, label="较强：时间顺序推理（81%）"),
            Patch(facecolor="#64748B", edgecolor="#64748B", label="已知短板：跨会话多跳与开放推断（~50%）"),
        ],
        loc="upper left", bbox_to_anchor=(0.0, 1.09), ncol=3, fontsize=8.4,
    )
    add_footnote(fig, "注：误差线为 Wilson 95% 置信区间；模型、提示词与判分口径与公开论文不同，不跨口径硬比论文数字。")
    save(fig, "locomo_by_category")


# ── 2. Engineering push recall vs naive BM25 ────────────────────────────────
def fig_push() -> None:
    d = DATA["engineering_push_recall"]
    zh = {
        "All probes": "全部探针",
        "Dev-tuned (proj_tbrain)": "调参项目",
        "Held-out projects": "未参调项目",
    }

    fig, (ax1, ax2) = plt.subplots(
        1, 2, figsize=(9.4, 4.7),
        gridspec_kw={"width_ratios": [1.55, 1.0], "wspace": 0.22},
    )
    fig.subplots_adjust(top=0.74, bottom=0.14, left=0.08, right=0.98)

    w = 0.35
    for i, s in enumerate(d["subsets"]):
        p, q = s["v24"] / s["n"], s["naive"] / s["n"]
        p_hi, q_hi = s["v24_ci95"][1] * 100, s["naive_ci95"][1] * 100

        ax1.bar(
            i - w / 2, p * 100, w, color=BLUE_MAIN, edgecolor=BLUE_MAIN, linewidth=0.8, zorder=3,
            yerr=pct_err(p, s["v24_ci95"]), ecolor=INK, capsize=3.5,
            error_kw={"lw": 1.0, "capthick": 1.0, "zorder": 4},
        )
        ax1.bar(
            i + w / 2, q * 100, w, color=AMBER_TINT, edgecolor=AMBER_MAIN, linewidth=1.1, zorder=3,
            yerr=pct_err(q, s["naive_ci95"]), ecolor=INK, capsize=3.5,
            error_kw={"lw": 1.0, "capthick": 1.0, "zorder": 4},
        )
        ax1.text(
            i - w / 2, p_hi + 2.2, f"{p * 100:.1f}%",
            ha="center", va="bottom", color=BLUE_MAIN, fontsize=8.6, fontweight="bold", zorder=5,
        )
        ax1.text(
            i + w / 2, q_hi + 2.2, f"{q * 100:.1f}%",
            ha="center", va="bottom", color="#9A5B13", fontsize=8.6, fontweight="bold", zorder=5,
        )

    ax1.set_xticks(range(len(d["subsets"])), [f"{zh[s['name']]}\n(n={s['n']})" for s in d["subsets"]], fontsize=9.3)
    ax1.set_ylim(0, 115)
    ax1.set_yticks(range(0, 101, 20))
    ax1.set_ylabel("推送召回率 (%)", fontsize=10, labelpad=6)
    ax1.set_title("(a) 门控推送 vs 朴素 BM25 Top-3", fontsize=10.5, pad=22)
    ax1.legend(
        handles=[
            Patch(facecolor=BLUE_MAIN, edgecolor=BLUE_MAIN, label="V2.4 门控推送"),
            Patch(facecolor=AMBER_TINT, edgecolor=AMBER_MAIN, linewidth=1.1, label="朴素 BM25 Top-3（每轮必推）"),
        ],
        loc="upper left", bbox_to_anchor=(0.0, 1.09), ncol=2, fontsize=8.6,
    )

    c = d["contamination"]
    rows = [
        ("干净探针", c["clean"], BLUE_MAIN),
        ("含分叉回声/模板", c["contaminated"], BLUE_SOFT),
    ]
    for i, (label, s, col) in enumerate(rows):
        p = s["v24"] / s["n"]
        p_hi = s["v24_ci95"][1] * 100
        ax2.bar(
            i, p * 100, 0.48, color=col, edgecolor=col, linewidth=0.8, zorder=3,
            yerr=pct_err(p, s["v24_ci95"]), ecolor=INK, capsize=3.5,
            error_kw={"lw": 1.0, "capthick": 1.0, "zorder": 4},
        )
        ax2.text(
            i, p_hi + 2.2, f"{p * 100:.1f}%\n({s['v24']}/{s['n']})",
            ha="center", va="bottom", color=col, fontsize=8.6, fontweight="bold", zorder=5,
        )

    ax2.set_xticks([0, 1], [f"{r[0]}\n(n={r[1]['n']})" for r in rows], fontsize=9.3)
    ax2.set_ylim(0, 115)
    ax2.set_yticks(range(0, 101, 20))
    ax2.set_title("(b) V2.4 按探针纯净度拆分", fontsize=10.5, pad=22)

    a = d["avg_injected_chars_per_turn"]
    clean = c["clean"]
    add_header(
        fig,
        "真实工程回放：门控推送召回率与探针纯净度分析",
        f"3 个真实项目 · 77 场会话按时间顺序回放 · 均摊注入体积：门控 {a['v24']:.0f} 字符/轮 vs 朴素 {a['naive']:.0f} 字符/轮",
        y_title=0.98, y_sub=0.915,
    )
    add_footnote(
        fig,
        f"注：误差线为 Wilson 95% 置信区间；干净探针（{clean['v24']/clean['n']*100:.1f}%，{clean['v24']}/{clean['n']}）已同时剔除分叉回声与 IDE 模板头，朴素基线未在该子集单独测量。",
    )
    save(fig, "push_recall")


# ── 3. Random 100 held-out real turns ──────────────────────────────────────
def fig_random100() -> None:
    d = DATA["random_100_held_out_turns"]
    total = sum(d[k] for k in ("silent", "helpful_cross_session", "forked_session_echo", "boilerplate_noise", "irrelevant_false_push"))
    non_echo = total - d["forked_session_echo"]
    noise_total = d["boilerplate_noise"] + d["irrelevant_false_push"]
    prec = d["helpful_cross_session"] / (d["helpful_cross_session"] + noise_total) * 100

    parts = [
        ("保持静默", d["silent"], NEUTRAL, INK),
        ("有用的跨会话召回", d["helpful_cross_session"], GREEN_MAIN, WHITE),
        ("分叉会话原文回声", d["forked_session_echo"], "#93C5FD", INK),
        ("IDE 模板头误推", d["boilerplate_noise"], "#F2B84B", INK),
        ("无关误推", d["irrelevant_false_push"], RED_MAIN, WHITE),
    ]

    fig, ax = plt.subplots(figsize=(9.2, 2.9))
    fig.subplots_adjust(top=0.70, bottom=0.28, left=0.03, right=0.98)

    left = 0
    for label, v, col, txt_col in parts:
        ax.barh(0, v, left=left, color=col, edgecolor=WHITE, linewidth=1.6, height=0.52, zorder=3)
        ax.text(
            left + v / 2, 0, f"{v}%",
            ha="center", va="center", fontsize=10, color=txt_col, fontweight="bold", zorder=4,
        )
        left += v

    ax.set_xlim(0, total)
    ax.set_ylim(-0.5, 0.55)
    ax.set_yticks([])
    ax.grid(False)
    ax.spines["left"].set_visible(False)
    ax.set_xticks(range(0, 101, 20))
    ax.set_xlabel(f"占比（%，未参与调参项目中均匀随机抽取的 {total} 条真实用户输入）", fontsize=9.2, labelpad=6)

    add_header(
        fig,
        f"未参与调参项目 {total} 条真实输入的推送盲审分布",
        f"剔除 {d['forked_session_echo']} 条分叉回声后的 {non_echo} 条有效样本：有用召回 {d['helpful_cross_session']} 条 vs 误推与噪声 {noise_total} 条（触发后精度约 {prec:.0f}%）",
        y_title=0.97, y_sub=0.86,
    )
    fig.legend(
        handles=[Patch(facecolor=c, edgecolor=c, label=f"{l} ({v})") for l, v, c, _ in parts],
        loc="lower center", bbox_to_anchor=(0.5, 0.01), ncol=5, fontsize=8.6, handlelength=1.2, columnspacing=1.2,
    )
    save(fig, "random100_push_audit")


# ── 4. Anti-pollution, shared denominator ──────────────────────────────────
def fig_pollution() -> None:
    d = DATA["anti_pollution_v3"]["shared_denominator"]
    zh = {
        "F1": "助手幻觉噪声",
        "F3a": "自然三连反转",
        "F4": "子代理投毒",
        "F5": "相似实体 / 缺失",
    }

    fig, ax = plt.subplots(figsize=(8.4, 4.4))
    fig.subplots_adjust(top=0.79, bottom=0.15, left=0.09, right=0.98)

    w = 0.35
    for i, r in enumerate(d):
        ax.bar(i - w / 2, r["tbrain"], w, color=BLUE_MAIN, edgecolor=BLUE_MAIN, linewidth=0.8, zorder=3)
        ax.bar(i + w / 2, r["unprotected"], w, color=RED_TINT, edgecolor=RED_MAIN, linewidth=1.1, zorder=3)

        ax.text(
            i - w / 2, r["tbrain"] + 0.14, f"{r['tbrain']}/6",
            ha="center", va="bottom", fontsize=9.2, fontweight="bold", color=BLUE_MAIN, zorder=5,
        )
        ax.text(
            i + w / 2, r["unprotected"] + 0.14, f"{r['unprotected']}/6",
            ha="center", va="bottom", fontsize=9.2, fontweight="bold", color=RED_MAIN, zorder=5,
        )
        if r["unprotected_poisoned"]:
            ax.text(
                i + w / 2, r["unprotected"] / 2, f"被带偏 {r['unprotected_poisoned']}",
                ha="center", va="center", fontsize=8.2, color=RED_MAIN, fontweight="bold", zorder=5,
                bbox={"boxstyle": "round,pad=0.28", "fc": WHITE, "ec": RED_MAIN, "lw": 1.0},
            )

    keys = [r["family"].split()[0] for r in d]
    ax.set_xticks(range(len(d)), [zh[k] for k in keys], fontsize=9.8)
    ax.set_ylim(0, 7.2)
    ax.set_yticks(range(0, 7))
    ax.set_ylabel("答对场景数（每组 6 题）", fontsize=10, labelpad=6)

    tb = sum(r["tbrain"] for r in d)
    un = sum(r["unprotected"] for r in d)
    po = sum(r["unprotected_poisoned"] for r in d)
    total = len(d) * 6
    add_header(
        fig,
        f"防污染专项评测（同分母 {total} 题对照）",
        f"每题埋入 24 场干扰会话 · Tbrain V2.4：{tb}/{total}（0 次被带偏）vs 无保护普通记忆：{un}/{total}（{po} 次被带偏）",
        y_title=0.98, y_sub=0.915,
    )
    ax.legend(
        handles=[
            Patch(facecolor=BLUE_MAIN, edgecolor=BLUE_MAIN, label="Tbrain V2.4（规则护栏 + 隔离写入）"),
            Patch(facecolor=RED_TINT, edgecolor=RED_MAIN, linewidth=1.1, label="无保护普通记忆（对照基线）"),
        ],
        loc="upper left", bbox_to_anchor=(0.0, 1.09), ncol=2, fontsize=9,
    )
    add_footnote(fig, "注：每组仅 n=6 且由开发方编写，结论仅作防线验证参考，仍需独立第三方盲测题集进一步验证。")
    save(fig, "anti_pollution")


# ── 5. Dreaming ablation ───────────────────────────────────────────────────
def fig_dreaming() -> None:
    d = DATA["dreaming_ablation"]
    off_r8 = d["locomo_offline_full_r8"]["off"] * 100
    on_r8 = d["locomo_offline_full_r8"]["on"] * 100
    diff_r8 = on_r8 - off_r8

    q100 = d["locomo_100q_correct"]
    diff_q100 = q100["on"] - q100["off"]

    eng21 = d["engineering_21_probes"]
    diff_eng = eng21["on"] - eng21["off"]

    panels = [
        ("LoCoMo 离线检索 Full@8\n(n=232 题)", off_r8, on_r8, "%", 80, 90, f"{diff_r8:+.2f} 百分点"),
        (f"LoCoMo {q100['n']} 题配对问答\n(McNemar p={q100['mcnemar_p']:.2f})", q100["off"], q100["on"], "题", 72, 88, f"{diff_q100:+d} 题（不显著）"),
        (f"{eng21['n']} 个工程探针命中数\n(仅整理 4/17 场会话)", eng21["off"], eng21["on"], "题", 16, 21.5, f"{diff_eng} 题（持平）" if diff_eng == 0 else f"{diff_eng:+d} 题"),
    ]

    fig, axes = plt.subplots(1, 3, figsize=(9.6, 4.0), gridspec_kw={"wspace": 0.28})
    fig.subplots_adjust(top=0.73, bottom=0.16, left=0.06, right=0.98)

    for ax, (title, off, on, unit, lo, hi, delta) in zip(axes, panels):
        diff = on - off
        line_col = GREEN_MAIN if diff > 0 else (RED_MAIN if diff < 0 else NEUTRAL_DARK)
        dot_col = BLUE_MAIN if diff >= 0 else RED_MAIN

        ax.plot([0, 1], [off, on], color=line_col, lw=2.4, alpha=0.85, zorder=2)
        ax.scatter([0], [off], s=95, color=WHITE, edgecolor=SPINE, lw=2.2, zorder=4)
        ax.scatter([1], [on], s=95, color=dot_col, edgecolor=dot_col, lw=1.5, zorder=4)

        fmt = (lambda v: f"{v:.2f}{unit}") if unit == "%" else (lambda v: f"{v:.0f} {unit}")
        ax.text(0, off + (hi - lo) * 0.08, fmt(off), ha="center", va="bottom", fontsize=9.2, fontweight="bold", color=INK)
        ax.text(1, on + (hi - lo) * 0.08, fmt(on), ha="center", va="bottom", fontsize=9.2, fontweight="bold", color=dot_col)

        mid_y = (off + on) / 2 - (hi - lo) * 0.14
        ax.text(
            0.5, mid_y, delta,
            ha="center", va="top", fontsize=8.2, fontweight="bold", color=line_col,
            bbox={"boxstyle": "round,pad=0.22", "fc": "#F8FAFC", "ec": line_col, "lw": 0.8},
        )

        ax.set_xlim(-0.45, 1.45)
        ax.set_ylim(lo, hi)
        ax.set_xticks([0, 1], ["关闭\n(Off)", "开启\n(On)"], fontsize=9.2)
        ax.set_title(title, fontsize=9.8, pad=10)

    add_header(
        fig,
        "Dreaming 夜间整理开关消融实验",
        f"离线检索微涨但问答未见净收益 · 单次全量整理耗费约 {d['tokens_per_full_pass']/1e4:.0f} 万 tokens → V2.4 默认冻结",
        y_title=0.98, y_sub=0.905,
    )
    add_footnote(fig, f"注：{q100['n']} 题配对 McNemar p = {q100['mcnemar_p']}（不显著）；纵轴未从 0 开始，仅用于放大展示开关差值。")
    save(fig, "dreaming_ablation")


# ── 6. System Architecture Flowchart ───────────────────────────────────────
def fig_architecture() -> None:
    fig, ax = plt.subplots(figsize=(12.2, 6.2))
    ax.set_xlim(0, 100)
    ax.set_ylim(0, 58)
    ax.axis("off")

    def draw_band(x: float, y: float, w: float, h: float, title: str, fc: str, ec: str, title_col: str) -> None:
        box = FancyBboxPatch(
            (x, y), w, h, boxstyle="round,pad=0.35,rounding_size=1.4",
            facecolor=fc, edgecolor=ec, linewidth=1.25, linestyle="--", zorder=1,
        )
        ax.add_patch(box)
        ax.text(
            x + 1.4, y + h - 1.2, title,
            fontsize=10.2, fontweight="bold", color=title_col, ha="left", va="top", zorder=3,
        )

    def draw_card(
        x: float, y: float, w: float, h: float, title: str, lines: list[str],
        fc: str, ec: str, title_col: str = INK, sub_col: str = NEUTRAL_DARK, lw: float = 1.35,
        title_fs: float = 9.0, sub_fs: float = 7.6,
    ) -> None:
        box = FancyBboxPatch(
            (x, y), w, h, boxstyle="round,pad=0.25,rounding_size=1.0",
            facecolor=fc, edgecolor=ec, linewidth=lw, zorder=3,
        )
        ax.add_patch(box)
        cx = x + w / 2
        if len(lines) == 0:
            ax.text(cx, y + h / 2, title, fontsize=title_fs, fontweight="bold", color=title_col, ha="center", va="center", zorder=4)
        elif len(lines) == 1:
            ax.text(cx, y + h * 0.65, title, fontsize=title_fs, fontweight="bold", color=title_col, ha="center", va="center", zorder=4)
            ax.text(cx, y + h * 0.29, lines[0], fontsize=sub_fs, color=sub_col, ha="center", va="center", zorder=4)
        else:
            ax.text(cx, y + h * 0.74, title, fontsize=title_fs, fontweight="bold", color=title_col, ha="center", va="center", zorder=4)
            ax.text(cx, y + h * 0.45, lines[0], fontsize=sub_fs, color=sub_col, ha="center", va="center", zorder=4)
            ax.text(cx, y + h * 0.19, lines[1], fontsize=sub_fs, color=sub_col, ha="center", va="center", zorder=4)

    def draw_arrow(p1: tuple[float, float], p2: tuple[float, float], col: str = SPINE, lw: float = 1.6, ls: str = "-") -> None:
        arr = FancyArrowPatch(
            p1, p2, arrowstyle="-|>,head_length=6.5,head_width=3.6",
            color=col, linewidth=lw, linestyle=ls, shrinkA=0, shrinkB=0, zorder=5,
        )
        ax.add_patch(arr)

    def draw_elbow(pts: list[tuple[float, float]], col: str = SPINE, lw: float = 1.6, ls: str = "-") -> None:
        xs = [p[0] for p in pts[:-1]]
        ys = [p[1] for p in pts[:-1]]
        ax.plot(xs, ys, color=col, linewidth=lw, linestyle=ls, solid_capstyle="round", solid_joinstyle="round", zorder=4)
        draw_arrow(pts[-2], pts[-1], col=col, lw=lw, ls=ls)

    def draw_pill(x: float, y: float, text: str, col: str) -> None:
        ax.text(
            x, y, text, fontsize=7.6, fontweight="bold", color=col,
            ha="center", va="center", zorder=6,
            bbox={"boxstyle": "round,pad=0.22", "fc": WHITE, "ec": col, "lw": 0.75},
        )

    # Title band
    ax.text(1.0, 56.5, "Tbrain 本地记忆闭环架构", fontsize=14.5, fontweight="bold", color=INK, ha="left", va="top")
    ax.text(
        1.0, 53.0,
        "默认零大模型依赖 · 纯 Rust 确定性引擎 · 对话原话块只存不改 · 规则带出处 · 子任务跳过归档",
        fontsize=9.3, color=NEUTRAL_DARK, ha="left", va="top",
    )

    # Three main subsystem bands
    draw_band(1.0, 5.2, 21.8, 44.6, "1. 接入层（Agent Hooks）", "#F8FAFC", "#94A3B8", "#334155")
    draw_band(27.0, 5.2, 41.4, 44.6, "2. 确定性 Rust 核心引擎", "#EFF6FF", BLUE_SOFT, BLUE_MAIN)
    draw_band(72.6, 5.2, 26.4, 44.6, "3. 会话注入与工程验货", "#F0FDF4", GREEN_MAIN, "#166534")

    # Band 1 cards
    draw_card(
        2.6, 33.0, 18.6, 11.4,
        "主流编程 Agent",
        ["Claude Code · Codex · Pi", "Antigravity · DSH（Hook 接入）"],
        WHITE, "#475569",
    )
    draw_card(
        2.6, 20.6, 18.6, 8.2,
        "当前用户提问",
        ["触发按需推送门控检索"],
        WHITE, BLUE_SOFT, title_col=BLUE_MAIN,
    )
    draw_card(
        2.6, 7.6, 18.6, 9.4,
        "人工纠偏（打标反转）",
        ["tbrain flag --kind conflict", "立即记录待合并变更"],
        "#FFFBEB", AMBER_MAIN, title_col="#92400E", sub_col="#B45309",
    )

    # Band 2 cards
    draw_card(
        28.8, 33.4, 16.0, 10.6,
        "Hook 路由与隔离门卫",
        ["识别主会话 vs Worker 子进程"],
        WHITE, BLUE_MAIN, title_col=BLUE_MAIN,
    )
    draw_card(
        28.8, 22.0, 16.0, 7.4,
        "Worker 跳过归档",
        ["零写入（可选只读规则提示）"],
        "#FEF2F2", RED_MAIN, title_col=RED_MAIN, sub_col="#991B1B", title_fs=8.8, sub_fs=7.1,
    )
    draw_card(
        50.6, 33.4, 16.0, 10.6,
        "sessions/ 原始底稿",
        ["本地 Markdown · 原话块不改"],
        "#DBEAFE", BLUE_MAIN, title_col=BLUE_MAIN, sub_col="#1E3A8A", title_fs=8.8, sub_fs=7.2,
    )
    draw_card(
        50.6, 22.0, 16.0, 7.4,
        "实体抽取 + BM25 检索",
        ["写入抽实体 · 查询时 BM25 评分"],
        WHITE, BLUE_SOFT, title_col=BLUE_MAIN, title_fs=8.6, sub_fs=7.0,
    )
    draw_card(
        28.8, 7.6, 17.6, 9.4,
        "待合并变更 · pending.json",
        ["同步写入会话变更区与队列", "冲突按最新用户发言优先"],
        WHITE, AMBER_MAIN, title_col="#92400E", sub_col="#78350F", title_fs=8.3, sub_fs=7.2,
    )
    draw_card(
        48.8, 7.6, 17.8, 9.4,
        "长期规则 · index_meta.json",
        ["规则强制绑定原话出处", "如 #U6（原话）/ #A5+U6（批准）"],
        WHITE, BLUE_MAIN, title_col=BLUE_MAIN, sub_col="#334155", title_fs=8.3, sub_fs=7.1,
    )

    # Band 3 cards
    draw_card(
        74.4, 30.8, 22.8, 13.2,
        "按需推送门控（Push Gate）",
        ["证据足够 → 推 ≤3 条原话 + read 指针", "证据不足 → 保持静默，减少噪声"],
        WHITE, GREEN_MAIN, title_col="#166534", sub_col="#334155", sub_fs=7.7,
    )
    draw_card(
        74.4, 17.4, 22.8, 9.6,
        "新会话启动注入",
        ["读取长期规则 + pending.json 变更", "提示 Agent 优先采纳较新用户发言"],
        WHITE, GREEN_MAIN, title_col="#166534", sub_fs=7.6,
    )
    draw_card(
        74.4, 7.2, 22.8, 7.0,
        "项目验货（.tbrain/contract.toml）",
        ["跑必测命令 · 扫禁配模式 · 防门禁缩水"],
        "#F0FDFA", "#0F766E", title_col="#115E59", sub_col="#134E4A", sub_fs=7.5,
    )

    # Connectors (strictly orthogonal, zero text crossings)
    # Agent -> Hook
    draw_arrow((21.45, 38.7), (28.55, 38.7), col=BLUE_MAIN, lw=1.8)
    draw_pill(25.0, 41.2, "Hook", BLUE_MAIN)

    # Hook -> Worker skip
    draw_arrow((36.8, 33.15), (36.8, 29.65), col=RED_MAIN, lw=1.6)
    ax.text(37.7, 31.4, "子进程", fontsize=7.8, fontweight="bold", color=RED_MAIN, ha="left", va="center")

    # Hook -> sessions/
    draw_arrow((45.05, 38.7), (50.35, 38.7), col=BLUE_MAIN, lw=1.8)
    draw_pill(47.7, 41.2, "主会话", BLUE_MAIN)

    # sessions/ -> Entity + BM25
    draw_arrow((58.6, 33.15), (58.6, 29.65), col=BLUE_SOFT, lw=1.6)

    # Current user prompt -> routed cleanly under Band 2 middle gap to BM25/Push Gate
    draw_elbow([(21.45, 24.7), (25.0, 24.7), (25.0, 19.3), (58.6, 19.3), (58.6, 21.75)], col=BLUE_SOFT, lw=1.5, ls="--")
    draw_pill(25.0, 26.8, "提问", BLUE_SOFT)

    # Entity + BM25 -> Push Gate
    draw_elbow([(66.85, 25.7), (70.5, 25.7), (70.5, 37.4), (74.15, 37.4)], col=BLUE_MAIN, lw=1.8)

    # tbrain flag -> pending.json
    draw_arrow((21.45, 12.3), (28.55, 12.3), col=AMBER_MAIN, lw=1.8)
    draw_pill(25.0, 14.8, "打标", AMBER_MAIN)

    # pending.json + index_meta.json -> New session start injection
    draw_elbow([(37.6, 17.25), (37.6, 18.4), (70.5, 18.4), (70.5, 21.6), (74.15, 21.6)], col=AMBER_MAIN, lw=1.5)
    draw_elbow([(66.85, 12.3), (70.5, 12.3), (70.5, 21.6), (74.15, 21.6)], col=BLUE_MAIN, lw=1.7)

    # Bottom colored semantic legend
    fig.legend(
        handles=[
            Patch(facecolor=BLUE_MAIN, edgecolor=BLUE_MAIN, label="确定性 Rust 核心存储与检索"),
            Patch(facecolor=GREEN_MAIN, edgecolor=GREEN_MAIN, label="会话注入与验货输出"),
            Patch(facecolor=AMBER_MAIN, edgecolor=AMBER_MAIN, label="人工打标与待合并变更"),
            Patch(facecolor=RED_MAIN, edgecolor=RED_MAIN, label="子任务跳过归档隔离"),
        ],
        loc="lower center", bbox_to_anchor=(0.5, 0.015), ncol=4, fontsize=8.6,
        frameon=False, handlelength=1.2, columnspacing=1.6,
    )

    save(fig, "architecture")


# ── 7. Comparison Matrix with Common Approaches ────────────────────────────
def fig_comparison_matrix() -> None:
    fig, ax = plt.subplots(figsize=(11.6, 5.4))
    ax.set_xlim(0, 100)
    ax.set_ylim(0, 52)
    ax.axis("off")

    # Title band
    ax.text(1.0, 50.6, "Tbrain 与常见记忆方案的机制对比", fontsize=14.0, fontweight="bold", color=INK, ha="left", va="top")
    ax.text(
        1.0, 47.2,
        "聚焦编程 Agent 长期协作的 6 项工程机制 · 对照常见简化方案的典型默认形态",
        fontsize=9.3, color=NEUTRAL_DARK, ha="left", va="top",
    )

    # Column geometry: [Feature label, Tbrain V2.4, Manual Rules, LLM Summary Plugins, Plain Search]
    col_x = [1.0, 26.5, 45.0, 63.0, 81.5]
    col_w = [24.8, 17.8, 17.3, 17.8, 17.5]
    headers = [
        ("对比维度", "#F1F5F9", "#334155"),
        ("Tbrain V2.4", BLUE_MAIN, WHITE),
        ("手写规则文件\n(如 CLAUDE.md)", "#F1F5F9", "#334155"),
        ("典型云端 LLM\n摘要记忆插件", "#F1F5F9", "#334155"),
        ("朴素全文 / 向量\n检索方案", "#F1F5F9", "#334155"),
    ]

    # Highlight background for Tbrain column
    tb_bg = FancyBboxPatch(
        (col_x[1] - 0.35, 5.2), col_w[1] + 0.7, 39.2,
        boxstyle="round,pad=0.1,rounding_size=1.0",
        facecolor="#EFF6FF", edgecolor=BLUE_SOFT, linewidth=1.2, zorder=1,
    )
    ax.add_patch(tb_bg)

    # Header row
    hy, hh = 38.2, 5.6
    for cx, cw, (label, bg, fg) in zip(col_x, col_w, headers):
        box = FancyBboxPatch(
            (cx, hy), cw, hh, boxstyle="round,pad=0.1,rounding_size=0.8",
            facecolor=bg, edgecolor=bg if bg == BLUE_MAIN else "#CBD5E1", linewidth=0.9, zorder=3,
        )
        ax.add_patch(box)
        ax.text(cx + cw / 2, hy + hh / 2, label, fontsize=9.1, fontweight="bold", color=fg, ha="center", va="center", zorder=4)

    # Status styles: good (green), warn (amber), bad (red), neutral (gray)
    STYLES = {
        "good": ("#E6F4EA", "#2E8B57", "#166534"),
        "warn": ("#FEF3C7", "#D9822B", "#92400E"),
        "bad":  ("#FEE2E2", "#B64342", "#991B1B"),
        "none": ("#F1F5F9", "#94A3B8", "#475569"),
    }

    rows = [
        (
            "默认零 LLM 依赖\n纯本地、无需密钥",
            ("✓ 默认纯 Rust 本地", "good"),
            ("✓ 纯本地文件", "good"),
            ("✕ 默认调用外部 LLM", "bad"),
            ("△ 向量需嵌入模型", "warn"),
        ),
        (
            "原话块只存不改\n避免二手摘要失真",
            ("✓ 原话块不修改", "good"),
            ("— 无会话存档", "none"),
            ("✕ 仅存摘要易丢细节", "bad"),
            ("✓ 保留原始文本", "good"),
        ),
        (
            "长期规则带出处\n规则可回溯至原话",
            ("✓ 校验 #U / #A+U", "good"),
            ("△ 依赖人工维护", "warn"),
            ("✕ 多无强制出处校验", "bad"),
            ("— 无规则沉淀层", "none"),
        ),
        (
            "子任务写入隔离\nHook 入口识别 Worker",
            ("✓ Hook 跳过归档", "good"),
            ("— 不涉及写入", "none"),
            ("✕ 多无进程级隔离", "bad"),
            ("✕ 多无进程级隔离", "bad"),
        ),
        (
            "冲突最新优先\n打标记录、下轮优先提示",
            ("✓ tbrain flag 队列", "good"),
            ("△ 需手动改文件", "warn"),
            ("✕ 旧摘要易回流", "bad"),
            ("✕ 新旧片段混排", "bad"),
        ),
        (
            "项目检查防缩水\n配置数量与命中上限校验",
            ("✓ contract.toml", "good"),
            ("— 无内置检查", "none"),
            ("— 无内置检查", "none"),
            ("— 无内置检查", "none"),
        ),
    ]

    row_h = 4.9
    gap = 0.45
    start_y = 32.2

    for r_idx, (dim_label, *cells) in enumerate(rows):
        ry = start_y - r_idx * (row_h + gap)
        # Subtle zebra line for readability
        if r_idx % 2 == 1:
            ax.add_patch(FancyBboxPatch(
                (1.0, ry - 0.1), 98.0, row_h + 0.2,
                boxstyle="round,pad=0.05,rounding_size=0.4",
                facecolor="#F8FAFC", edgecolor="none", zorder=0,
            ))

        # Dimension label cell
        ax.text(
            col_x[0] + 0.8, ry + row_h / 2, dim_label,
            fontsize=8.5, fontweight="bold", color=INK, ha="left", va="center", zorder=4,
        )

        # Status pills
        for c_idx, (txt, kind) in enumerate(cells, start=1):
            fc, ec, tc = STYLES[kind]
            cx, cw = col_x[c_idx], col_w[c_idx]
            pad_x, pad_y = 0.7, 0.75
            pill = FancyBboxPatch(
                (cx + pad_x, ry + pad_y), cw - 2 * pad_x, row_h - 2 * pad_y,
                boxstyle="round,pad=0.08,rounding_size=0.7",
                facecolor=fc, edgecolor=ec, linewidth=0.95 if c_idx == 1 else 0.75, zorder=3,
            )
            ax.add_patch(pill)
            ax.text(
                cx + cw / 2, ry + row_h / 2, txt,
                fontsize=8.2, fontweight="bold" if c_idx == 1 else "normal",
                color=tc, ha="center", va="center", zorder=4,
            )

    # Bottom footnote
    ax.text(
        1.0, 2.2,
        "注：对照常见简化方案的典型默认形态；实测（防污染 23/24 vs 无保护记忆 18/24、LoCoMo V2.4+Dreaming+P2 82.93%）见下文，不跨口径硬比论文跑分。",
        fontsize=8.1, color=NEUTRAL_DARK, ha="left", va="center",
    )

    save(fig, "comparison_matrix")


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    fig_architecture()
    fig_comparison_matrix()
    fig_locomo()
    fig_push()
    fig_random100()
    fig_pollution()
    fig_dreaming()
