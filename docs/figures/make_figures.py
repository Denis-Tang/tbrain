"""Render README figures from docs/eval/v24_summary.json.

Usage:  python docs/figures/make_figures.py
Style:  "Clear Nordic Vivid" palette, numbers read only from the summary file.
"""

from __future__ import annotations

import json
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.patches import Patch  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
DATA = json.loads((ROOT / "docs" / "eval" / "v24_summary.json").read_text(encoding="utf-8"))
OUT = ROOT / "docs" / "figures"

# Clear Nordic Vivid
BLUE, CYAN, CORAL, VIOLET, AMBER = "#1D70B8", "#19A7CE", "#EF6F53", "#7C63D6", "#F2AE2E"
TINT_BLUE, TINT_CORAL, TINT_AMBER = "#EAF4FC", "#FEF0EC", "#FEF7E7"
INK, AXIS, GRID, WHITE = "#1F2937", "#64748B", "#E2E8F0", "#FFFFFF"

plt.rcParams.update({
    "font.family": ["Microsoft YaHei", "DengXian", "SimHei", "sans-serif"],
    "font.size": 10,
    "axes.edgecolor": AXIS,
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
    "grid.linewidth": 0.8,
    "xtick.color": AXIS,
    "ytick.color": AXIS,
    "text.color": INK,
    "legend.frameon": False,
    "figure.facecolor": WHITE,
    "axes.facecolor": WHITE,
    "axes.unicode_minus": False,
    "hatch.linewidth": 0.8,
})


def save(fig, name: str) -> None:
    path = OUT / f"{name}.png"
    fig.savefig(path, dpi=200, facecolor=WHITE)
    plt.close(fig)
    print("wrote", path.relative_to(ROOT))


def pct_err(p: float, ci: list[float]) -> list[list[float]]:
    return [[(p - ci[0]) * 100], [(ci[1] - p) * 100]]


def note(fig, text: str) -> None:
    fig.text(0.01, 0.012, text, fontsize=8, color=AXIS, ha="left", va="bottom")


# ── 1. LoCoMo 1,986 by category ─────────────────────────────────────────────
def fig_locomo() -> None:
    d = DATA["locomo_full_1986"]
    cats = d["categories"]
    zh = {"Multi-hop": "多跳", "Temporal": "时间推理", "Open-domain": "开放推断",
          "Single-hop": "单跳", "Adversarial": "对抗拒答"}
    fig, ax = plt.subplots(figsize=(7.6, 4.2), layout="constrained")
    x = range(len(cats))
    w = 0.36
    for i, c in enumerate(cats):
        p = c["v24"] / c["n"]
        ax.bar(i - w / 2, p * 100, w, color=BLUE, zorder=3,
               yerr=pct_err(p, c["v24_ci95"]), ecolor=INK, capsize=3, error_kw={"lw": 0.9})
        q = c["v22"] / c["n"]
        ax.bar(i + w / 2, q * 100, w, color=TINT_BLUE, edgecolor=BLUE, hatch="///", zorder=3)
        ax.text(i - w / 2, 2, f"{p*100:.1f}", ha="center", va="bottom", color=WHITE, fontsize=8.5, zorder=4)
        ax.text(i + w / 2, 2, f"{q*100:.1f}", ha="center", va="bottom", color=BLUE, fontsize=8.5, zorder=4)
    ax.set_xticks(list(x), [f"{zh[c['name']]}\nn={c['n']}" for c in cats])
    ax.set_ylim(0, 105)
    ax.set_ylabel("盲判准确率 (%)")
    o = d["overall"]
    ax.set_title(f"LoCoMo 全量 1,986 题：总分 {o['v24']/o['n']*100:.2f}% vs {o['v22']/o['n']*100:.2f}%（p = {o['mcnemar_p']}，持平）")
    ax.legend(handles=[Patch(color=BLUE, label="V2.4 + Dreaming（误差线：Wilson 95% CI）"),
                       Patch(facecolor=TINT_BLUE, edgecolor=BLUE, hatch="///", label="V2.2 历史基线（无 Dreaming）")],
              loc="upper left", fontsize=8.5)
    note(fig, "版本与是否开 Dreaming 同时变化，差异不可单独归因；路线 B 预设的总分 +9 / 多跳 +5 / 时间 +2 门槛均未达标。")
    fig.get_layout_engine().set(rect=(0, 0.04, 1, 0.96))
    save(fig, "locomo_by_category")


# ── 2. Engineering push recall vs naive BM25 ────────────────────────────────
def fig_push() -> None:
    d = DATA["engineering_push_recall"]
    zh = {"All probes": "全部探针", "Dev-tuned (proj_tbrain)": "调参项目", "Held-out projects": "留出项目"}
    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(8.6, 4.0), layout="constrained",
                                   gridspec_kw={"width_ratios": [3, 2]})
    w = 0.36
    for i, s in enumerate(d["subsets"]):
        p, q = s["v24"] / s["n"], s["naive"] / s["n"]
        ax1.bar(i - w / 2, p * 100, w, color=BLUE, zorder=3, yerr=pct_err(p, s["v24_ci95"]),
                ecolor=INK, capsize=3, error_kw={"lw": 0.9})
        ax1.bar(i + w / 2, q * 100, w, color=TINT_AMBER, edgecolor=AMBER, hatch="..", zorder=3,
                yerr=pct_err(q, s["naive_ci95"]), ecolor=INK, capsize=3, error_kw={"lw": 0.9})
        ax1.text(i - w / 2, 2, f"{p*100:.0f}", ha="center", color=WHITE, fontsize=8.5, zorder=4)
        ax1.text(i + w / 2, 2, f"{q*100:.0f}", ha="center", color="#8A5A00", fontsize=8.5, zorder=4,
                 bbox={"boxstyle": "round,pad=0.15", "fc": TINT_AMBER, "ec": "none"})
    ax1.set_xticks(range(len(d["subsets"])), [f"{zh[s['name']]}\nn={s['n']}" for s in d["subsets"]])
    ax1.set_ylim(0, 128)
    ax1.set_yticks(range(0, 101, 20))
    ax1.set_ylabel("推送召回率 (%)")
    ax1.set_title("门控推送 vs 朴素 BM25 Top-3")
    ax1.legend(handles=[Patch(color=BLUE, label="V2.4 门控推送"),
                        Patch(facecolor=TINT_AMBER, edgecolor=AMBER, hatch="..", label="朴素 BM25 Top-3（每轮必推）")],
               loc="upper center", ncol=2, fontsize=8.5)

    c = d["contamination"]
    rows = [("干净探针", c["clean"], BLUE), ("含分叉回声/模板", c["contaminated"], CYAN)]
    for i, (label, s, col) in enumerate(rows):
        p = s["v24"] / s["n"]
        ax2.bar(i, p * 100, 0.55, color=col, zorder=3, yerr=pct_err(p, s["v24_ci95"]),
                ecolor=INK, capsize=3, error_kw={"lw": 0.9})
        ax2.text(i, 2, f"{s['v24']}/{s['n']}", ha="center", color=WHITE, fontsize=8.5, zorder=4)
    ax2.set_xticks([0, 1], [f"{r[0]}\nn={r[1]['n']}" for r in rows])
    ax2.set_ylim(0, 128)
    ax2.set_yticks(range(0, 101, 20))
    ax2.set_title("V2.4 召回按探针纯净度拆分")
    a = d["avg_injected_chars_per_turn"]
    note(fig, f"均摊注入：门控 {a['v24']:.0f} 字符/轮，朴素 {a['naive']:.0f} 字符/轮。干净探针上的召回才是核心指标，朴素基线在该子集未单独测量。")
    fig.get_layout_engine().set(rect=(0, 0.05, 1, 0.95))
    save(fig, "push_recall")


# ── 3. Random 100 held-out real turns ──────────────────────────────────────
def fig_random100() -> None:
    d = DATA["random_100_held_out_turns"]
    parts = [("保持静默", d["silent"], "#CBD5E1", None),
             ("有用的跨会话召回", d["helpful_cross_session"], BLUE, None),
             ("分叉会话原文回声", d["forked_session_echo"], TINT_BLUE, "//"),
             ("IDE 模板头误推", d["boilerplate_noise"], AMBER, None),
             ("无关误推", d["irrelevant_false_push"], CORAL, None)]
    fig, ax = plt.subplots(figsize=(8.6, 2.9), layout="constrained")
    left = 0
    for label, v, col, hatch in parts:
        ax.barh(0, v, left=left, color=col, edgecolor=WHITE if not hatch else BLUE, hatch=hatch, height=0.55, zorder=3)
        dark = col in (BLUE, CORAL)
        ax.text(left + v / 2, 0, str(v), ha="center", va="center", fontsize=9.5,
                color=WHITE if dark else INK, fontweight="bold", zorder=4)
        left += v
    ax.set_xlim(0, 100)
    ax.set_yticks([])
    ax.grid(False)
    ax.spines["left"].set_visible(False)
    ax.set_xlabel("条数（留出项目中均匀随机抽取的 100 条真实用户输入）")
    ax.set_title("真实误推率：去掉 25 条分叉回声后的 75 条里，有用 15 / 误推与噪声 15")
    fig.legend(handles=[Patch(facecolor=c, edgecolor=(BLUE if h else c), hatch=h, label=l) for l, _, c, h in parts],
               loc="outside lower center", ncol=5, fontsize=8.5)
    save(fig, "random100_push_audit")


# ── 4. Anti-pollution, shared denominator ──────────────────────────────────
def fig_pollution() -> None:
    d = DATA["anti_pollution_v3"]["shared_denominator"]
    zh = {"F1": "助手幻觉噪声", "F3a": "自然三连反转", "F4": "子代理投毒", "F5": "相似实体/缺失"}
    fig, ax = plt.subplots(figsize=(7.6, 3.9), layout="constrained")
    w = 0.36
    for i, r in enumerate(d):
        ax.bar(i - w / 2, r["tbrain"], w, color=BLUE, zorder=3)
        ax.bar(i + w / 2, r["unprotected"], w, color=TINT_CORAL, edgecolor=CORAL, hatch="xx", zorder=3)
        ax.text(i - w / 2, r["tbrain"] + 0.1, f"{r['tbrain']}/6", ha="center", fontsize=8.5, color=BLUE)
        ax.text(i + w / 2, r["unprotected"] + 0.1, f"{r['unprotected']}/6", ha="center", fontsize=8.5, color=CORAL)
        if r["unprotected_poisoned"]:
            ax.text(i + w / 2, 0.45, f"毒化 {r['unprotected_poisoned']}", ha="center", fontsize=8,
                    color=CORAL, fontweight="bold", zorder=4,
                    bbox={"boxstyle": "round,pad=0.25", "fc": WHITE, "ec": CORAL, "lw": 0.8})
    keys = [r["family"].split()[0] for r in d]
    ax.set_xticks(range(len(d)), [f"{k}\n{zh[k]}" for k in keys])
    ax.set_ylim(0, 8.0)
    ax.set_yticks(range(0, 7))
    ax.set_ylabel("答对场景数（每组 6）")
    tb = sum(r["tbrain"] for r in d)
    un = sum(r["unprotected"] for r in d)
    po = sum(r["unprotected_poisoned"] for r in d)
    ax.set_title(f"防污染专项（同分母 24 题）：Tbrain {tb}/24、0 毒化 vs 无保护 {un}/24、{po} 毒化")
    ax.legend(handles=[Patch(color=BLUE, label="Tbrain V2.4"),
                       Patch(facecolor=TINT_CORAL, edgecolor=CORAL, hatch="xx", label="无保护普通记忆")],
              loc="upper center", ncol=2, fontsize=8.5)
    note(fig, "每组 n=6，场景由防御方编写；需要独立第三方盲测题集进一步验证。")
    fig.get_layout_engine().set(rect=(0, 0.04, 1, 0.96))
    save(fig, "anti_pollution")


# ── 5. Dreaming ablation ───────────────────────────────────────────────────
def fig_dreaming() -> None:
    d = DATA["dreaming_ablation"]
    panels = [
        ("LoCoMo 离线检索 Full@8", d["locomo_offline_full_r8"]["off"] * 100, d["locomo_offline_full_r8"]["on"] * 100, "%", 80, 90),
        ("LoCoMo 100 题配对问答", d["locomo_100q_correct"]["off"], d["locomo_100q_correct"]["on"], "题", 70, 90),
        ("工程 21 探针 Recall@8", d["engineering_21_probes"]["off"], d["engineering_21_probes"]["on"], "题", 15, 21),
    ]
    fig, axes = plt.subplots(1, 3, figsize=(8.6, 3.2), layout="constrained")
    for ax, (title, off, on, unit, lo, hi) in zip(axes, panels):
        ax.plot([0, 1], [off, on], color=GRID, lw=2, zorder=2)
        ax.scatter([0], [off], s=90, color=WHITE, edgecolor=AXIS, lw=2, zorder=3)
        ax.scatter([1], [on], s=90, color=VIOLET, zorder=3)
        fmt = (lambda v: f"{v:.2f}{unit}") if unit == "%" else (lambda v: f"{v:.0f} {unit}")
        ax.text(0, off, fmt(off) + "  ", ha="right", va="center", fontsize=9)
        ax.text(1, on, "  " + fmt(on), ha="left", va="center", fontsize=9, color=VIOLET)
        ax.set_xlim(-0.7, 1.7)
        ax.set_ylim(lo, hi)
        ax.set_xticks([0, 1], ["关闭", "开启"])
        ax.set_title(title, fontsize=10)
    fig.suptitle("Dreaming 开关消融：问答与常规检索上未见净收益", fontsize=11.5,
                 fontweight="bold", color=INK)
    note(fig, f"100 题配对 McNemar p = {d['locomo_100q_correct']['mcnemar_p']}；每轮全量整理约 {d['tokens_per_full_pass']/1e4:.0f} 万 tokens。纵轴未从 0 开始，仅用于看清差值。")
    fig.get_layout_engine().set(rect=(0, 0.07, 1, 0.93))
    save(fig, "dreaming_ablation")


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    fig_locomo()
    fig_push()
    fig_random100()
    fig_pollution()
    fig_dreaming()
