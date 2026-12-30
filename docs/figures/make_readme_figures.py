"""Render publication-grade bilingual (EN / ZH) README figures for Tbrain 2.8.1.

Usage:
    python docs/figures/make_readme_figures.py

Quantitative benchmarks are read directly from:
    docs/eval/2026-12-25-beam-and-preferences.json
Retrieval upgrade figures reflect docs/SEARCH.md (2026-12-23 offline eval).
All 4 figures are rendered in both English (*_en.png) and Chinese (*_zh.png) at 300 DPI.
"""

from __future__ import annotations

import json
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.patches import FancyArrowPatch, FancyBboxPatch, Patch  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
EVAL = json.loads(
    (ROOT / "docs" / "eval" / "2026-12-25-beam-and-preferences.json").read_text(
        encoding="utf-8"
    )
)
OUT = ROOT / "docs" / "figures"

# ── Cohesive Publication Palette ────────────────────────────────────────────
COBALT = "#1D4ED8"
COBALT_DEEP = "#1E3A8A"
COBALT_SOFT = "#60A5FA"
COBALT_TINT = "#EFF6FF"
COBALT_LINE = "#BFDBFE"

EMERALD = "#047857"
EMERALD_TINT = "#ECFDF5"
EMERALD_LINE = "#A7F3D0"

AMBER = "#B45309"
AMBER_TINT = "#FFFBEB"
AMBER_LINE = "#FCD34D"

ROSE = "#BE123C"
ROSE_TINT = "#FFF1F2"
ROSE_LINE = "#FECDD3"

INK = "#0F172A"
TEXT = "#1E293B"
MUTED = "#475569"
SUBTLE = "#64748B"
BORDER = "#CBD5E1"
GRID = "#E2E8F0"
SURFACE = "#F8FAFC"
SLATE_BAR = "#64748B"
SLATE_LIGHT = "#94A3B8"
SLATE_SOFT = "#CBD5E1"
WHITE = "#FFFFFF"


def set_theme(lang: str) -> None:
    fonts = (
        ["Segoe UI", "Arial", "DejaVu Sans", "sans-serif"]
        if lang == "en"
        else ["Microsoft YaHei", "Noto Sans SC", "Segoe UI", "sans-serif"]
    )
    plt.rcParams.update(
        {
            "font.family": fonts,
            "font.size": 10,
            "axes.edgecolor": BORDER,
            "axes.linewidth": 0.9,
            "axes.labelcolor": TEXT,
            "axes.titlecolor": INK,
            "axes.titlesize": 11,
            "axes.titleweight": "bold",
            "axes.spines.top": False,
            "axes.spines.right": False,
            "axes.grid": True,
            "grid.color": GRID,
            "grid.linewidth": 0.75,
            "grid.linestyle": "--",
            "xtick.color": TEXT,
            "ytick.color": TEXT,
            "text.color": TEXT,
            "legend.frameon": False,
            "figure.facecolor": WHITE,
            "axes.facecolor": WHITE,
            "axes.unicode_minus": False,
        }
    )


def save_fig(fig: plt.Figure, stem: str, lang: str) -> None:
    path = OUT / f"{stem}_{lang}.png"
    fig.savefig(path, dpi=300, facecolor=WHITE, bbox_inches="tight", pad_inches=0.22)
    plt.close(fig)
    print(f"wrote {path.relative_to(ROOT)}")


def rbox(
    ax: plt.Axes,
    x: float,
    y: float,
    w: float,
    h: float,
    *,
    fc: str = WHITE,
    ec: str = BORDER,
    lw: float = 1.1,
    rad: float = 0.8,
    ls: str = "-",
    zorder: int = 2,
) -> FancyBboxPatch:
    patch = FancyBboxPatch(
        (x, y),
        w,
        h,
        boxstyle=f"round,pad=0,rounding_size={rad}",
        facecolor=fc,
        edgecolor=ec,
        linewidth=lw,
        linestyle=ls,
        zorder=zorder,
    )
    ax.add_patch(patch)
    return patch


def arrow(
    ax: plt.Axes,
    x1: float,
    y1: float,
    x2: float,
    y2: float,
    *,
    color: str = COBALT,
    lw: float = 1.7,
    ls: str = "-",
    zorder: int = 5,
) -> None:
    arr = FancyArrowPatch(
        (x1, y1),
        (x2, y2),
        arrowstyle="-|>,head_length=6.5,head_width=3.8",
        color=color,
        linewidth=lw,
        linestyle=ls,
        mutation_scale=1.0,
        shrinkA=0,
        shrinkB=0,
        zorder=zorder,
    )
    ax.add_patch(arr)


def pill(
    ax: plt.Axes,
    cx: float,
    cy: float,
    w: float,
    h: float,
    label: str,
    *,
    fc: str,
    ec: str,
    tc: str,
    fs: float = 8.4,
    bold: bool = True,
    zorder: int = 4,
) -> None:
    rbox(ax, cx - w / 2, cy - h / 2, w, h, fc=fc, ec=ec, lw=0.95, rad=min(h / 2, 0.9), zorder=zorder)
    ax.text(
        cx,
        cy,
        label,
        ha="center",
        va="center",
        fontsize=fs,
        fontweight="bold" if bold else "normal",
        color=tc,
        zorder=zorder + 1,
    )


# ═══════════════════════════════════════════════════════════════════════════
# FIGURE 1: ARCHITECTURE & CLOSED-LOOP DATA FLOW
# ═══════════════════════════════════════════════════════════════════════════
def fig_architecture(lang: str) -> None:
    set_theme(lang)
    zh = lang == "zh"

    fig, ax = plt.subplots(figsize=(13.6, 7.2))
    fig.subplots_adjust(left=0.012, right=0.988, top=0.845, bottom=0.075)
    ax.set_xlim(0, 100)
    ax.set_ylim(0, 52)
    ax.axis("off")

    fig.text(
        0.016,
        0.962,
        "Tbrain 架构全景 — 本地原话存储与程序级出处核验闭环"
        if zh
        else "Tbrain Architecture — Local, Verbatim, Provenance-Checked Memory",
        fontsize=15.5,
        fontweight="bold",
        color=INK,
        ha="left",
        va="top",
    )
    fig.text(
        0.016,
        0.905,
        "默认零外部大模型调用 · 本地 Markdown 原话只存不改 · 五大编程 Agent 共享同一份项目记忆"
        if zh
        else "Zero external LLM calls by default · Immutable Markdown source of truth · 5 coding agents sharing one local store",
        fontsize=9.8,
        color=MUTED,
        ha="left",
        va="top",
    )

    # ── 3 Swimlane containers ───────────────────────────────────────────────
    rbox(ax, 0.8, 1.5, 25.4, 49.0, fc=SURFACE, ec=BORDER, lw=1.1, ls="--", rad=1.4, zorder=1)
    rbox(ax, 29.8, 1.5, 41.2, 49.0, fc="#F5F9FF", ec=COBALT_LINE, lw=1.25, ls="--", rad=1.4, zorder=1)
    rbox(ax, 74.4, 1.5, 24.8, 49.0, fc="#F3FBF7", ec=EMERALD_LINE, lw=1.2, ls="--", rad=1.4, zorder=1)

    # Lane headers
    ax.text(
        2.2, 48.2,
        "1. 接入层（原生 Agent Hooks）" if zh else "1. NATIVE AGENT HOOKS",
        fontsize=9.6, fontweight="bold", color=INK, ha="left", va="center", zorder=3,
    )
    ax.text(
        31.2, 48.2,
        "2. 确定性纯 Rust 核心引擎（默认零 LLM）" if zh else "2. DETERMINISTIC PURE-RUST ENGINE ($0 LLM)",
        fontsize=9.6, fontweight="bold", color=COBALT_DEEP, ha="left", va="center", zorder=3,
    )
    ax.text(
        75.8, 48.2,
        "3. 交付给 Agent 与开发者" if zh else "3. DELIVERED TO AGENT & USER",
        fontsize=9.6, fontweight="bold", color=EMERALD, ha="left", va="center", zorder=3,
    )

    # ── Column 1: Agent Layer ───────────────────────────────────────────────
    # Card 1A: 5 Coding Agents
    rbox(ax, 2.0, 30.8, 23.0, 14.8, fc=WHITE, ec=INK, lw=1.3, rad=1.0, zorder=3)
    ax.text(
        13.5, 43.3,
        "五大编程 Agent 共享同一份记忆" if zh else "5 Coding Agents · 1 Shared Memory",
        fontsize=9.5, fontweight="bold", color=INK, ha="center", va="center", zorder=4,
    )
    # 5 crisp agent pills
    pill(ax, 6.2, 39.2, 7.2, 2.7, "Claude Code", fc=COBALT_TINT, ec=COBALT_LINE, tc=COBALT_DEEP, fs=7.8)
    pill(ax, 13.5, 39.2, 5.8, 2.7, "Codex", fc=COBALT_TINT, ec=COBALT_LINE, tc=COBALT_DEEP, fs=7.8)
    pill(ax, 20.6, 39.2, 7.0, 2.7, "Antigravity", fc=COBALT_TINT, ec=COBALT_LINE, tc=COBALT_DEEP, fs=7.8)
    pill(ax, 9.6, 35.6, 5.0, 2.7, "Pi", fc=COBALT_TINT, ec=COBALT_LINE, tc=COBALT_DEEP, fs=7.8)
    pill(ax, 17.0, 35.6, 5.4, 2.7, "DSH", fc=COBALT_TINT, ec=COBALT_LINE, tc=COBALT_DEEP, fs=7.8)
    ax.text(
        13.5, 32.5,
        "生命周期 Hook 接入 · 支持 Git 工作树\n不占 MCP 上下文，卸载零残留"
        if zh
        else "Native lifecycle hooks · Git worktree-aware\nZero MCP bloat · clean one-click disconnect",
        fontsize=7.9, color=MUTED, ha="center", va="center", linespacing=1.35, zorder=4,
    )

    # Card 1B: On-Demand Retrieval
    rbox(ax, 2.0, 16.0, 23.0, 10.6, fc=WHITE, ec=COBALT, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        13.5, 24.3,
        "Agent 按需检索与核对原文" if zh else "On-Demand Retrieval",
        fontsize=9.5, fontweight="bold", color=COBALT_DEEP, ha="center", va="center", zorder=4,
    )
    pill(ax, 13.5, 21.0, 18.8, 2.6, "tbrain search / read / list", fc=COBALT_TINT, ec=COBALT_LINE, tc=COBALT_DEEP, fs=8.0)
    ax.text(
        13.5, 17.9,
        "不再每轮盲推历史片段\n仅在需要背景时精准查阅"
        if zh
        else "No noisy per-turn push spam;\nqueried only when history is needed",
        fontsize=7.9, color=MUTED, ha="center", va="center", linespacing=1.32, zorder=4,
    )

    # Card 1C: Rule Mutations
    rbox(ax, 2.0, 3.0, 23.0, 10.6, fc=AMBER_TINT, ec=AMBER, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        13.5, 11.3,
        "Agent 提交规则变更" if zh else "Rule State Mutations",
        fontsize=9.5, fontweight="bold", color=AMBER, ha="center", va="center", zorder=4,
    )
    pill(ax, 13.5, 8.0, 20.6, 2.6, "tbrain flag --op add|supersede|retire|repeat", fc=WHITE, ec=AMBER_LINE, tc=AMBER, fs=7.1)
    ax.text(
        13.5, 4.9,
        "必须附带用户原话片段 --quote\nAgent 仅做语义判断，程序负责核验"
        if zh
        else "Must cite verbatim user --quote;\nmodel judges intent, code verifies facts",
        fontsize=7.9, color=MUTED, ha="center", va="center", linespacing=1.32, zorder=4,
    )

    # ── Column 2: Pure-Rust Core Engine ─────────────────────────────────────
    # Box 2A: Origin & Role Gate
    rbox(ax, 31.2, 36.8, 17.8, 8.8, fc=WHITE, ec=COBALT, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        40.1, 43.3,
        "来源与角色判定" if zh else "Origin & Role Gate",
        fontsize=9.3, fontweight="bold", color=COBALT_DEEP, ha="center", va="center", zorder=4,
    )
    ax.text(
        40.1, 39.6,
        "识别主会话 / Worker 子进程\n过滤宿主系统通知与自动续跑\n补齐干活途中用户补发消息"
        if zh
        else "Separates main turns, worker\nprocesses & host notifications;\ncaptures mid-run follow-ups",
        fontsize=7.8, color=MUTED, ha="center", va="center", linespacing=1.32, zorder=4,
    )

    # Box 2B: Subagent Isolation (Rose Guard)
    rbox(ax, 31.2, 27.8, 17.8, 6.2, fc=ROSE_TINT, ec=ROSE, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        40.1, 32.1,
        "子任务零写入隔离" if zh else "Subagent Isolation",
        fontsize=9.1, fontweight="bold", color=ROSE, ha="center", va="center", zorder=4,
    )
    ax.text(
        40.1, 29.5,
        "只读项目硬约束，绝不落盘会话" if zh else "Reads rules, never writes sessions",
        fontsize=7.8, color=ROSE, ha="center", va="center", zorder=4,
    )

    # Box 2C: Immutable Markdown Source of Truth (tall centerpiece)
    rbox(ax, 52.6, 27.8, 17.0, 17.8, fc=EMERALD_TINT, ec=EMERALD, lw=1.4, rad=1.0, zorder=3)
    ax.text(
        61.1, 43.3,
        "sessions/*.md" if zh else "sessions/*.md",
        fontsize=9.6, fontweight="bold", color=EMERALD, ha="center", va="center", zorder=4,
    )
    ax.text(
        61.1, 40.8,
        "只追加原话底稿（唯一事实源）" if zh else "Append-Only Source of Truth",
        fontsize=8.0, fontweight="bold", color=TEXT, ha="center", va="center", zorder=4,
    )
    # Mini markdown preview inside Box 2C
    rbox(ax, 53.7, 32.2, 14.8, 7.1, fc=WHITE, ec=EMERALD_LINE, lw=0.9, rad=0.6, zorder=4)
    ax.text(
        54.5, 38.0,
        "### U12  [2026-12-25 10:04]",
        fontsize=7.0, family="Consolas", fontweight="bold", color=COBALT_DEEP, ha="left", va="center", zorder=5,
    )
    ax.text(
        54.5, 36.1,
        "原话块永久冻结、绝不改写" if zh else "Verbatim user turn (immutable)",
        fontsize=7.2, color=TEXT, ha="left", va="center", zorder=5,
    )
    ax.text(
        54.5, 34.0,
        "- [DECISION] {add/replace/revoke}",
        fontsize=6.8, family="Consolas", color=AMBER, ha="left", va="center", zorder=5,
    )
    ax.text(
        61.1, 29.8,
        "无 LLM 摘要 · 原子落盘 · 无锁死" if zh else "Zero LLM rewrite · Atomic writes",
        fontsize=7.6, color=EMERALD, ha="center", va="center", zorder=4,
    )

    # Box 2D: Message-Level Search Engine (wide bar spanning Col 2)
    rbox(ax, 31.2, 16.0, 38.4, 9.2, fc=WHITE, ec=COBALT, lw=1.35, rad=1.0, zorder=3)
    ax.text(
        50.4, 23.1,
        "分层段索引 segidx 与分域检索引擎（纯 Rust）" if zh else "Pure-Rust segidx LSM & Fielded Search Engine",
        fontsize=9.3, fontweight="bold", color=COBALT_DEEP, ha="center", va="center", zorder=4,
    )
    # 3 crisp engine component chips inside Box 2D
    pill(
        ax, 38.2, 19.1, 12.2, 3.8,
        "分域 BM25F · 64KB 缓冲读\n75/25 双通道时间正序" if zh else "Fielded BM25F · 64KiB Buf\n75/25 Chronological Pack",
        fc=COBALT_TINT, ec=COBALT_LINE, tc=COBALT_DEEP, fs=7.2, bold=False,
    )
    pill(
        ax, 50.8, 19.1, 11.4, 3.8,
        "双语时间线 + 公开词典\nCC-CEDICT（零人工词）" if zh else "Bilingual Timeline +\nPinned CC-CEDICT Lexicon",
        fc=EMERALD_TINT, ec=EMERALD_LINE, tc=EMERALD, fs=7.2, bold=False,
    )
    pill(
        ax, 63.1, 19.1, 11.6, 3.8,
        "门控 ONNX 向量兜底\n默认关闭 · 权威冲突禁用" if zh else "Gated ONNX Fallback\nOff by Default · R1-Strict",
        fc=SURFACE, ec=BORDER, tc=MUTED, fs=7.2, bold=False,
    )

    # Box 2E: Provenance Verifier
    rbox(ax, 31.2, 3.0, 17.8, 10.6, fc=AMBER_TINT, ec=AMBER, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        40.1, 11.4,
        "程序级出处与版本校验" if zh else "Provenance & Lock Check",
        fontsize=9.1, fontweight="bold", color=AMBER, ha="center", va="center", zorder=4,
    )
    ax.text(
        40.1, 6.9,
        "• 逐字核对 quote 在用户消息中\n• 乐观锁 --base-version 防覆盖\n• 硬约束仅凭用户新话可放宽"
        if zh
        else "• Verifies quote verbatim in #U<n>\n• --base-version optimistic lock\n• Hard constraints need new user words",
        fontsize=7.6, color=TEXT, ha="center", va="center", linespacing=1.35, zorder=4,
    )

    # Box 2F: Deterministic Rule Replay
    rbox(ax, 52.6, 3.0, 17.0, 10.6, fc=AMBER_TINT, ec=AMBER, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        61.1, 11.4,
        "规则治理与 segidx 自愈" if zh else "Governance & Self-Heal",
        fontsize=9.1, fontweight="bold", color=AMBER, ha="center", va="center", zorder=4,
    )
    ax.text(
        61.1, 6.9,
        "四值规则状态 · 显式 --worktree\n1 行撤销墓碑防静默遗忘\nsegidx 误删/外改自动重建"
        if zh
        else "4-valued rule state · --worktree\n1-line revocation tombstones\nsegidx auto-heals on edit/loss",
        fontsize=7.4, color=TEXT, ha="center", va="center", linespacing=1.35, zorder=4,
    )

    # ── Column 3: Delivered to Agent & User ─────────────────────────────────
    # Card 3C (Top): Human-Readable Vault
    rbox(ax, 75.8, 32.0, 22.0, 13.6, fc=WHITE, ec=EMERALD, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        86.8, 43.3,
        "可读、可审计的本地记忆库" if zh else "Auditable Local Markdown Vault",
        fontsize=9.2, fontweight="bold", color=EMERALD, ha="center", va="center", zorder=4,
    )
    ax.text(
        86.8, 37.4,
        "• 纯文本 Markdown，零厂商锁定\n• 同一仓库多工作树自动共享\n• 手动删/挪会话文件自动容错\n• 桌面工作台一键管理 5 端接入"
        if zh
        else "• Plain Markdown, zero lock-in\n• Shared across Git worktrees\n• Survives moved/deleted files\n• Desktop app for 1-click setup",
        fontsize=7.9, color=TEXT, ha="center", va="center", linespacing=1.42, zorder=4,
    )

    # Card 3A (Middle): Honest Search Output
    rbox(ax, 75.8, 16.0, 22.0, 13.4, fc=WHITE, ec=COBALT, lw=1.25, rad=1.0, zorder=3)
    ax.text(
        86.8, 27.1,
        "透明诚实的搜索结果" if zh else "Honest Search Output",
        fontsize=9.2, fontweight="bold", color=COBALT_DEEP, ha="center", va="center", zorder=4,
    )
    ax.text(
        86.8, 21.1,
        "• 用户原话置顶，助手回复居后\n• 标明命中/已显示条数与翻页\n• 旧规则证据直标「非现行要求」\n• 附日期换算与距今天数"
        if zh
        else "• User quotes first, assistant second\n• Explicit coverage + --page 2 hint\n• Retired quotes tagged NOT ACTIVE\n• Resolved dates & days-ago metadata",
        fontsize=7.9, color=TEXT, ha="center", va="center", linespacing=1.42, zorder=4,
    )

    # Card 3B (Bottom): Session Start & Post-Compaction
    rbox(ax, 75.8, 3.0, 22.0, 10.6, fc=EMERALD_TINT, ec=EMERALD, lw=1.35, rad=1.0, zorder=3)
    ax.text(
        86.8, 11.4,
        "开局注入、墓碑与压缩恢复" if zh else "Startup, Tombstones & Recovery",
        fontsize=9.1, fontweight="bold", color=EMERALD, ha="center", va="center", zorder=4,
    )
    ax.text(
        86.8, 6.8,
        "• 新会话 & 压缩后注入现行约束原话\n• 1 行列出已撤销旧规，省 55% 空样板\n• 重复纠正 ≥2 次自动置顶提醒"
        if zh
        else "• Active constraints + #U<n> quotes\n• 1-line retired tombstones (−55% boilerplate)\n• Repeat count >=2 pinned to top",
        fontsize=7.6, color=TEXT, ha="center", va="center", linespacing=1.36, zorder=4,
    )

    # ── Orthogonal, Zero-Crossing Arrows ────────────────────────────────────
    # 1A -> 2A
    arrow(ax, 25.0, 41.2, 31.2, 41.2, color=COBALT)
    ax.text(28.1, 42.3, "Hook", fontsize=7.6, fontweight="bold", color=COBALT_DEEP, ha="center", va="bottom")

    # 2A -> 2C (Main session)
    arrow(ax, 49.0, 41.2, 52.6, 41.2, color=COBALT)
    ax.text(50.8, 42.3, "主会话" if zh else "Main", fontsize=7.2, fontweight="bold", color=COBALT_DEEP, ha="center", va="bottom")

    # 2A -> 2B (Worker)
    arrow(ax, 40.1, 36.8, 40.1, 34.0, color=ROSE)
    ax.text(40.9, 35.4, "子进程" if zh else "Worker", fontsize=7.2, fontweight="bold", color=ROSE, ha="left", va="center")

    # 2C -> 2D (Read markdown for search)
    arrow(ax, 61.1, 27.8, 61.1, 25.2, color=EMERALD)

    # 1B -> 2D (On-demand query)
    arrow(ax, 25.0, 20.6, 31.2, 20.6, color=COBALT, ls="--")
    ax.text(28.1, 21.7, "按需查" if zh else "Query", fontsize=7.5, fontweight="bold", color=COBALT_DEEP, ha="center", va="bottom")

    # 1C -> 2E -> 2F
    arrow(ax, 25.0, 8.3, 31.2, 8.3, color=AMBER)
    ax.text(28.1, 9.4, "flag", fontsize=7.5, fontweight="bold", color=AMBER, ha="center", va="bottom")
    arrow(ax, 49.0, 8.3, 52.6, 8.3, color=AMBER)

    # 2F -> 2D (Rule signposts & active/retired tags)
    arrow(ax, 61.1, 13.6, 61.1, 16.0, color=AMBER, ls="--")
    ax.text(62.0, 14.8, "路标与现行状态" if zh else "signposts & status", fontsize=7.0, color=AMBER, ha="left", va="center")

    # Column 2 -> Column 3 (3 clean parallel outputs)
    arrow(ax, 69.6, 38.8, 75.8, 38.8, color=EMERALD)
    arrow(ax, 69.6, 20.6, 75.8, 20.6, color=COBALT)
    arrow(ax, 69.6, 8.3, 75.8, 8.3, color=EMERALD)

    # Legend strip at bottom
    handles = [
        Patch(facecolor=COBALT_TINT, edgecolor=COBALT, label="核心读写与按消息检索" if zh else "Core Hook & Search Path"),
        Patch(facecolor=EMERALD_TINT, edgecolor=EMERALD, label="原话唯一事实源与注入" if zh else "Verbatim Vault & Delivery"),
        Patch(facecolor=AMBER_TINT, edgecolor=AMBER, label="规则出处校验与回放" if zh else "Rule Provenance & Replay"),
        Patch(facecolor=ROSE_TINT, edgecolor=ROSE, label="子代理零写入防护" if zh else "Subagent Write Isolation"),
    ]
    fig.legend(
        handles=handles,
        loc="lower center",
        bbox_to_anchor=(0.5, 0.01),
        ncol=4,
        fontsize=8.6,
        handlelength=1.4,
        columnspacing=2.0,
    )

    save_fig(fig, "architecture", lang)


# ═══════════════════════════════════════════════════════════════════════════
# FIGURE 2: ARCHITECTURAL MECHANISM COMPARISON MATRIX
# ═══════════════════════════════════════════════════════════════════════════
def fig_comparison(lang: str) -> None:
    set_theme(lang)
    zh = lang == "zh"

    fig, ax = plt.subplots(figsize=(13.2, 6.6))
    fig.subplots_adjust(left=0.012, right=0.988, top=0.84, bottom=0.085)
    ax.set_xlim(0, 100)
    ax.set_ylim(0, 56)
    ax.axis("off")

    fig.text(
        0.016,
        0.96,
        "机制对比 — Tbrain 与主流编程 Agent 记忆方案的核心差异"
        if zh
        else "Why Tbrain? Architectural Comparison Across Memory Approaches",
        fontsize=15.5,
        fontweight="bold",
        color=INK,
        ha="left",
        va="top",
    )
    fig.text(
        0.016,
        0.90,
        "聚焦长期多会话工程协作的 7 项核心机制 · 对照各类方案的典型默认形态"
        if zh
        else "Comparing 7 default engineering guarantees for long-running, multi-session software development",
        fontsize=9.8,
        color=MUTED,
        ha="left",
        va="top",
    )

    cols = (
        [
            (1.0, 23.0, "工程机制维度"),
            (25.2, 18.8, "Tbrain 2.9"),
            (45.2, 17.5, "手写规则文件\nCLAUDE.md / AGENTS.md"),
            (63.7, 17.8, "LLM 摘要型记忆\n如 Mem0 / Graphiti"),
            (82.5, 16.5, "纯全文 / 向量 RAG\n普通检索插件"),
        ]
        if zh
        else [
            (1.0, 23.0, "Engineering Guarantee"),
            (25.2, 18.8, "Tbrain 2.9"),
            (45.2, 17.5, "Static Rule Files\nCLAUDE.md / AGENTS.md"),
            (63.7, 17.8, "LLM-Summarized Memory\ne.g. Mem0, Graphiti"),
            (82.5, 16.5, "Naive Full-Text /\nVector RAG"),
        ]
    )

    rows = (
        [
            (
                "默认零 LLM 依赖",
                "纯本地运行、无需密钥",
                ("good", "✓ 纯 Rust · $0 维护费"),
                ("good", "✓ 本地静态文件"),
                ("bad", "✕ 写入须调外部模型"),
                ("warn", "△ 强依赖嵌入模型"),
            ),
            (
                "原话块只存不改",
                "拒绝二手摘要失真",
                ("good", "✓ 原话只追加不改写"),
                ("na", "— 无会话归档"),
                ("bad", "✕ 摘要重写易丢细节"),
                ("good", "✓ 保留原始切块"),
            ),
            (
                "规则出处程序核验",
                "约束逐字锚定用户原话",
                ("good", "✓ 强校 #U<n> 原文"),
                ("warn", "△ 全靠人工维护"),
                ("bad", "✕ 无代码级出处校验"),
                ("na", "— 无规则状态层"),
            ),
            (
                "防旧决定回流",
                "版本锁与明确替代标记",
                ("good", "✓ 乐观锁 + 非现行标"),
                ("warn", "△ 需手动删改旧条款"),
                ("bad", "✕ 旧摘要常反复回流"),
                ("bad", "✕ 新旧片段按相似混排"),
            ),
            (
                "子代理写入隔离",
                "防止 Worker 污染主记忆",
                ("good", "✓ Hook 只读不写入"),
                ("na", "— 不涉及自动写入"),
                ("bad", "✕ 共享写入通道易污染"),
                ("bad", "✕ 共享索引易混入噪声"),
            ),
            (
                "多 Agent 与工作树共享",
                "一套本地记忆跨工具通用",
                ("good", "✓ 5 端 Hook + 工作树"),
                ("warn", "△ 仅静态文件无状态"),
                ("warn", "△ 依赖 MCP / 自定义接"),
                ("warn", "△ 依赖 MCP / 自定义接"),
            ),
            (
                "诚实覆盖与索引自愈",
                "没给全就明说，坏了可重建",
                ("good", "✓ 原话优先 + 自动重建"),
                ("na", "— 无检索引擎"),
                ("bad", "✕ 黑盒 Top-k 无覆盖数"),
                ("warn", "△ 仅 Top-k 难判缺漏"),
            ),
        ]
        if zh
        else [
            (
                "Zero LLM Dependency",
                "Local-first, $0 maintenance",
                ("good", "✓ Pure Rust · $0 LLM"),
                ("good", "✓ Local static file"),
                ("bad", "✕ LLM calls on ingest"),
                ("warn", "△ Requires embedder"),
            ),
            (
                "Verbatim Source of Truth",
                "No second-hand summary drift",
                ("good", "✓ Append-only raw turns"),
                ("na", "— No session archive"),
                ("bad", "✕ Rewritten summaries"),
                ("good", "✓ Raw text chunks"),
            ),
            (
                "Code-Verified Provenance",
                "Rules anchored to user #U<n>",
                ("good", "✓ Verbatim #U<n> check"),
                ("warn", "△ Manual editing only"),
                ("bad", "✕ No code-level guard"),
                ("na", "— No rule state layer"),
            ),
            (
                "Stale-Rule Prevention",
                "Version lock & explicit retire",
                ("good", "✓ Lock + NOT ACTIVE tag"),
                ("warn", "△ Manual cleanup"),
                ("bad", "✕ Old summaries return"),
                ("bad", "✕ Old & new mixed"),
            ),
            (
                "Subagent Write Isolation",
                "Workers can't poison memory",
                ("good", "✓ Read-only in hooks"),
                ("na", "— Not applicable"),
                ("bad", "✕ Shared write path"),
                ("bad", "✕ Shared noisy index"),
            ),
            (
                "Multi-Agent & Worktree",
                "5 agents sharing one vault",
                ("good", "✓ 5 hooks + worktrees"),
                ("warn", "△ Static repo file only"),
                ("warn", "△ Via MCP / custom API"),
                ("warn", "△ Via MCP / custom API"),
            ),
            (
                "Honest Recall & Self-Heal",
                "Coverage stats + auto-rebuild",
                ("good", "✓ User-first + reindex"),
                ("na", "— No search engine"),
                ("bad", "✕ Opaque top-k recall"),
                ("warn", "△ Top-k without stats"),
            ),
        ]
    )

    styles = {
        "good": (EMERALD_TINT, EMERALD_LINE, EMERALD),
        "warn": (AMBER_TINT, AMBER_LINE, AMBER),
        "bad": (ROSE_TINT, ROSE_LINE, ROSE),
        "na": (SURFACE, BORDER, SUBTLE),
    }

    # Spotlight column backdrop for Tbrain
    rbox(ax, 24.7, 1.8, 19.8, 52.8, fc="#F5F9FF", ec=COBALT, lw=1.7, rad=1.1, zorder=2)

    # Headers
    hy = 48.2
    hh = 5.8
    for idx, (x, w, title) in enumerate(cols):
        if idx == 1:
            rbox(ax, x, hy, w, hh, fc=COBALT, ec=COBALT, lw=1.0, rad=0.9, zorder=4)
            ax.text(x + w / 2, hy + hh / 2, title, ha="center", va="center", fontsize=10.5, fontweight="bold", color=WHITE, zorder=5)
        else:
            rbox(ax, x, hy, w, hh, fc=SURFACE, ec=BORDER, lw=1.0, rad=0.9, zorder=3)
            ax.text(x + w / 2, hy + hh / 2, title, ha="center", va="center", fontsize=8.8, fontweight="bold", color=INK, linespacing=1.25, zorder=4)

    # Rows
    row_h = 6.2
    top_y = 41.2
    for r_idx, (dim, sub, c1, c2, c3, c4) in enumerate(rows):
        y = top_y - r_idx * row_h
        if r_idx % 2 == 1:
            rbox(ax, 1.0, y - 0.5, 98.0, row_h - 0.4, fc="#FAFBFD", ec="none", lw=0, rad=0.4, zorder=1)
        # Left dimension label
        ax.text(2.0, y + 3.4, dim, ha="left", va="center", fontsize=9.1, fontweight="bold", color=INK, zorder=4)
        ax.text(2.0, y + 1.2, sub, ha="left", va="center", fontsize=7.8, color=SUBTLE, zorder=4)
        # Status pills
        for c_idx, (kind, label) in enumerate([c1, c2, c3, c4], start=1):
            x, w, _ = cols[c_idx]
            fc, ec, tc = styles[kind]
            pill(
                ax,
                x + w / 2,
                y + 2.4,
                w - 1.2,
                3.9,
                label,
                fc=fc,
                ec=ec,
                tc=tc,
                fs=8.1 if c_idx == 1 else 7.8,
                bold=(c_idx == 1),
                zorder=4,
            )

    fig.text(
        0.016,
        0.025,
        "注：对照各类方案的典型默认工程形态；同口径量化实测（BEAM 500K 三方对照、PrefEval 压缩恢复、2.8 检索实测）见下文。"
        if zh
        else "Note: Reflects default out-of-the-box behavior of each category. See paired quantitative evaluations (BEAM 500K, PrefEval & retrieval) below.",
        fontsize=8.3,
        color=SUBTLE,
        ha="left",
        va="bottom",
    )

    save_fig(fig, "comparison", lang)


# ═══════════════════════════════════════════════════════════════════════════
# FIGURE 3: BEAM 500K HEAD-TO-HEAD EVALUATION & EFFICIENCY
# ═══════════════════════════════════════════════════════════════════════════
def fig_beam_eval(lang: str) -> None:
    set_theme(lang)
    zh = lang == "zh"

    b = EVAL["beam_500k"]
    tb = b["systems"]["tbrain"]
    m0 = b["systems"]["mem0"]
    ev = b["systems"]["everos"]

    fig = plt.figure(figsize=(13.6, 6.45))
    gs = fig.add_gridspec(2, 3, width_ratios=[1.65, 0.88, 0.92], height_ratios=[1.0, 1.0], wspace=0.31, hspace=0.48)
    fig.subplots_adjust(left=0.145, right=0.98, top=0.735, bottom=0.145)

    ax_acc = fig.add_subplot(gs[:, 0])
    ax_ing = fig.add_subplot(gs[:, 1])
    ax_tok = fig.add_subplot(gs[0, 2])
    ax_dsk = fig.add_subplot(gs[1, 2])

    fig.text(
        0.015,
        0.96,
        "BEAM 500K 三方同口径实测（35 段长对话 · 700 题 · 1,959 评分点）"
        if zh
        else "BEAM 500K Head-to-Head Evaluation (35 Conversations · 700 Questions)",
        fontsize=15.0,
        fontweight="bold",
        color=INK,
        ha="left",
        va="top",
    )
    fig.text(
        0.015,
        0.898,
        "相同对话、相同答题与盲判模型（gpt-5.6-luna）、同为 32,000 字符预算 · Tbrain 2.8.1 全程零大模型写入、零向量触发"
        if zh
        else "Same conversations, same model & blind rubric judge (gpt-5.6-luna), 32k-char budget · Zero LLM ingestion in Tbrain 2.8.1",
        fontsize=9.6,
        color=MUTED,
        ha="left",
        va="top",
    )

    # ── Panel (a): Overall & Key Categories (Horizontal Grouped Bars) ───────
    cats = [
        ("overall", "总体均分\n(700 题)" if zh else "Overall Mean\n(700 Q)"),
        ("abstention", "证据不足拒答\n(70 题)" if zh else "Abstention\n(70 Q)"),
        ("information_extraction", "信息提取\n(70 题)" if zh else "Info Extraction\n(70 Q)"),
        ("knowledge_update", "知识更新\n(70 题)" if zh else "Knowledge Update\n(70 Q)"),
        ("preference_following", "偏好遵守\n(70 题)" if zh else "Preference Follow\n(70 Q)"),
    ]

    def get_val(sys_dict: dict, key: str) -> float:
        return sys_dict["score_100"] if key == "overall" else sys_dict["by_type_100"][key]

    y_pos = list(range(len(cats)))[::-1]
    bar_h = 0.24
    for y, (key, _) in zip(y_pos, cats):
        vt, vm, ve = get_val(tb, key), get_val(m0, key), get_val(ev, key)
        ax_acc.barh(y + bar_h, vt, bar_h, color=COBALT, edgecolor=COBALT, zorder=3)
        ax_acc.barh(y, vm, bar_h, color=SLATE_BAR, edgecolor=SLATE_BAR, zorder=3)
        ax_acc.barh(y - bar_h, ve, bar_h, color=SLATE_SOFT, edgecolor=SLATE_LIGHT, lw=0.8, zorder=3)
        ax_acc.text(vt + 1.2, y + bar_h, f"{vt:.1f}", va="center", ha="left", fontsize=8.4, fontweight="bold", color=COBALT_DEEP)
        ax_acc.text(vm + 1.2, y, f"{vm:.1f}", va="center", ha="left", fontsize=8.0, color=MUTED)
        ax_acc.text(ve + 1.2, y - bar_h, f"{ve:.1f}", va="center", ha="left", fontsize=8.0, color=SUBTLE)

    # Highlight the +17.1 / +23.6 abstention lead cleanly
    ax_acc.annotate(
        "+17.1 / +23.6" if zh else "+17.1 / +23.6 pts",
        xy=(tb["by_type_100"]["abstention"] + 10.5, 3 + bar_h),
        xytext=(tb["by_type_100"]["abstention"] + 13.5, 3 + bar_h),
        va="center",
        ha="left",
        fontsize=8.0,
        fontweight="bold",
        color=EMERALD,
        bbox={"boxstyle": "round,pad=0.25", "fc": EMERALD_TINT, "ec": EMERALD_LINE, "lw": 0.9},
        zorder=5,
    )

    ax_acc.set_yticks(y_pos, [lbl for _, lbl in cats], fontsize=8.9)
    ax_acc.set_xlim(0, 108)
    ax_acc.set_xticks(range(0, 101, 20))
    ax_acc.set_xlabel("百分制评分项均分（/100）" if zh else "Mean Rubric Score (/100)", fontsize=9.2, labelpad=5)
    ax_acc.grid(axis="x", linestyle="--", color=GRID)
    ax_acc.grid(axis="y", visible=False)
    ax_acc.set_title("(a) 问答得分与核心能力分项" if zh else "(a) Overall Score & Key Categories", loc="left", pad=12, fontsize=10.4)

    # Legend across top of figure
    fig.legend(
        handles=[
            Patch(facecolor=COBALT, edgecolor=COBALT, label="Tbrain 2.8.1 (纯本地无 LLM 写入)" if zh else "Tbrain 2.8.1 ($0 LLM ingest)"),
            Patch(facecolor=SLATE_BAR, edgecolor=SLATE_BAR, label="Mem0 2.2.1"),
            Patch(facecolor=SLATE_SOFT, edgecolor=SLATE_LIGHT, label="EverOS (b1f865e)"),
        ],
        loc="upper left",
        bbox_to_anchor=(0.015, 0.855),
        ncol=3,
        fontsize=8.8,
        columnspacing=1.8,
    )

    # ── Panel (b): Cumulative Ingestion Time (Hours) ────────────────────────
    ing_labels = ["Tbrain\n2.8.1", "EverOS", "Mem0\n2.2.1"]
    ing_hours = [tb["ingest_seconds"] / 3600.0, ev["ingest_seconds"] / 3600.0, m0["ingest_seconds"] / 3600.0]
    ing_colors = [COBALT, SLATE_SOFT, SLATE_BAR]
    ing_edges = [COBALT, SLATE_LIGHT, SLATE_BAR]

    bars = ax_ing.bar(range(3), ing_hours, width=0.56, color=ing_colors, edgecolor=ing_edges, lw=0.9, zorder=3)
    for idx, (bar, hrs) in enumerate(zip(bars, ing_hours)):
        col = COBALT_DEEP if idx == 0 else MUTED
        ax_ing.text(
            bar.get_x() + bar.get_width() / 2,
            hrs + 1.8,
            f"{hrs:.1f} h",
            ha="center",
            va="bottom",
            fontsize=9.2 if idx == 0 else 8.6,
            fontweight="bold" if idx == 0 else "normal",
            color=col,
        )

    ax_ing.annotate(
        "19,029 轮原话全存\n0 次 LLM 抽取" if zh else "19,029 turns verbatim\n0 LLM extractions",
        xy=(0, ing_hours[0] + 6.2),
        xytext=(0.0, 52.0),
        ha="center",
        va="center",
        fontsize=7.7,
        fontweight="bold",
        color=COBALT_DEEP,
        bbox={"boxstyle": "round,pad=0.32", "fc": COBALT_TINT, "ec": COBALT_LINE, "lw": 0.9},
        arrowprops={"arrowstyle": "->", "color": COBALT, "lw": 1.1},
        zorder=5,
    )

    ax_ing.set_xlim(-0.65, 2.55)
    ax_ing.set_xticks(range(3), ing_labels, fontsize=8.8)
    ax_ing.set_ylim(0, 72)
    ax_ing.set_yticks(range(0, 71, 20))
    ax_ing.set_ylabel("累计入库耗时（小时，越低越好）" if zh else "Cumulative Ingest Hours (lower = better)", fontsize=8.8)
    ax_ing.grid(axis="y", linestyle="--", color=GRID)
    ax_ing.grid(axis="x", visible=False)
    ax_ing.set_title("(b) 35 段长对话入库成本" if zh else "(b) Ingestion Effort (35 Convs)", loc="left", pad=12, fontsize=10.4)

    # ── Panel (c1): Avg Memory Context Tokens per Question ──────────────────
    tok_vals = [tb["estimated_memory_tokens"], m0["estimated_memory_tokens"], ev["estimated_memory_tokens"]]
    tok_names = ["Tbrain", "Mem0", "EverOS"]
    ax_tok.barh([2, 1, 0], tok_vals, height=0.56, color=[COBALT, SLATE_BAR, SLATE_SOFT], edgecolor=[COBALT, SLATE_BAR, SLATE_LIGHT], zorder=3)
    for y_i, val in zip([2, 1, 0], tok_vals):
        ax_tok.text(
            val + 220,
            y_i,
            f"{val:,.0f}" + (" (-21%)" if y_i == 2 else ""),
            va="center",
            ha="left",
            fontsize=8.3 if y_i == 2 else 8.0,
            fontweight="bold" if y_i == 2 else "normal",
            color=COBALT_DEEP if y_i == 2 else MUTED,
        )
    ax_tok.set_yticks([2, 1, 0], tok_names, fontsize=8.7)
    ax_tok.set_xlim(0, 11400)
    ax_tok.set_xticks([0, 4000, 8000])
    ax_tok.grid(axis="x", linestyle="--", color=GRID)
    ax_tok.grid(axis="y", visible=False)
    ax_tok.set_title("(c) 每题记忆上下文（估算 tokens）" if zh else "(c) Avg Context / Query (est. tokens)", loc="left", pad=8, fontsize=9.8)

    # ── Panel (c2): Standalone Store Footprint (MB) ─────────────────────────
    # Verified from docs/research/2026-12-25-beam-and-preferences.md:
    # Tbrain standalone dir 79.46 MB (+ optional shared 241 MiB fallback model), Mem0 2,984.97 MB
    dsk_vals = [79.46, 2984.97]
    dsk_names = ["Tbrain\n2.8.1", "Mem0\n2.2.1"]
    ax_dsk.barh([1, 0], dsk_vals, height=0.52, color=[EMERALD, SLATE_BAR], zorder=3)
    ax_dsk.text(
        79.46 + 90,
        1,
        "79.5 MB (小 37 倍)" if zh else "79.5 MB (37x smaller)",
        va="center",
        ha="left",
        fontsize=8.4,
        fontweight="bold",
        color=EMERALD,
    )
    ax_dsk.text(
        2984.97 + 90,
        0,
        "2,985 MB",
        va="center",
        ha="left",
        fontsize=8.2,
        color=MUTED,
    )
    ax_dsk.set_yticks([1, 0], dsk_names, fontsize=8.7)
    ax_dsk.set_xlim(0, 4150)
    ax_dsk.set_xticks([0, 1500, 3000])
    ax_dsk.grid(axis="x", linestyle="--", color=GRID)
    ax_dsk.grid(axis="y", visible=False)
    ax_dsk.set_title("(d) 独立结果目录磁盘占用（MB）" if zh else "(d) Standalone Store Size (MB)", loc="left", pad=8, fontsize=9.8)

    dm = b["tbrain_minus"]["mem0"]
    de = b["tbrain_minus"]["everos"]
    fig.text(
        0.015,
        0.018,
        (
            f"注：按对话簇重抽 10,000 次：Tbrain − Mem0 = +{dm['diff_points']:.2f} [{dm['ci95_points'][0]:+.2f}, {dm['ci95_points'][1]:+.2f}]，"
            f"Tbrain − EverOS = +{de['diff_points']:.2f} [{de['ci95_points'][0]:+.2f}, {de['ci95_points'][1]:+.2f}]，均未跨过 5 分显著门槛。"
            f"\n剔除 70 道拒答题后三家均分接近（65.2 / 65.5 / 65.3）；检索中位延迟 Tbrain 531ms（含 CLI 进程启动）vs Mem0 250ms / EverOS 344ms；Tbrain 另含可选共享兜底模型 ~241 MiB。"
        )
        if zh
        else (
            f"Note: 10,000 conversation-cluster bootstrap: Tbrain − Mem0 = +{dm['diff_points']:.2f} [{dm['ci95_points'][0]:+.2f}, {dm['ci95_points'][1]:+.2f}], "
            f"Tbrain − EverOS = +{de['diff_points']:.2f} [{de['ci95_points'][0]:+.2f}, {de['ci95_points'][1]:+.2f}] (neither crosses the 5-pt superiority margin)."
            f"\nExcluding 70 abstention Qs, all three average ~65.2–65.5. Retrieval median: Tbrain 531ms (CLI spawn) vs Mem0 250ms / EverOS 344ms; optional fallback model adds ~241 MiB shared."
        ),
        fontsize=7.9,
        color=SUBTLE,
        ha="left",
        va="bottom",
        linespacing=1.35,
    )

    save_fig(fig, "beam_eval", lang)


# ═══════════════════════════════════════════════════════════════════════════
# FIGURE 4: RULE ADHERENCE, COMPACTION RECOVERY & MESSAGE-LEVEL SEARCH
# ═══════════════════════════════════════════════════════════════════════════
def fig_rules_recovery(lang: str) -> None:
    set_theme(lang)
    zh = lang == "zh"

    p = EVAL["preferences"]
    ask = p["ask"]["followed"]
    cmp = p["compact"]["followed"]

    fig, (ax1, ax2) = plt.subplots(1, 2, figsize=(13.4, 5.6), gridspec_kw={"width_ratios": [1.15, 1.0], "wspace": 0.25})
    fig.subplots_adjust(left=0.065, right=0.985, top=0.76, bottom=0.185)

    fig.text(
        0.015,
        0.96,
        "告别反复交代：规则跨会话生效、上下文压缩恢复与原话首屏命中"
        if zh
        else "Stop Repeating Yourself: Rule Survival, Compaction Recovery & Search",
        fontsize=15.0,
        fontweight="bold",
        color=INK,
        ha="left",
        va="top",
    )
    fig.text(
        0.015,
        0.896,
        "基于 Tbrain 2.8.1 规则护栏验收（PrefEval）与按消息确定性检索实测（零 LLM 调用）"
        if zh
        else "Measured on Tbrain 2.8.1 rule guardrails (PrefEval) and deterministic message-level search ($0 LLM)",
        fontsize=9.6,
        color=MUTED,
        ha="left",
        va="top",
    )

    # ── Panel (a): Rule Adherence & Compaction Recovery ─────────────────────
    # Group 1: Cross-session (n=100): None 13%, 2.8.0 70%, 2.8.1 79%
    # Group 2: After Auto-Compaction (n=40): 2.8.0 55%, 2.8.1 77.5%
    # Group 3: Explicit Retire (n=20): 2.8.0 85%, 2.8.1 100%
    g_x = [0.0, 1.25, 2.35]
    w = 0.28

    # Group 1 (3 bars)
    b_none = ax1.bar(g_x[0] - w, ask["none"], w, color=ROSE_TINT, edgecolor=ROSE, lw=1.0, zorder=3)
    b_old1 = ax1.bar(g_x[0], ask["v280"], w, color=SLATE_SOFT, edgecolor=SLATE_LIGHT, lw=0.9, zorder=3)
    b_new1 = ax1.bar(g_x[0] + w, ask["new"], w, color=COBALT, edgecolor=COBALT, zorder=3)

    # Group 2 (2 bars)
    c_old = cmp["v280"] / p["compact"]["n"] * 100
    c_new = cmp["new"] / p["compact"]["n"] * 100
    ax1.bar(g_x[1] - w / 2, c_old, w, color=SLATE_SOFT, edgecolor=SLATE_LIGHT, lw=0.9, zorder=3)
    ax1.bar(g_x[1] + w / 2, c_new, w, color=COBALT, edgecolor=COBALT, zorder=3)

    # Group 3 (2 bars)
    r_old = p["v280"]["drop_retired_of_20"] / 20 * 100
    r_new = p["new"]["drop_retired_of_20"] / 20 * 100
    ax1.bar(g_x[2] - w / 2, r_old, w, color=SLATE_SOFT, edgecolor=SLATE_LIGHT, lw=0.9, zorder=3)
    ax1.bar(g_x[2] + w / 2, r_new, w, color=EMERALD, edgecolor=EMERALD, zorder=3)

    # Value labels
    ax1.text(g_x[0] - w, ask["none"] + 2.0, f"{ask['none']}%", ha="center", va="bottom", fontsize=8.4, fontweight="bold", color=ROSE)
    ax1.text(g_x[0], ask["v280"] + 2.0, f"{ask['v280']}%", ha="center", va="bottom", fontsize=8.4, color=MUTED)
    ax1.text(g_x[0] + w, ask["new"] + 2.0, f"{ask['new']}%", ha="center", va="bottom", fontsize=9.0, fontweight="bold", color=COBALT_DEEP)

    ax1.text(g_x[1] - w / 2, c_old + 2.0, f"{c_old:.0f}%", ha="center", va="bottom", fontsize=8.4, color=MUTED)
    ax1.text(g_x[1] + w / 2, c_new + 2.0, f"{c_new:.1f}%", ha="center", va="bottom", fontsize=9.0, fontweight="bold", color=COBALT_DEEP)

    ax1.text(g_x[2] - w / 2, r_old + 2.0, f"{r_old:.0f}%", ha="center", va="bottom", fontsize=8.4, color=MUTED)
    ax1.text(g_x[2] + w / 2, r_new + 2.0, f"{r_new:.0f}%", ha="center", va="bottom", fontsize=9.0, fontweight="bold", color=EMERALD)

    # Clean delta badges
    ax1.text(
        g_x[0] + w, ask["new"] + 11.0,
        "+9 pp",
        ha="center", va="bottom", fontsize=7.9, fontweight="bold", color=COBALT_DEEP,
        bbox={"boxstyle": "round,pad=0.22", "fc": COBALT_TINT, "ec": COBALT_LINE, "lw": 0.9},
    )
    ax1.text(
        g_x[1] + w / 2, c_new + 11.0,
        "+22.5 pp",
        ha="center", va="bottom", fontsize=7.9, fontweight="bold", color=COBALT_DEEP,
        bbox={"boxstyle": "round,pad=0.22", "fc": COBALT_TINT, "ec": COBALT_LINE, "lw": 0.9},
    )
    ax1.text(
        g_x[2] + w / 2, 108.5,
        "误撤销 0/20" if zh else "0/20 false retires",
        ha="center", va="bottom", fontsize=7.8, fontweight="bold", color=EMERALD,
        bbox={"boxstyle": "round,pad=0.22", "fc": EMERALD_TINT, "ec": EMERALD_LINE, "lw": 0.9},
    )

    ax1.set_xticks(
        g_x,
        (
            ["跨会话遵守偏好\n(n=100)", "自动压缩后恢复\n(n=40)", "明确要求撤销\n(n=20)"]
            if zh
            else ["Cross-Session\nAdherence (n=100)", "Post-Compaction\nSurvival (n=40)", "Explicit Rule\nRetirement (n=20)"]
        ),
        fontsize=8.9,
    )
    ax1.set_ylim(0, 122)
    ax1.set_yticks(range(0, 101, 20))
    ax1.set_ylabel("遵守 / 正确率 (%)" if zh else "Adherence / Pass Rate (%)", fontsize=9.4)
    ax1.grid(axis="y", linestyle="--", color=GRID)
    ax1.grid(axis="x", visible=False)
    ax1.set_title("(a) 规则护栏与压缩恢复（PrefEval 验收）" if zh else "(a) Rule Guardrails & Post-Compaction Survival", loc="left", pad=22, fontsize=10.4)
    ax1.legend(
        handles=[
            Patch(facecolor=ROSE_TINT, edgecolor=ROSE, label="无记忆" if zh else "No Memory"),
            Patch(facecolor=SLATE_SOFT, edgecolor=SLATE_LIGHT, label="Tbrain 2.8.0"),
            Patch(facecolor=COBALT, edgecolor=COBALT, label="Tbrain 2.8.1"),
            Patch(facecolor=EMERALD, edgecolor=EMERALD, label="Tbrain 2.8.1 撤销安全" if zh else "2.8.1 Retire Safety"),
        ],
        loc="upper left",
        bbox_to_anchor=(0.0, 1.085),
        ncol=4,
        fontsize=7.7,
        columnspacing=1.0,
        handlelength=1.1,
    )

    # ── Panel (b): Message-Level Search Upgrade (2.7.1 -> 2.8) ──────────────
    # Verified from docs/SEARCH.md (2026-12-23):
    # Real memory (76 rule titles): 2.7.1 46% -> 2.8 no-title 86% -> 2.8 w/ signposts 97%
    # BEAM 100K (355Q): 2.7.1 41% -> 2.8 65%
    s_x = [0.0, 1.25]
    sw = 0.27

    ax2.bar(s_x[0] - sw, 46, sw, color=SLATE_SOFT, edgecolor=SLATE_LIGHT, lw=0.9, zorder=3)
    ax2.bar(s_x[0], 86, sw, color=COBALT_SOFT, edgecolor=COBALT, lw=0.9, zorder=3)
    ax2.bar(s_x[0] + sw, 97, sw, color=COBALT, edgecolor=COBALT, zorder=3)

    ax2.bar(s_x[1] - sw / 2, 41, sw, color=SLATE_SOFT, edgecolor=SLATE_LIGHT, lw=0.9, zorder=3)
    ax2.bar(s_x[1] + sw / 2, 65, sw, color=COBALT, edgecolor=COBALT, zorder=3)

    ax2.text(s_x[0] - sw, 48.0, "46%", ha="center", va="bottom", fontsize=8.4, color=MUTED)
    ax2.text(s_x[0], 88.0, "86%", ha="center", va="bottom", fontsize=8.6, fontweight="bold", color=COBALT)
    ax2.text(s_x[0] + sw, 99.0, "97%", ha="center", va="bottom", fontsize=9.1, fontweight="bold", color=COBALT_DEEP)

    ax2.text(s_x[1] - sw / 2, 43.0, "41%", ha="center", va="bottom", fontsize=8.4, color=MUTED)
    ax2.text(s_x[1] + sw / 2, 67.0, "65%", ha="center", va="bottom", fontsize=9.1, fontweight="bold", color=COBALT_DEEP)

    ax2.text(
        s_x[0] + sw, 108.0,
        "+51 pp",
        ha="center", va="bottom", fontsize=7.9, fontweight="bold", color=COBALT_DEEP,
        bbox={"boxstyle": "round,pad=0.22", "fc": COBALT_TINT, "ec": COBALT_LINE, "lw": 0.9},
    )
    ax2.text(
        s_x[1] + sw / 2, 76.0,
        "+24 pp\n(全 9 类均持平或提升)" if zh else "+24 pp\n(all 9 types >= base)",
        ha="center", va="bottom", fontsize=7.6, fontweight="bold", color=COBALT_DEEP,
        bbox={"boxstyle": "round,pad=0.24", "fc": COBALT_TINT, "ec": COBALT_LINE, "lw": 0.9},
    )

    ax2.set_xticks(
        s_x,
        (
            ["真实记忆（76 条规则标题）\n首屏命中原话比例", "BEAM 100K（355 题）\n首屏含标注证据比例"]
            if zh
            else ["Real Memory (76 rule titles)\nPage-1 Original Quote Hit", "BEAM 100K (355 Q)\nPage-1 Annotated Evidence"]
        ),
        fontsize=8.8,
    )
    ax2.set_ylim(0, 122)
    ax2.set_yticks(range(0, 101, 20))
    ax2.set_ylabel("首屏证据命中率 (%)" if zh else "Page-1 Evidence Rate (%)", fontsize=9.4)
    ax2.grid(axis="y", linestyle="--", color=GRID)
    ax2.grid(axis="x", visible=False)
    ax2.set_title("(b) 按消息检索升级（2.7.1 → 2.8，不调模型）" if zh else "(b) Message-Level Search Upgrade (2.7.1 → 2.8)", loc="left", pad=22, fontsize=10.4)
    ax2.legend(
        handles=[
            Patch(facecolor=SLATE_SOFT, edgecolor=SLATE_LIGHT, label="2.7.1 旧检索" if zh else "2.7.1 Session Search"),
            Patch(facecolor=COBALT_SOFT, edgecolor=COBALT, label="2.8 无路标" if zh else "2.8 No Signpost"),
            Patch(facecolor=COBALT, edgecolor=COBALT, label="2.8 规则路标 / 默认" if zh else "2.8 Default (+Signpost)"),
        ],
        loc="upper left",
        bbox_to_anchor=(0.0, 1.085),
        ncol=3,
        fontsize=7.8,
        columnspacing=1.1,
        handlelength=1.1,
    )

    fig.text(
        0.015,
        0.022,
        (
            "数据来源：docs/eval/2026-12-25-beam-and-preferences.json 与 docs/SEARCH.md。跨会话增幅 +9pp 95% CI [1, 18]；压缩恢复 +22.5pp 95% CI [12.5, 32.5]。"
            "\n注：5 条小档案中 Mem0（99/100）可一次召回全部 5 条，不可外推至长周期真实项目；右侧为离线搜索首屏命中，不替代最终答题准确率。"
        )
        if zh
        else (
            "Sources: docs/eval/2026-12-25-beam-and-preferences.json & docs/SEARCH.md. Cross-session +9pp 95% CI [1, 18]; post-compaction +22.5pp 95% CI [12.5, 32.5]."
            "\nNote: In this 5-item micro-profile Mem0 (99/100) fits all 5 items in one recall window (not scalable to long projects); panel (b) measures page-1 retrieval, not final QA."
        ),
        fontsize=7.9,
        color=SUBTLE,
        ha="left",
        va="bottom",
        linespacing=1.35,
    )

    save_fig(fig, "rules_recovery", lang)


# ═══════════════════════════════════════════════════════════════════════════
# FIGURE 5: WHAT IT FEELS LIKE TO USE TBRAIN (DAY-TO-DAY USER EXPERIENCE)
# ═══════════════════════════════════════════════════════════════════════════
def fig_experience(lang: str) -> None:
    set_theme(lang)
    zh = lang == "zh"

    fig, ax = plt.subplots(figsize=(13.6, 6.25))
    fig.subplots_adjust(left=0.012, right=0.988, top=0.835, bottom=0.04)
    ax.set_xlim(0, 100)
    ax.set_ylim(0, 50)
    ax.axis("off")

    fig.text(
        0.016,
        0.96,
        "真实使用体验全景 — 跨会话、跨压缩、跨 Agent 时你能直接感知到什么"
        if zh
        else "What It Feels Like to Use Tbrain — Across Sessions, Compaction & Agents",
        fontsize=15.0,
        fontweight="bold",
        color=INK,
        ha="left",
        va="top",
    )
    fig.text(
        0.016,
        0.896,
        "无需手写维护规则文件 · 无需人工审批队列 · 规则不变时全程静默零打扰"
        if zh
        else "No manual rule-file maintenance · No approval queues · Completely silent when nothing changes",
        fontsize=9.6,
        color=MUTED,
        ha="left",
        va="top",
    )

    steps = (
        [
            {
                "num": "1",
                "when": "第 1 天 · Claude Code",
                "title": "规矩说一遍就行",
                "accent": COBALT,
                "tint": COBALT_TINT,
                "line": COBALT_LINE,
                "you_lbl": "你照常说话",
                "you": "“安全评审完成前，先禁止\n调用任何外部 API。”",
                "feel_lbl": "你能直接感知到",
                "feel": "• 不用手动改 CLAUDE.md\n• 原话原样存档（#U6）\n• 自动记为硬约束 R1 v1\n• 无需审批，立刻生效",
            },
            {
                "num": "2",
                "when": "第 2 天 · 新会话 / 自动压缩",
                "title": "换会话、压上下文都不忘",
                "accent": EMERALD,
                "tint": EMERALD_TINT,
                "line": EMERALD_LINE,
                "you_lbl": "触发场景",
                "you": "新开对话，或长任务中途\n触发上下文自动压缩",
                "feel_lbl": "你能直接感知到",
                "feel": "• Agent 开局自带 R1 原话\n• 不必反复交代同一件事\n• 同一规矩纠正 2 次自动置顶\n• 后续普通轮次全程静默",
            },
            {
                "num": "3",
                "when": "第 4 天 · Codex + 子代理",
                "title": "自然改口，子任务不添乱",
                "accent": AMBER,
                "tint": AMBER_TINT,
                "line": AMBER_LINE,
                "you_lbl": "你中途改口",
                "you": "“地图 API 可以放开了，但\n原始用户数据仍严禁上传。”",
                "feel_lbl": "你能直接感知到",
                "feel": "• R1 立刻升至 v2，v1 退役\n• 完整保留“但原始数据禁传”\n• Worker 子进程守规矩不写入\n• 干活途中补发的话也不丢",
            },
            {
                "num": "4",
                "when": "第 6 天 · Antigravity / 工作树",
                "title": "换工具追问，只给靠谱原话",
                "accent": COBALT_DEEP,
                "tint": COBALT_TINT,
                "line": COBALT_LINE,
                "you_lbl": "你跨工具追问",
                "you": "“上周我们关于外部 API\n是怎么定规矩的？”",
                "feel_lbl": "你能直接感知到",
                "feel": "• 5 大 Agent / 工作树无缝共享\n• 你的原话排在最前、附准确日期\n• 旧话直标「非现行要求」\n• 没给全就明说，可继续翻页",
            },
        ]
        if zh
        else [
            {
                "num": "1",
                "when": "Day 1 · Claude Code",
                "title": "Say a Rule Once",
                "accent": COBALT,
                "tint": COBALT_TINT,
                "line": COBALT_LINE,
                "you_lbl": "You just talk naturally",
                "you": "\"Disable all external APIs\nuntil security review finishes.\"",
                "feel_lbl": "What you experience",
                "feel": "• No manual CLAUDE.md edits\n• Saved verbatim as #U6\n• Recorded as hard rule R1 v1\n• Instant effect, zero approvals",
            },
            {
                "num": "2",
                "when": "Day 2 · Fresh Session / Compact",
                "title": "Survives Resets & Compaction",
                "accent": EMERALD,
                "tint": EMERALD_TINT,
                "line": EMERALD_LINE,
                "you_lbl": "What happens",
                "you": "You open a new session or hit\nautomatic context compaction",
                "feel_lbl": "What you experience",
                "feel": "• Agent starts with R1 verbatim\n• Stop repeating constraints\n• Repeated 2× → pinned to top\n• Silent on unchanged turns",
            },
            {
                "num": "3",
                "when": "Day 4 · Codex + Workers",
                "title": "Change Your Mind Safely",
                "accent": AMBER,
                "tint": AMBER_TINT,
                "line": AMBER_LINE,
                "you_lbl": "You update the rule",
                "you": "\"Allow Maps API now, but raw\nuser data must stay local.\"",
                "feel_lbl": "What you experience",
                "feel": "• R1 → v2 immediately; v1 retired\n• Critical qualifier kept intact\n• Workers obey rules, never write\n• Mid-run follow-ups captured",
            },
            {
                "num": "4",
                "when": "Day 6 · Antigravity / Worktree",
                "title": "Switch Tools, Keep Context",
                "accent": COBALT_DEEP,
                "tint": COBALT_TINT,
                "line": COBALT_LINE,
                "you_lbl": "You ask in another agent",
                "you": "\"What external API rule did\nwe decide last week?\"",
                "feel_lbl": "What you experience",
                "feel": "• Shared across 5 agents & trees\n• Your words first + exact dates\n• Old v1 tagged NOT ACTIVE\n• Honest coverage + --page 2",
            },
        ]
    )

    card_w = 22.8
    gap = 2.2
    x0 = 1.1
    top_y = 14.5
    card_h = 33.8

    for idx, st in enumerate(steps):
        x = x0 + idx * (card_w + gap)
        # Outer card
        rbox(ax, x, top_y, card_w, card_h, fc=WHITE, ec=BORDER, lw=1.15, rad=1.1, zorder=2)
        # Top colored accent bar inside card
        rbox(ax, x, top_y + card_h - 6.6, card_w, 6.6, fc=st["tint"], ec=st["line"], lw=1.0, rad=1.1, zorder=3)
        # Step badge circle/pill
        pill(ax, x + 2.3, top_y + card_h - 3.3, 2.8, 3.2, st["num"], fc=st["accent"], ec=st["accent"], tc=WHITE, fs=9.2, zorder=4)
        # When + Title
        ax.text(x + 4.4, top_y + card_h - 2.1, st["when"], fontsize=7.6, fontweight="bold", color=st["accent"], ha="left", va="center", zorder=4)
        ax.text(x + 4.4, top_y + card_h - 4.7, st["title"], fontsize=9.1, fontweight="bold", color=INK, ha="left", va="center", zorder=4)

        # User speech / trigger box
        ax.text(x + 1.3, top_y + 25.0, st["you_lbl"], fontsize=7.5, fontweight="bold", color=SUBTLE, ha="left", va="center", zorder=4)
        rbox(ax, x + 1.2, top_y + 17.6, card_w - 2.4, 6.2, fc=SURFACE, ec=BORDER, lw=0.85, rad=0.7, zorder=3)
        ax.text(
            x + 2.1,
            top_y + 20.7,
            st["you"],
            fontsize=8.0,
            color=INK,
            ha="left",
            va="center",
            linespacing=1.38,
            zorder=4,
        )

        # What you experience bullets
        ax.text(x + 1.3, top_y + 15.0, st["feel_lbl"], fontsize=7.7, fontweight="bold", color=st["accent"], ha="left", va="center", zorder=4)
        ax.text(
            x + 1.3,
            top_y + 13.0,
            st["feel"],
            fontsize=8.0,
            color=TEXT,
            ha="left",
            va="top",
            linespacing=1.62,
            zorder=4,
        )

        # Connector arrow to next card
        if idx < len(steps) - 1:
            ax_x1 = x + card_w + 0.25
            ax_x2 = x + card_w + gap - 0.25
            arrow(ax, ax_x1, top_y + card_h - 3.3, ax_x2, top_y + card_h - 3.3, color=SUBTLE, lw=1.4, zorder=5)

    # ── Bottom Strip: Everyday Zero-Maintenance Touchpoints ─────────────────
    rbox(ax, 1.1, 1.4, 97.8, 10.6, fc=SURFACE, ec=BORDER, lw=1.1, rad=1.1, zorder=2)
    ax.text(
        2.6,
        9.8,
        "日常无感运行 · 随时可查可控" if zh else "ALWAYS-ON, ZERO-MAINTENANCE TOUCHPOINTS",
        fontsize=8.5,
        fontweight="bold",
        color=COBALT_DEEP,
        ha="left",
        va="center",
        zorder=3,
    )

    bottom_items = (
        [
            (
                "极简桌面工作台",
                "一次开关接入 5 个 Agent；展开项目即看全部生效规则、\n重复纠正次数和历史会话，点一下直接打开原话 Markdown",
            ),
            (
                "轻量可见提示 · 零上下文负担",
                "原生 Hook 接入不占 MCP 篇幅；Antigravity 启动时在界面\n轻提示“已载入 N 条规则”；断开仅清 Tbrain 块、零残留",
            ),
            (
                "本地 $0 持续成本 · 完全归你所有",
                "纯 Rust 本地运行，不需 API 密钥、不等夜间整理；\n文件全是普通 Markdown，可随时审阅、备份或移动",
            ),
        ]
        if zh
        else [
            (
                "Lightweight Desktop Workbench",
                "Toggle all 5 agents once; inspect active rules, repeat counts\n& recent sessions per project; click to open raw Markdown",
            ),
            (
                "Subtle Status · Zero Prompt Bloat",
                "Native hooks (no MCP tool tax); Antigravity shows a subtle\n\"Loaded · N rules\" UI banner; disconnect leaves zero residue",
            ),
            (
                "$0 Ongoing Cost · Yours on Disk",
                "Pure Rust locally, no API keys, no waiting on nightly jobs;\nplain Markdown files you can inspect, back up, or move freely",
            ),
        ]
    )

    col_w = 31.0
    for i, (head, desc) in enumerate(bottom_items):
        bx = 2.6 + i * (col_w + 1.4)
        if i > 0:
            ax.plot([bx - 0.8, bx - 0.8], [2.4, 8.2], color=GRID, lw=1.0, zorder=3)
        ax.text(bx, 7.1, head, fontsize=8.8, fontweight="bold", color=INK, ha="left", va="center", zorder=4)
        ax.text(bx, 4.1, desc, fontsize=7.8, color=MUTED, ha="left", va="center", linespacing=1.4, zorder=4)

    save_fig(fig, "experience", lang)


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    for lang in ("en", "zh"):
        fig_experience(lang)
        fig_architecture(lang)
        fig_comparison(lang)
        fig_beam_eval(lang)
        fig_rules_recovery(lang)


if __name__ == "__main__":
    main()
